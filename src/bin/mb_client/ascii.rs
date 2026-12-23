//! Modbus ASCII frames: `:`, hexadecimal bytes with an LRC, CR, and an end delimiter.
//!
//! `mb_client` and `mb_server` each keep a copy of this file. A test keeps the copies equal.

use std::time::Duration;
use tokio::time::Instant;

/// The second end character, unless FC 08 sub-function 03 changed it.
pub const LINE_FEED: u8 = 0x0A;
/// Longest frame: `:`, two digits for each of 255 bytes, CR, and the delimiter.
pub const MAX_CHARACTERS: usize = 513;
const MAX_DIGITS: usize = MAX_CHARACTERS - 3;
/// A longer pause inside a frame is an error.
const CHARACTER_TIMEOUT: Duration = Duration::from_secs(1);

/// Two's complement of the byte sum, so that a frame including its LRC adds up to 0.
pub fn lrc(bytes: &[u8]) -> u8 {
    bytes
        .iter()
        .fold(0u8, |sum, byte| sum.wrapping_add(*byte))
        .wrapping_neg()
}

/// One frame for a station and its PDU.
pub fn encode(station: u8, pdu: &[u8], delimiter: u8) -> Vec<u8> {
    let mut bytes = vec![station];
    bytes.extend(pdu);
    bytes.push(lrc(&bytes));
    let digits: String = bytes.iter().map(|byte| format!("{byte:02X}")).collect();
    let mut frame = format!(":{digits}\r").into_bytes();
    frame.push(delimiter);
    frame
}

/// What the last character completed.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Frame {
        station: u8,
        pdu: Vec<u8>,
    },
    /// A frame that was cut short, or that has a bad character or LRC.
    Damaged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Waiting for `:`. Everything else is ignored.
    Idle,
    Digits,
    /// CR arrived, and the delimiter comes next.
    End,
}

/// Finds frames one character at a time.
#[derive(Debug)]
pub struct AsciiFramer {
    state: State,
    digits: Vec<u8>,
    last: Instant,
}

impl AsciiFramer {
    pub fn new() -> Self {
        Self {
            state: State::Idle,
            digits: Vec::new(),
            last: Instant::now(),
        }
    }

    pub fn clear(&mut self) {
        self.state = State::Idle;
        self.digits.clear();
    }

    pub fn push(&mut self, character: u8, delimiter: u8, now: Instant) -> Option<Event> {
        let paused = now.duration_since(self.last) > CHARACTER_TIMEOUT;
        self.last = now;
        let mut damaged = false;
        if paused && self.state != State::Idle {
            self.clear();
            damaged = true;
        }
        if self.state == State::End && character == delimiter {
            let event = decode(&self.digits).unwrap_or(Event::Damaged);
            self.clear();
            return Some(event);
        }
        match (self.state, character) {
            (_, b':') => {
                damaged |= self.state != State::Idle;
                self.clear();
                self.state = State::Digits;
            }
            (State::Idle, _) => {}
            (State::Digits, b'\r') => self.state = State::End,
            (State::Digits, digit)
                if digit.is_ascii_hexdigit() && self.digits.len() < MAX_DIGITS =>
            {
                self.digits.push(digit);
            }
            _ => {
                self.clear();
                damaged = true;
            }
        }
        damaged.then_some(Event::Damaged)
    }
}

/// Station and PDU of the characters between `:` and CR.
fn decode(digits: &[u8]) -> Option<Event> {
    let (pairs, rest) = digits.as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    let bytes: Vec<u8> = pairs
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect::<Option<_>>()?;
    let [station, pdu @ .., _] = bytes.as_slice() else {
        return None;
    };
    // The sum of all bytes and their LRC is 0.
    (!pdu.is_empty() && lrc(&bytes) == 0).then(|| Event::Frame {
        station: *station,
        pdu: pdu.to_vec(),
    })
}
