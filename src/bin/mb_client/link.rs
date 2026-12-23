//! Reply checks around the tokio-modbus client.
//!
//! [`ReplyFilter`] hands the codec only whole replies to the pending request.
//! [`CheckedClient`] compares each decoded reply with its request and times the serial line.

use crate::rtu::{Expect, Framer, crc16};
use async_trait::async_trait;
use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll, ready};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::{Instant, Sleep, sleep, sleep_until, timeout};
use tokio_modbus::client::Context;
use tokio_modbus::prelude::*;

/// Unit identifiers that mean the TCP device itself. Its reply's unit is not significant.
const DIRECT_UNITS: [u8; 2] = [0x00, 0xFF];

/// Time after a broadcast for the devices to process it. The serial guide suggests 100-200 ms.
const TURNAROUND: Duration = Duration::from_millis(200);

/// Timing of one serial line.
#[derive(Debug, Clone, Copy)]
pub struct SerialLine {
    /// Silence between two frames.
    pub gap: Duration,
    pub baud: u32,
    pub bits_per_character: u32,
    /// Characters in the longest frame.
    pub longest_frame: usize,
}

impl SerialLine {
    fn transmit_time(&self, bytes: usize) -> Duration {
        let bits = u32::try_from(bytes).unwrap_or(u32::MAX) * self.bits_per_character;
        Duration::from_secs_f64(f64::from(bits) / f64::from(self.baud.max(1)))
    }
}

enum Framing {
    Tcp { incoming: Vec<u8> },
    Rtu { framer: Framer, gap: Duration },
}

/// Passes one kind of bytes to the codec: a complete reply to the last request written.
///
/// A reply with another transaction id, or from another station, is dropped, and the response
/// timeout keeps running.
pub struct ReplyFilter<S> {
    inner: S,
    framing: Framing,
    request: Vec<u8>,
    request_sent: bool,
    /// Runs while the serial line is silent after received bytes.
    silence: Option<Pin<Box<Sleep>>>,
    replies: VecDeque<u8>,
}

impl<S> ReplyFilter<S> {
    pub fn tcp(inner: S) -> Self {
        Self::new(inner, Framing::Tcp { incoming: vec![] })
    }

    pub fn rtu(inner: S, gap: Duration) -> Self {
        let framer = Framer::new(Expect::Replies);
        Self::new(inner, Framing::Rtu { framer, gap })
    }

    fn new(inner: S, framing: Framing) -> Self {
        Self {
            inner,
            framing,
            request: Vec::new(),
            request_sent: true,
            silence: None,
            replies: VecDeque::new(),
        }
    }

    /// The first bytes of a new request end the wait for the previous reply.
    fn begin_request(&mut self) {
        self.request.clear();
        self.request_sent = false;
        self.replies.clear();
        // TCP bytes stay: dropping part of a late frame would lose the next frame's start.
        if let Framing::Rtu { framer, .. } = &mut self.framing {
            framer.clear();
            self.silence = None;
        }
    }

    fn receive(&mut self, bytes: &[u8]) -> io::Result<()> {
        match &mut self.framing {
            Framing::Tcp { incoming } => {
                incoming.extend_from_slice(bytes);
                while let Some(reply) = pop_reply(incoming, &self.request)? {
                    self.replies.extend(reply);
                }
            }
            Framing::Rtu { framer, gap } => {
                framer.push(bytes, self.silence.is_none());
                self.silence = Some(Box::pin(sleep(*gap)));
                self.take_rtu(false);
            }
        }
        Ok(())
    }

    fn take_rtu(&mut self, quiet: bool) {
        let Framing::Rtu { framer, .. } = &mut self.framing else {
            return;
        };
        while let Some(found) = framer.take(quiet) {
            if self.request.first() == Some(&found.station) {
                let mut frame = vec![found.station];
                frame.extend(found.pdu);
                frame.extend(crc16(&frame).to_le_bytes());
                self.replies.extend(frame);
            }
        }
        if framer.is_overfull() {
            framer.clear();
        }
    }
}

/// Remove the next Modbus TCP frame that answers `request`. Other frames are dropped.
fn pop_reply(incoming: &mut Vec<u8>, request: &[u8]) -> io::Result<Option<Vec<u8>>> {
    while let Some(header) = incoming.get(..6) {
        let length = usize::from(u16::from_be_bytes([header[4], header[5]]));
        if !(2..=254).contains(&length) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("reply has MBAP length {length}, expected 2-254"),
            ));
        }
        if incoming.len() < 6 + length {
            return Ok(None);
        }
        let mut frame: Vec<u8> = incoming.drain(..6 + length).collect();
        let Some(&unit) = request.get(6) else {
            continue;
        };
        // The request's protocol id is 0, so this also drops other protocols.
        if frame[..4] != request[..4] {
            continue;
        }
        if DIRECT_UNITS.contains(&unit) {
            frame[6] = unit;
        }
        if frame[6] == unit {
            return Ok(Some(frame));
        }
    }
    Ok(None)
}

