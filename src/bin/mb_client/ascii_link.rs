//! Lets the Modbus TCP codec talk to an ASCII serial line.
//!
//! Every MBAP frame has an explicit length, so replies of any function pass.

use crate::ascii::{AsciiFramer, Event, encode};
use crate::udp::frame_size;
use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Instant;

#[derive(Debug)]
pub struct AsciiLink<S> {
    inner: S,
    delimiter: u8,
    /// MBAP bytes that do not make a whole frame yet.
    request: Vec<u8>,
    /// Transaction id of the last request. A serial line has none, so each reply gets this one.
    transaction: [u8; 2],
    outgoing: VecDeque<u8>,
    framer: AsciiFramer,
    reply: VecDeque<u8>,
}

impl<S> AsciiLink<S> {
    pub fn new(inner: S, delimiter: u8) -> Self {
        Self {
            inner,
            delimiter,
            request: Vec::new(),
            transaction: [0, 0],
            outgoing: VecDeque::new(),
            framer: AsciiFramer::new(),
            reply: VecDeque::new(),
        }
    }

    fn translate_requests(&mut self) {
        while let Some(size) = frame_size(&self.request).filter(|size| self.request.len() >= *size)
        {
            let frame: Vec<u8> = self.request.drain(..size).collect();
            self.transaction = [frame[0], frame[1]];
            self.outgoing
                .extend(encode(frame[6], &frame[7..], self.delimiter));
            // A late reply to an earlier request must not answer this one.
            self.framer.clear();
            self.reply.clear();
        }
    }

    fn receive(&mut self, characters: &[u8]) {
        let now = Instant::now();
        for character in characters {
            let event = self.framer.push(*character, self.delimiter, now);
            if let Some(Event::Frame { station, pdu }) = event {
                self.reply.extend(self.transaction);
                self.reply.extend([0, 0, 0, pdu.len() as u8 + 1, station]);
                self.reply.extend(pdu);
            }
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for AsciiLink<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        while this.reply.is_empty() {
            let mut chunk = [0u8; 512];
            let mut read = ReadBuf::new(&mut chunk);
            ready!(Pin::new(&mut this.inner).poll_read(cx, &mut read))?;
            if read.filled().is_empty() {
                return Poll::Ready(Ok(()));
            }
            this.receive(read.filled());
        }
        let count = this.reply.len().min(buf.remaining());
        let bytes: Vec<u8> = this.reply.drain(..count).collect();
        buf.put_slice(&bytes);
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for AsciiLink<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.request.extend_from_slice(buf);
        this.translate_requests();
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        while !this.outgoing.is_empty() {
            let characters = this.outgoing.make_contiguous();
            let written = ready!(Pin::new(&mut this.inner).poll_write(cx, characters))?;
            if written == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            this.outgoing.drain(..written);
        }
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}
