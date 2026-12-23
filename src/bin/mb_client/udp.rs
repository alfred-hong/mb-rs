//! Modbus UDP: one MBAP frame in each datagram.

use std::collections::VecDeque;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::UdpSocket;

/// Makes a connected UDP socket look like a byte stream of whole frames.
#[derive(Debug)]
pub struct UdpFrames {
    socket: UdpSocket,
    /// Request bytes that do not make a whole frame yet.
    request: Vec<u8>,
    reply: VecDeque<u8>,
}

impl UdpFrames {
    /// No packet is sent here, so a missing device is noticed only when a reply does not come.
    pub async fn connect(address: SocketAddr) -> io::Result<Self> {
        let local: IpAddr = match address {
            SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
            SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
        };
        let socket = UdpSocket::bind((local, 0)).await?;
        socket.connect(address).await?;
        Ok(Self {
            socket,
            request: Vec::new(),
            reply: VecDeque::new(),
        })
    }

    fn poll_send(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while let Some(size) = frame_size(&self.request).filter(|size| self.request.len() >= *size)
        {
            match ready!(self.socket.poll_send(cx, &self.request[..size])) {
                // This reports an earlier datagram. The new one was not sent yet.
                Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => {}
                sent => {
                    self.request.drain(..size);
                    sent?;
                }
            }
        }
        Poll::Ready(Ok(()))
    }
}

/// Size of the frame that starts `bytes`, from its MBAP length field.
pub fn frame_size(bytes: &[u8]) -> Option<usize> {
    let header = bytes.get(..6)?;
    Some(6 + usize::from(u16::from_be_bytes([header[4], header[5]])))
}

impl AsyncRead for UdpFrames {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        while this.reply.is_empty() {
            let mut datagram = [0u8; 512];
            let mut received = ReadBuf::new(&mut datagram);
            match ready!(this.socket.poll_recv(cx, &mut received)) {
                Ok(()) => {
                    let bytes = received.filled();
                    // A datagram that is not exactly one frame is dropped.
                    if bytes.len() >= 8 && frame_size(bytes) == Some(bytes.len()) {
                        this.reply.extend(bytes);
                    }
                }
                // Nothing listens there now. A device that starts can still answer a retry.
                Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => {}
                Err(err) => return Poll::Ready(Err(err)),
            }
        }
        let count = this.reply.len().min(buf.remaining());
        let bytes: Vec<u8> = this.reply.drain(..count).collect();
        buf.put_slice(&bytes);
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for UdpFrames {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.get_mut().request.extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().poll_send(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}