impl<S> fmt::Debug for ReplyFilter<S> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("ReplyFilter").finish()
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for ReplyFilter<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            if !this.replies.is_empty() {
                let count = this.replies.len().min(buf.remaining());
                let bytes: Vec<u8> = this.replies.drain(..count).collect();
                buf.put_slice(&bytes);
                return Poll::Ready(Ok(()));
            }
            let mut chunk = [0u8; 512];
            let mut read = ReadBuf::new(&mut chunk);
            match Pin::new(&mut this.inner).poll_read(cx, &mut read) {
                Poll::Ready(Ok(())) if read.filled().is_empty() => return Poll::Ready(Ok(())),
                Poll::Ready(Ok(())) => this.receive(read.filled())?,
                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Pending => {
                    let Some(silence) = this.silence.as_mut() else {
                        return Poll::Pending;
                    };
                    ready!(silence.as_mut().poll(cx));
                    this.silence = None;
                    this.take_rtu(true);
                }
            }
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for ReplyFilter<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let written = ready!(Pin::new(&mut this.inner).poll_write(cx, buf))?;
        if this.request_sent {
            this.begin_request();
        }
        this.request.extend_from_slice(&buf[..written]);
        Poll::Ready(Ok(written))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        ready!(Pin::new(&mut this.inner).poll_flush(cx))?;
        this.request_sent = true;
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// tokio-modbus client that rejects a reply whose content does not fit the request.
///
/// tokio-modbus checks those only with debug assertions: a debug build panics, and a release
/// build accepts the reply.
pub struct CheckedClient {
    inner: Context,
    station: u8,
    /// Set on a serial line, where station 0 is broadcast.
    line: Option<SerialLine>,
    last_activity: Option<Instant>,
}

impl CheckedClient {
    pub fn context(inner: Context, station: u8, line: Option<SerialLine>) -> Context {
        let client: Box<dyn Client> = Box::new(Self {
            inner,
            station,
            line,
            last_activity: None,
        });
        client.into()
    }

    /// Send a write to every station. No device replies, so the result only echoes the request.
    async fn broadcast(
        &mut self,
        request: Request<'static>,
        line: SerialLine,
    ) -> tokio_modbus::Result<Response> {
        let echo = broadcast_echo(&request).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "station 0 is broadcast and accepts writes only",
            )
        })?;
        let wait = line.transmit_time(line.longest_frame) + TURNAROUND;
        match timeout(wait, self.inner.call(request)).await {
            Ok(Err(err)) => Err(err),
            Ok(Ok(_)) | Err(_) => Ok(Ok(echo)),
        }
    }
}

impl SlaveContext for CheckedClient {
    fn set_slave(&mut self, slave: Slave) {
        self.station = slave.0;
        self.inner.set_slave(slave);
    }
}

#[async_trait]
impl Client for CheckedClient {
    async fn call(&mut self, request: Request<'_>) -> tokio_modbus::Result<Response> {
        let request = request.into_owned();
        if let (Some(line), Some(last)) = (self.line, self.last_activity) {
            sleep_until(last + line.gap).await;
        }
        let result = match self.line {
            Some(line) if self.station == 0 => self.broadcast(request, line).await,
            _ => {
                let reply = self.inner.call(request.clone()).await;
                if let Ok(Ok(response)) = &reply
                    && let Err(reason) = check_reply(&request, response)
                {
                    Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("the reply does not match the request: {reason}"),
                    )
                    .into())
                } else {
                    reply
                }
            }
        };
        self.last_activity = Some(Instant::now());
        result
    }

    async fn disconnect(&mut self) -> io::Result<()> {
        self.inner.disconnect().await
    }
}

/// Functions that only write. Broadcast allows no others, because nothing is returned.
pub fn is_broadcast_function(function: u8) -> bool {
    matches!(function, 0x05 | 0x06 | 0x0F | 0x10 | 0x15 | 0x16)
}

fn broadcast_echo(request: &Request<'static>) -> Option<Response> {
    let echo = match request {
        Request::WriteSingleCoil(addr, on) => Response::WriteSingleCoil(*addr, *on),
        Request::WriteSingleRegister(addr, value) => Response::WriteSingleRegister(*addr, *value),
        Request::WriteMultipleCoils(addr, bits) => {
            Response::WriteMultipleCoils(*addr, u16::try_from(bits.len()).ok()?)
        }
        Request::WriteMultipleRegisters(addr, values) => {
            Response::WriteMultipleRegisters(*addr, u16::try_from(values.len()).ok()?)
        }
        Request::MaskWriteRegister(addr, and_mask, or_mask) => {
            Response::MaskWriteRegister(*addr, *and_mask, *or_mask)
        }
        Request::Custom(0x15, bytes) => Response::Custom(0x15, bytes.to_vec().into()),
        _ => return None,
    };
    Some(echo)
}

