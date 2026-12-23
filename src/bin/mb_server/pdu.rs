//! Request PDU parsing and response PDU encoding.
//!
//! tokio-modbus closes the stream when a request does not decode. The specification asks for
//! an exception response, so the server parses requests itself.

use std::borrow::Cow;
use tokio_modbus::prelude::{ExceptionCode, ReadCode, Request, Response};

/// Function code and at most 252 data bytes.
pub const MAX_PDU: usize = 253;

const MEI_DEVICE_IDENTIFICATION: u8 = 0x0E;

/// Parse one request. The error is the exception the specification assigns to it.
///
/// Functions 08, 20, 21, and 24 keep their data bytes. The handler checks those.
pub fn decode_request(pdu: &[u8]) -> Result<Request<'static>, ExceptionCode> {
    let (&function, body) = pdu.split_first().ok_or(ExceptionCode::IllegalFunction)?;
    match function {
        0x01 => words(body).map(|[addr, qty]| Request::ReadCoils(addr, qty)),
        0x02 => words(body).map(|[addr, qty]| Request::ReadDiscreteInputs(addr, qty)),
        0x03 => words(body).map(|[addr, qty]| Request::ReadHoldingRegisters(addr, qty)),
        0x04 => words(body).map(|[addr, qty]| Request::ReadInputRegisters(addr, qty)),
        0x05 => match words(body)? {
            [addr, 0xFF00] => Ok(Request::WriteSingleCoil(addr, true)),
            [addr, 0x0000] => Ok(Request::WriteSingleCoil(addr, false)),
            _ => Err(ExceptionCode::IllegalDataValue),
        },
        0x06 => words(body).map(|[addr, value]| Request::WriteSingleRegister(addr, value)),
        0x0F => {
            let ([addr, qty], packed) = counted::<2>(body)?;
            if !(1..=0x07B0).contains(&qty) || packed.len() != usize::from(qty).div_ceil(8) {
                return Err(ExceptionCode::IllegalDataValue);
            }
            let coils = (0..usize::from(qty))
                .map(|index| packed[index / 8] >> (index % 8) & 1 == 1)
                .collect();
            Ok(Request::WriteMultipleCoils(addr, Cow::Owned(coils)))
        }
        0x10 => {
            let ([addr, qty], data) = counted::<2>(body)?;
            let values = registers(qty, 123, data)?;
            Ok(Request::WriteMultipleRegisters(addr, Cow::Owned(values)))
        }
        0x16 => words(body)
            .map(|[addr, and_mask, or_mask]| Request::MaskWriteRegister(addr, and_mask, or_mask)),
        0x17 => {
            let ([read_addr, read_qty, write_addr, write_qty], data) = counted::<4>(body)?;
            let values = registers(write_qty, 121, data)?;
            Ok(Request::ReadWriteMultipleRegisters(
                read_addr,
                read_qty,
                write_addr,
                Cow::Owned(values),
            ))
        }
        0x07 | 0x0B | 0x0C | 0x11 if !body.is_empty() => Err(ExceptionCode::IllegalDataValue),
        0x11 => Ok(Request::ReportServerId),
        0x07 | 0x08 | 0x0B | 0x0C | 0x14 | 0x15 | 0x18 => {
            Ok(Request::Custom(function, Cow::Owned(body.to_vec())))
        }
        0x2B => match *body {
            [MEI_DEVICE_IDENTIFICATION, code, object] => ReadCode::try_from_value(code)
                .map(|code| Request::ReadDeviceIdentification(code, object))
                .ok_or(ExceptionCode::IllegalDataValue),
            [] | [MEI_DEVICE_IDENTIFICATION, ..] => Err(ExceptionCode::IllegalDataValue),
            _ => Err(ExceptionCode::IllegalFunction),
        },
        _ => Err(ExceptionCode::IllegalFunction),
    }
}

