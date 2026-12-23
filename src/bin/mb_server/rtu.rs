//! RTU frames: CRC-16, frame timing, and finding frames in received bytes.
//!
//! `mb_client` and `mb_server` each keep a copy of this file. A test keeps the copies equal,
//! so each command compiles a few items that only the other one uses.
#![allow(dead_code)]

use std::time::Duration;

/// Station, 253 PDU bytes, and the CRC.
const MAX_FRAME: usize = 256;
/// Station, function code, and the CRC.
const MIN_FRAME: usize = 4;
/// More bytes than this without one valid frame are noise.
const MAX_BUFFERED: usize = 4 * MAX_FRAME;

/// CRC-16 with polynomial 0xA001 and initial value 0xFFFF. The low byte is sent first.
pub fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0xFFFF, |crc, byte| {
        (0..8).fold(crc ^ u16::from(*byte), |crc, _| {
            if crc & 1 == 1 {
                (crc >> 1) ^ 0xA001
            } else {
                crc >> 1
            }
        })
    })
}

/// Silence that ends a frame: 3.5 characters, or 1.75 ms above 19200 baud.
pub fn frame_gap(baud: u32, bits_per_character: u32) -> Duration {
    if baud > 19_200 {
        return Duration::from_micros(1_750);
    }
    let micros = 3_500_000 * u64::from(bits_per_character) / u64::from(baud.max(1));
    Duration::from_micros(micros)
}

/// Which frames the reader can meet on the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    /// Only replies. A client sends every request itself.
    Replies,
    /// Requests, and replies from other stations on the same bus.
    RequestsAndReplies,
}

/// One frame with a valid CRC, and how many bytes before it were not part of a frame.
#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    pub station: u8,
    pub pdu: Vec<u8>,
    pub skipped: usize,
}

/// Received bytes that have not been matched to a frame yet.
///
/// A frame can start at the beginning of the buffer, after another frame, or after a silence.
/// Looking anywhere else would let a random CRC match split a valid frame.
#[derive(Debug)]
pub struct Framer {
    expect: Expect,
    buffer: Vec<u8>,
    /// Offsets of bytes that arrived after a silence.
    starts: Vec<usize>,
}

impl Framer {
    pub fn new(expect: Expect) -> Self {
        Self {
            expect,
            buffer: Vec::new(),
            starts: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    pub fn is_overfull(&self) -> bool {
        self.buffer.len() > MAX_BUFFERED
    }

    pub fn clear(&mut self) {
        self.buffer.clear();
        self.starts.clear();
    }

    /// Add received bytes. `after_silence` marks their first byte as a possible frame start.
    pub fn push(&mut self, bytes: &[u8], after_silence: bool) {
        if after_silence && !self.buffer.is_empty() {
            self.starts.push(self.buffer.len());
        }
        self.buffer.extend_from_slice(bytes);
    }

    /// Remove the first valid frame.
    ///
    /// `quiet` means the line has been silent for a frame gap, so all remaining bytes can be
    /// one frame. Without it, only a length implied by the function code is tried.
    pub fn take(&mut self, quiet: bool) -> Option<Found> {
        let (start, length) = std::iter::once(0)
            .chain(self.starts.iter().copied())
            .find_map(|start| {
                let length = self.frame_length(&self.buffer[start..], quiet)?;
                Some((start, length))
            })?;
        let end = start + length;
        let found = Found {
            station: self.buffer[start],
            pdu: self.buffer[start + 1..end - 2].to_vec(),
            skipped: start,
        };
        self.buffer.drain(..end);
        self.starts.retain_mut(|offset| {
            let kept = *offset > end;
            *offset = offset.saturating_sub(end);
            kept
        });
        Some(found)
    }

    fn frame_length(&self, bytes: &[u8], quiet: bool) -> Option<usize> {
        let request = match self.expect {
            Expect::Replies => None,
            Expect::RequestsAndReplies => request_length(bytes),
        };
        let all = quiet.then_some(bytes.len());
        [request, reply_length(bytes), all]
            .into_iter()
            .flatten()
            .find(|length| {
                (MIN_FRAME..=MAX_FRAME.min(bytes.len())).contains(length)
                    && crc_matches(&bytes[..*length])
            })
    }
}

fn crc_matches(frame: &[u8]) -> bool {
    let (body, crc) = frame.split_at(frame.len() - 2);
    crc16(body).to_le_bytes() == crc
}

/// Whole frame length of a request, when its function code implies one.
fn request_length(bytes: &[u8]) -> Option<usize> {
    let count = |offset: usize| bytes.get(offset).map(|byte| usize::from(*byte));
    match bytes.get(1)? {
        0x01..=0x06 | 0x08 => Some(8),
        0x07 | 0x0B | 0x0C | 0x11 => Some(4),
        0x0F | 0x10 => Some(9 + count(6)?),
        0x14 | 0x15 => Some(5 + count(2)?),
        0x16 => Some(10),
        0x17 => Some(13 + count(10)?),
        0x18 => Some(6),
        0x2B => Some(7),
        _ => None,
    }
}

/// Whole frame length of a reply, when its function code implies one.
fn reply_length(bytes: &[u8]) -> Option<usize> {
    let count = |offset: usize| bytes.get(offset).map(|byte| usize::from(*byte));
    match bytes.get(1)? {
        0x80.. => Some(5),
        0x01..=0x04 | 0x0C | 0x11 | 0x14 | 0x15 | 0x17 => Some(5 + count(2)?),
        0x05 | 0x06 | 0x08 | 0x0B | 0x0F | 0x10 => Some(8),
        0x07 => Some(5),
        0x16 => Some(10),
        0x18 => Some(6 + 256 * count(2)? + count(3)?),
        _ => None,
    }
}