/// Compare a normal reply with its request. Requests this client cannot interpret pass.
pub fn check_reply(request: &Request<'_>, response: &Response) -> Result<(), String> {
    match (request, response) {
        // The codec returns whole bytes of coils.
        (Request::ReadCoils(_, qty), Response::ReadCoils(bits))
        | (Request::ReadDiscreteInputs(_, qty), Response::ReadDiscreteInputs(bits)) => {
            let expected = usize::from(*qty).div_ceil(8);
            same("data bytes", expected, bits.len().div_ceil(8))
        }
        (Request::ReadHoldingRegisters(_, qty), Response::ReadHoldingRegisters(values))
        | (Request::ReadInputRegisters(_, qty), Response::ReadInputRegisters(values))
        | (
            Request::ReadWriteMultipleRegisters(_, qty, _, _),
            Response::ReadWriteMultipleRegisters(values),
        ) => same("registers", usize::from(*qty), values.len()),
        (Request::WriteSingleCoil(addr, on), Response::WriteSingleCoil(got, value)) => {
            same("address", *addr, *got)?;
            same("coil", *on, *value)
        }
        (Request::WriteSingleRegister(addr, word), Response::WriteSingleRegister(got, value)) => {
            same("address", *addr, *got)?;
            same("value", *word, *value)
        }
        (Request::WriteMultipleCoils(addr, bits), Response::WriteMultipleCoils(got, qty)) => {
            same("address", *addr, *got)?;
            same("quantity", bits.len(), usize::from(*qty))
        }
        (
            Request::WriteMultipleRegisters(addr, values),
            Response::WriteMultipleRegisters(got, qty),
        ) => {
            same("address", *addr, *got)?;
            same("quantity", values.len(), usize::from(*qty))
        }
        (
            Request::MaskWriteRegister(addr, and_mask, or_mask),
            Response::MaskWriteRegister(got, got_and, got_or),
        ) => {
            same("address", *addr, *got)?;
            same("AND mask", *and_mask, *got_and)?;
            same("OR mask", *or_mask, *got_or)
        }
        (
            Request::ReadDeviceIdentification(code, _),
            Response::ReadDeviceIdentification(identity),
        ) => same("read code", code.value(), identity.read_code.value()),
        (Request::Custom(function, sent), Response::Custom(_, got)) => {
            check_custom(*function, sent, got)
        }
        _ => Ok(()),
    }
}

fn check_custom(function: u8, sent: &[u8], got: &[u8]) -> Result<(), String> {
    let word = |at: usize| {
        Some(usize::from(u16::from_be_bytes([
            *got.get(at)?,
            *got.get(at + 1)?,
        ])))
    };
    match function {
        0x07 => same("data bytes", 1, got.len()),
        0x08 => {
            same("sub-function", sent.get(..2), got.get(..2))?;
            // These return the request data. The others return one word.
            let echo = matches!(
                sent.get(..2),
                Some([0x00, 0x00 | 0x01 | 0x03 | 0x0A | 0x14])
            );
            if echo && sent != got {
                return Err("the data is not an echo of the request".to_string());
            }
            same("data bytes", sent.len(), got.len())
        }
        0x0B => same("data bytes", 4, got.len()),
        0x0C => {
            same(
                "byte count",
                Some(got.len().saturating_sub(1)),
                got.first().map(|n| usize::from(*n)),
            )?;
            if !(7..=71).contains(&got.len()) {
                return Err(format!("{} event log bytes, expected 7-71", got.len()));
            }
            Ok(())
        }
        0x14 => check_file_read(sent, got),
        0x15 if sent != got => Err("the data is not an echo of the request".to_string()),
        0x18 => {
            same("byte count", Some(got.len().saturating_sub(2)), word(0))?;
            same(
                "FIFO bytes",
                word(2).map(|count| 4 + 2 * count),
                Some(got.len()),
            )?;
            if word(2) > Some(31) {
                return Err("a FIFO count above 31".to_string());
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Each requested group returns its length, reference type 6, and the requested registers.
fn check_file_read(sent: &[u8], got: &[u8]) -> Result<(), String> {
    let (Some((_, groups)), Some((count, mut rest))) = (sent.split_first(), got.split_first())
    else {
        return Err("no file data".to_string());
    };
    same("byte count", rest.len(), usize::from(*count))?;
    for group in groups.as_chunks::<7>().0 {
        let expected = 1 + 2 * usize::from(u16::from_be_bytes([group[5], group[6]]));
        same(
            "group length",
            Some(expected),
            rest.first().map(|n| usize::from(*n)),
        )?;
        same("reference type", Some(&6), rest.get(1))?;
        rest = rest
            .get(1 + expected..)
            .ok_or("a file group is cut short")?;
    }
    same("bytes after the last group", 0, rest.len())
}

fn same<T: PartialEq + fmt::Debug>(name: &str, expected: T, got: T) -> Result<(), String> {
    if expected == got {
        Ok(())
    } else {
        Err(format!("{name} {got:?}, expected {expected:?}"))
    }
}