/// Response PDU for `function`. A response the PDU cannot hold becomes exception 04.
pub fn encode_response(function: u8, outcome: &Result<Response, ExceptionCode>) -> Vec<u8> {
    let exception = |code: ExceptionCode| vec![function | 0x80, u8::from(code)];
    let pdu = match outcome {
        Err(code) => return exception(*code),
        Ok(response) => encode_body(response),
    };
    match pdu {
        Some(pdu) if pdu.len() <= MAX_PDU => pdu,
        _ => exception(ExceptionCode::ServerDeviceFailure),
    }
}

fn encode_body(response: &Response) -> Option<Vec<u8>> {
    let pdu = match response {
        Response::ReadCoils(bits) => with_count(0x01, pack(bits))?,
        Response::ReadDiscreteInputs(bits) => with_count(0x02, pack(bits))?,
        Response::ReadHoldingRegisters(values) => with_count(0x03, big_endian(values))?,
        Response::ReadInputRegisters(values) => with_count(0x04, big_endian(values))?,
        Response::ReadWriteMultipleRegisters(values) => with_count(0x17, big_endian(values))?,
        Response::WriteSingleCoil(addr, on) => {
            fields(0x05, &[*addr, if *on { 0xFF00 } else { 0x0000 }])
        }
        Response::WriteSingleRegister(addr, value) => fields(0x06, &[*addr, *value]),
        Response::WriteMultipleCoils(addr, qty) => fields(0x0F, &[*addr, *qty]),
        Response::WriteMultipleRegisters(addr, qty) => fields(0x10, &[*addr, *qty]),
        Response::MaskWriteRegister(addr, and_mask, or_mask) => {
            fields(0x16, &[*addr, *and_mask, *or_mask])
        }
        Response::Custom(function, bytes) => [&[*function], bytes.as_ref()].concat(),
        // The handler builds these two as custom PDUs.
        Response::ReportServerId(..) | Response::ReadDeviceIdentification(..) => return None,
    };
    Some(pdu)
}

fn with_count(function: u8, data: Vec<u8>) -> Option<Vec<u8>> {
    let count = u8::try_from(data.len()).ok()?;
    Some([&[function, count], data.as_slice()].concat())
}

fn fields(function: u8, values: &[u16]) -> Vec<u8> {
    [vec![function], big_endian(values)].concat()
}

fn big_endian(values: &[u16]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_be_bytes())
        .collect()
}

fn pack(bits: &[bool]) -> Vec<u8> {
    bits.chunks(8)
        .map(|chunk| {
            chunk
                .iter()
                .enumerate()
                .fold(0, |byte, (bit, on)| byte | u8::from(*on) << bit)
        })
        .collect()
}

/// Exactly `N` words. Any other length is an illegal data value.
pub fn words<const N: usize>(bytes: &[u8]) -> Result<[u16; N], ExceptionCode> {
    if bytes.len() != 2 * N {
        return Err(ExceptionCode::IllegalDataValue);
    }
    Ok(std::array::from_fn(|index| {
        u16::from_be_bytes([bytes[2 * index], bytes[2 * index + 1]])
    }))
}

/// `N` words, a byte count, and exactly that many bytes.
fn counted<const N: usize>(body: &[u8]) -> Result<([u16; N], &[u8]), ExceptionCode> {
    let (head, tail) = body
        .split_at_checked(2 * N)
        .ok_or(ExceptionCode::IllegalDataValue)?;
    match tail.split_first() {
        Some((count, data)) if usize::from(*count) == data.len() => Ok((words(head)?, data)),
        _ => Err(ExceptionCode::IllegalDataValue),
    }
}

fn registers(qty: u16, max: u16, data: &[u8]) -> Result<Vec<u16>, ExceptionCode> {
    if !(1..=max).contains(&qty) || data.len() != 2 * usize::from(qty) {
        return Err(ExceptionCode::IllegalDataValue);
    }
    Ok(data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
        .collect())
}
