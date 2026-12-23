use crate::pdu::words;
use crate::runtime::{Diagnostics, ModbusData};
use tokio_modbus::bytes::Bytes;
use tokio_modbus::prelude::*;

/// Name reported for server id and device identification.
const PRODUCT_NAME: &[u8] = b"mb-rs";

const MAX_FILE_RECORD: u16 = 0x270F;
const FILE_REFERENCE_TYPE: u8 = 6;

/// Event log bits. A receive event has bit 7 set, and a send event has bit 6 set and bit 7 clear.
const RECEIVE_EVENT: u8 = 0x80;
const RECEIVE_COMMUNICATION_ERROR: u8 = 0x02;
const RECEIVE_BROADCAST: u8 = 0x40;
const SEND_EVENT: u8 = 0x40;
const LISTEN_ONLY: u8 = 0x20;
const ENTERED_LISTEN_ONLY_EVENT: u8 = 0x04;
const RESTART_EVENT: u8 = 0x00;

/// Apply one request, or record why it could not be decoded.
///
/// Unit 0 is a broadcast: only writes run, and the caller sends nothing.
pub fn process(
    data: &mut ModbusData,
    decoded: Result<Request<'static>, ExceptionCode>,
    unit: u8,
    silence_writes: bool,
) -> Result<Option<Response>, ExceptionCode> {
    let broadcast = unit == 0;
    let listening = data.diagnostics.listen_only;
    data.diagnostics.received(broadcast);

    if !broadcast
        && let Ok(request) = &decoded
        && let Some(outcome) = restart_communications(data, request)
    {
        return outcome;
    }

    let outcome = match decoded {
        _ if listening => Ok(None),
        Err(exception) => Err(exception),
        Ok(request) => {
            let write = is_write(&request);
            if (broadcast && !write) || (silence_writes && write) {
                Ok(None)
            } else {
                let outcome = dispatch(data, &request, unit);
                if matches!(outcome, Ok(Some(_))) && counts_event(&request) {
                    let count = &mut data.diagnostics.event_count;
                    *count = count.saturating_add(1);
                }
                outcome
            }
        }
    };
    data.diagnostics.finished(&outcome, broadcast);
    outcome
}

#[cfg(test)]
pub fn handle_request(
    data: &mut ModbusData,
    request: Request<'static>,
    unit: u8,
) -> Result<Option<Response>, ExceptionCode> {
    process(data, Ok(request), unit, false)
}

impl Diagnostics {
    fn received(&mut self, broadcast: bool) {
        self.message_count = self.message_count.saturating_add(1);
        self.server_message_count = self.server_message_count.saturating_add(1);
        let broadcast = if broadcast { RECEIVE_BROADCAST } else { 0 };
        self.push_event(RECEIVE_EVENT | broadcast | self.listen_only_bit());
    }

    pub fn communication_error(&mut self) {
        self.comm_error_count = self.comm_error_count.saturating_add(1);
        self.push_event(RECEIVE_EVENT | RECEIVE_COMMUNICATION_ERROR | self.listen_only_bit());
    }

    fn finished(&mut self, outcome: &Result<Option<Response>, ExceptionCode>, broadcast: bool) {
        let mut event = SEND_EVENT | self.listen_only_bit();
        if let Err(exception) = outcome {
            self.exception_count = self.exception_count.saturating_add(1);
            let bit = match u8::from(*exception) {
                1..=3 => 0x01,
                4 => 0x02,
                5 | 6 => 0x04,
                7 => 0x08,
                _ => 0,
            };
            if !broadcast {
                event |= bit;
            }
        }
        if broadcast || matches!(outcome, Ok(None)) {
            self.no_response_count = self.no_response_count.saturating_add(1);
        }
        self.push_event(event);
    }

    fn listen_only_bit(&self) -> u8 {
        if self.listen_only { LISTEN_ONLY } else { 0 }
    }

    /// Newest first. The log keeps 64 events.
    fn push_event(&mut self, event: u8) {
        self.events.push_front(event);
        self.events.truncate(64);
    }

    /// Reset the counters and the diagnostic register. The event log is separate.
    fn clear_counters(&mut self) {
        *self = Self {
            delimiter: self.delimiter,
            listen_only: self.listen_only,
            events: std::mem::take(&mut self.events),
            ..Self::default()
        };
    }
}

fn dispatch(
    data: &mut ModbusData,
    request: &Request<'static>,
    unit: u8,
) -> Result<Option<Response>, ExceptionCode> {
    let response = match request {
        Request::ReadCoils(addr, qty) => {
            check_qty(*qty, 1, 2000)?;
            let range = span(*addr, *qty, data.coils.len())?;
            Response::ReadCoils(data.coils[range].to_vec())
        }
        Request::ReadDiscreteInputs(addr, qty) => {
            check_qty(*qty, 1, 2000)?;
            let range = span(*addr, *qty, data.discrete_inputs.len())?;
            Response::ReadDiscreteInputs(data.discrete_inputs[range].to_vec())
        }
        Request::ReadHoldingRegisters(addr, qty) => {
            check_qty(*qty, 1, 125)?;
            let range = span(*addr, *qty, data.holding_registers.len())?;
            Response::ReadHoldingRegisters(data.holding_registers[range].to_vec())
        }
        Request::ReadInputRegisters(addr, qty) => {
            check_qty(*qty, 1, 125)?;
            let range = span(*addr, *qty, data.input_registers.len())?;
            Response::ReadInputRegisters(data.input_registers[range].to_vec())
        }
        Request::WriteSingleCoil(addr, value) => {
            let index = single_index(*addr, data.coils.len())?;
            data.coils[index] = *value;
            Response::WriteSingleCoil(*addr, *value)
        }
        Request::WriteSingleRegister(addr, value) => {
            let index = single_index(*addr, data.holding_registers.len())?;
            data.holding_registers[index] = *value;
            Response::WriteSingleRegister(*addr, *value)
        }
        Request::WriteMultipleCoils(addr, values) => {
            let qty = u16::try_from(values.len()).map_err(|_| ExceptionCode::IllegalDataValue)?;
            check_qty(qty, 1, 0x07B0)?;
            let range = span(*addr, qty, data.coils.len())?;
            for (slot, value) in data.coils[range].iter_mut().zip(values.iter()) {
                *slot = *value;
            }
            Response::WriteMultipleCoils(*addr, qty)
        }
        Request::WriteMultipleRegisters(addr, values) => {
            let qty = u16::try_from(values.len()).map_err(|_| ExceptionCode::IllegalDataValue)?;
            check_qty(qty, 1, 123)?;
            let range = span(*addr, qty, data.holding_registers.len())?;
            for (slot, value) in data.holding_registers[range].iter_mut().zip(values.iter()) {
                *slot = *value;
            }
            Response::WriteMultipleRegisters(*addr, qty)
        }
        Request::MaskWriteRegister(addr, and_mask, or_mask) => {
            let index = single_index(*addr, data.holding_registers.len())?;
            let current = data.holding_registers[index];
            data.holding_registers[index] = (current & and_mask) | (or_mask & !and_mask);
            Response::MaskWriteRegister(*addr, *and_mask, *or_mask)
        }
        Request::ReadWriteMultipleRegisters(read_addr, read_qty, write_addr, words) => {
            let write_qty =
                u16::try_from(words.len()).map_err(|_| ExceptionCode::IllegalDataValue)?;
            check_qty(*read_qty, 1, 125)?;
            check_qty(write_qty, 1, 0x0079)?;
            let read_range = span(*read_addr, *read_qty, data.holding_registers.len())?;
            let write_range = span(*write_addr, write_qty, data.holding_registers.len())?;
            for (slot, value) in data.holding_registers[write_range]
                .iter_mut()
                .zip(words.iter())
            {
                *slot = *value;
            }
            Response::ReadWriteMultipleRegisters(data.holding_registers[read_range].to_vec())
        }
        Request::ReportServerId => {
            let name = PRODUCT_NAME;
            let mut payload = Vec::with_capacity(3 + name.len());
            let byte_count = u8::try_from(2 + name.len()).expect("server id fits in the PDU");
            payload.push(byte_count);
            payload.push(unit);
            payload.push(0xFF);
            payload.extend_from_slice(name);
            Response::Custom(0x11, Bytes::from(payload))
        }
        Request::ReadDeviceIdentification(code, object_id) => {
            let code_value = code.value();
            let payload = device_identification_payload(code_value, *object_id)?;
            Response::Custom(0x2B, Bytes::from(payload))
        }
        Request::Custom(0x07, _) => {
            Response::Custom(0x07, Bytes::from(vec![exception_status(data)]))
        }
        Request::Custom(0x08, bytes) => match diagnostics(data, bytes)? {
            Some(reply) => Response::Custom(0x08, Bytes::from(reply)),
            None => return Ok(None),
        },
        Request::Custom(0x0B, _) => Response::Custom(
            0x0B,
            Bytes::from(word_pair(0x0000, data.diagnostics.event_count)),
        ),
        Request::Custom(0x0C, _) => Response::Custom(0x0C, Bytes::from(event_log(data))),
        Request::Custom(0x14, bytes) => {
            Response::Custom(0x14, Bytes::from(read_file(data, bytes)?))
        }
        Request::Custom(0x15, bytes) => {
            Response::Custom(0x15, Bytes::from(write_file(data, bytes)?))
        }
        Request::Custom(0x18, bytes) => {
            Response::Custom(0x18, Bytes::from(read_fifo(data, bytes)?))
        }
        Request::Custom(_, _) => return Err(ExceptionCode::IllegalFunction),
    };
    Ok(Some(response))
}

fn check_qty(qty: u16, min: u16, max: u16) -> Result<(), ExceptionCode> {
    if (min..=max).contains(&qty) {
        Ok(())
    } else {
        Err(ExceptionCode::IllegalDataValue)
    }
}

fn span(start: u16, qty: u16, len: usize) -> Result<std::ops::Range<usize>, ExceptionCode> {
    let end = u32::from(start)
        .checked_add(u32::from(qty))
        .ok_or(ExceptionCode::IllegalDataAddress)?;
    if end > 65536 || end > u32::try_from(len).unwrap_or(u32::MAX) {
        return Err(ExceptionCode::IllegalDataAddress);
    }
    Ok(usize::from(start)..end as usize)
}

fn single_index(addr: u16, len: usize) -> Result<usize, ExceptionCode> {
    let index = usize::from(addr);
    if index < len {
        Ok(index)
    } else {
        Err(ExceptionCode::IllegalDataAddress)
    }
}

fn exception_status(data: &ModbusData) -> u8 {
    let mut status = 0u8;
    for (bit, coil) in data.coils.iter().take(8).enumerate() {
        if *coil {
            status |= 1 << bit;
        }
    }
    status
}

fn word_pair(first: u16, second: u16) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(4);
    bytes.extend(first.to_be_bytes());
    bytes.extend(second.to_be_bytes());
    bytes
}

/// Function 08. `None` means the sub-function sends no response.
///
/// An unknown sub-function is exception 01, and a data field the specification does not list is
/// exception 03. Restart is handled before this, except in a broadcast, which never gets here.
fn diagnostics(data: &mut ModbusData, bytes: &[u8]) -> Result<Option<Vec<u8>>, ExceptionCode> {
    let (sub, field) = bytes
        .split_at_checked(2)
        .ok_or(ExceptionCode::IllegalDataValue)?;
    let sub = u16::from_be_bytes([sub[0], sub[1]]);
    if sub == 0x0000 {
        // Any number of data words comes back unchanged.
        if field.is_empty() || !field.len().is_multiple_of(2) {
            return Err(ExceptionCode::IllegalDataValue);
        }
        return Ok(Some(bytes.to_vec()));
    }
    if !matches!(sub, 0x0001..=0x0004 | 0x000A..=0x0012 | 0x0014) {
        return Err(ExceptionCode::IllegalFunction);
    }
    let [word] = words(field)?;
    let valid = match sub {
        0x0001 => matches!(word, 0x0000 | 0xFF00),
        0x0003 => word & 0x00FF == 0,
        _ => word == 0,
    };
    if !valid {
        return Err(ExceptionCode::IllegalDataValue);
    }
    let state = &mut data.diagnostics;
    let reply = match sub {
        0x0002 => state.register,
        0x0003 => {
            state.delimiter = (word >> 8) as u8;
            word
        }
        0x0004 => {
            state.listen_only = true;
            state.push_event(ENTERED_LISTEN_ONLY_EVENT);
            return Ok(None);
        }
        0x000A => {
            state.clear_counters();
            word
        }
        0x000B => state.message_count,
        0x000C => state.comm_error_count,
        0x000D => state.exception_count,
        0x000E => state.server_message_count,
        0x000F => state.no_response_count,
        0x0010 => state.nak_count,
        0x0011 => state.busy_count,
        0x0012 => state.overrun_count,
        0x0014 => {
            state.overrun_count = 0;
            word
        }
        _ => word,
    };
    Ok(Some(word_pair(sub, reply)))
}

/// Function 08 sub-function 01 with a listed data field. `None` means another request.
///
/// It is the only request that runs in listen-only mode, and then it sends no response.
fn restart_communications(
    data: &mut ModbusData,
    request: &Request<'static>,
) -> Option<Result<Option<Response>, ExceptionCode>> {
    let Request::Custom(0x08, bytes) = request else {
        return None;
    };
    let Ok([0x0001, word @ (0x0000 | 0xFF00)]) = words(bytes) else {
        return None;
    };
    let state = &mut data.diagnostics;
    let response =
        (!state.listen_only).then(|| Response::Custom(0x08, Bytes::copy_from_slice(bytes)));
    // The specification sends the response before the restart.
    state.push_event(SEND_EVENT | state.listen_only_bit());
    state.listen_only = false;
    state.clear_counters();
    if word == 0xFF00 {
        state.events.clear();
    }
    state.push_event(RESTART_EVENT);
    Some(Ok(response))
}

fn counts_event(request: &Request<'_>) -> bool {
    matches!(
        request,
        Request::ReadCoils(_, _)
            | Request::ReadDiscreteInputs(_, _)
            | Request::ReadHoldingRegisters(_, _)
            | Request::ReadInputRegisters(_, _)
            | Request::WriteSingleCoil(_, _)
            | Request::WriteSingleRegister(_, _)
            | Request::WriteMultipleCoils(_, _)
            | Request::WriteMultipleRegisters(_, _)
            | Request::MaskWriteRegister(_, _, _)
            | Request::ReadWriteMultipleRegisters(_, _, _, _)
            | Request::ReportServerId
            | Request::Custom(0x14 | 0x15 | 0x18, _)
    )
}

fn event_log(data: &ModbusData) -> Vec<u8> {
    let events: Vec<u8> = data.diagnostics.events.iter().copied().collect();
    let byte_count = 6 + events.len();
    let mut bytes = Vec::with_capacity(1 + byte_count);
    bytes.push(u8::try_from(byte_count).unwrap_or(u8::MAX));
    bytes.extend(0x0000u16.to_be_bytes());
    bytes.extend(data.diagnostics.event_count.to_be_bytes());
    bytes.extend(data.diagnostics.message_count.to_be_bytes());
    bytes.extend(events);
    bytes
}

fn read_fifo(data: &ModbusData, bytes: &[u8]) -> Result<Vec<u8>, ExceptionCode> {
    if bytes.len() != 2 {
        return Err(ExceptionCode::IllegalDataValue);
    }
    let addr = u16::from_be_bytes([bytes[0], bytes[1]]);
    let index = single_index(addr, data.holding_registers.len())?;
    let count = data.holding_registers[index];
    if count > 31 {
        return Err(ExceptionCode::IllegalDataValue);
    }
    let start = index + 1;
    let end = start + usize::from(count);
    if end > data.holding_registers.len() {
        return Err(ExceptionCode::IllegalDataAddress);
    }
    let byte_count = 2 + count * 2;
    let mut response = Vec::with_capacity(2 + usize::from(byte_count));
    response.extend(byte_count.to_be_bytes());
    response.extend(count.to_be_bytes());
    for value in &data.holding_registers[start..end] {
        response.extend(value.to_be_bytes());
    }
    Ok(response)
}

fn read_file(data: &ModbusData, bytes: &[u8]) -> Result<Vec<u8>, ExceptionCode> {
    let groups = parse_read_groups(bytes)?;
    let mut body = Vec::new();
    for group in groups {
        let values = file_values(data, group.file, group.record, group.length)?;
        let sub_len = 1 + values.len() * 2;
        body.push(u8::try_from(sub_len).map_err(|_| ExceptionCode::IllegalDataValue)?);
        body.push(FILE_REFERENCE_TYPE);
        for value in values {
            body.extend(value.to_be_bytes());
        }
    }
    if body.is_empty() || body.len() > 0xF5 {
        return Err(ExceptionCode::IllegalDataValue);
    }
    let mut response = Vec::with_capacity(1 + body.len());
    response.push(u8::try_from(body.len()).unwrap_or(u8::MAX));
    response.extend(body);
    Ok(response)
}

fn write_file(data: &mut ModbusData, bytes: &[u8]) -> Result<Vec<u8>, ExceptionCode> {
    let groups = parse_write_groups(bytes)?;
    for group in &groups {
        let end = u32::from(group.record) + u32::try_from(group.values.len()).unwrap_or(u32::MAX);
        if group.file == 0 || group.record > MAX_FILE_RECORD || end > u32::from(MAX_FILE_RECORD) + 1
        {
            return Err(ExceptionCode::IllegalDataAddress);
        }
    }
    for group in &groups {
        for (offset, value) in group.values.iter().enumerate() {
            let record = group.record + u16::try_from(offset).unwrap_or(u16::MAX);
            data.files.insert((group.file, record), *value);
        }
    }
    Ok(bytes.to_vec())
}

struct ReadGroup {
    file: u16,
    record: u16,
    length: u16,
}

struct WriteGroup {
    file: u16,
    record: u16,
    values: Vec<u16>,
}

fn parse_read_groups(bytes: &[u8]) -> Result<Vec<ReadGroup>, ExceptionCode> {
    if bytes.is_empty() {
        return Err(ExceptionCode::IllegalDataValue);
    }
    let byte_count = usize::from(bytes[0]);
    if byte_count != bytes.len() - 1 || !(0x07..=0xF5).contains(&byte_count) || byte_count % 7 != 0
    {
        return Err(ExceptionCode::IllegalDataValue);
    }
    let mut groups = Vec::new();
    for chunk in bytes[1..].chunks(7) {
        if chunk[0] != FILE_REFERENCE_TYPE {
            return Err(ExceptionCode::IllegalDataAddress);
        }
        groups.push(ReadGroup {
            file: u16::from_be_bytes([chunk[1], chunk[2]]),
            record: u16::from_be_bytes([chunk[3], chunk[4]]),
            length: u16::from_be_bytes([chunk[5], chunk[6]]),
        });
    }
    Ok(groups)
}

fn parse_write_groups(bytes: &[u8]) -> Result<Vec<WriteGroup>, ExceptionCode> {
    if bytes.is_empty() {
        return Err(ExceptionCode::IllegalDataValue);
    }
    let byte_count = usize::from(bytes[0]);
    if byte_count != bytes.len() - 1 || !(0x09..=0xFB).contains(&byte_count) {
        return Err(ExceptionCode::IllegalDataValue);
    }
    let mut groups = Vec::new();
    let mut offset = 1;
    while offset < bytes.len() {
        if offset + 7 > bytes.len() || bytes[offset] != FILE_REFERENCE_TYPE {
            return Err(ExceptionCode::IllegalDataAddress);
        }
        let file = u16::from_be_bytes([bytes[offset + 1], bytes[offset + 2]]);
        let record = u16::from_be_bytes([bytes[offset + 3], bytes[offset + 4]]);
        let length = usize::from(u16::from_be_bytes([bytes[offset + 5], bytes[offset + 6]]));
        let data_at = offset + 7;
        let data_end = data_at + length * 2;
        if length == 0 || data_end > bytes.len() {
            return Err(ExceptionCode::IllegalDataValue);
        }
        let mut values = Vec::with_capacity(length);
        for pair in bytes[data_at..data_end].chunks(2) {
            values.push(u16::from_be_bytes([pair[0], pair[1]]));
        }
        groups.push(WriteGroup {
            file,
            record,
            values,
        });
        offset = data_end;
    }
    Ok(groups)
}

fn file_values(
    data: &ModbusData,
    file: u16,
    record: u16,
    length: u16,
) -> Result<Vec<u16>, ExceptionCode> {
    if length == 0 {
        return Err(ExceptionCode::IllegalDataValue);
    }
    let end = u32::from(record) + u32::from(length);
    if file == 0 || record > MAX_FILE_RECORD || end > u32::from(MAX_FILE_RECORD) + 1 {
        return Err(ExceptionCode::IllegalDataAddress);
    }
    Ok((0..length)
        .map(|offset| {
            data.files
                .get(&(file, record + offset))
                .copied()
                .unwrap_or(0)
        })
        .collect())
}

/// Build the bytes that follow function code 0x2B for MEI type 14.
pub fn device_identification_payload(
    read_code: u8,
    object_id: u8,
) -> Result<Vec<u8>, ExceptionCode> {
    let objects = device_objects();
    let selected: Vec<(u8, &'static [u8])> = match read_code {
        0x01..=0x03 => {
            let max = if read_code == 0x01 { 0x02 } else { 0x06 };
            let matched: Vec<_> = objects
                .iter()
                .copied()
                .filter(|(id, _)| *id >= object_id && *id <= max)
                .collect();
            if matched.is_empty() {
                objects.into_iter().filter(|(id, _)| *id <= max).collect()
            } else {
                matched
            }
        }
        0x04 => {
            let object = objects
                .into_iter()
                .find(|(id, _)| *id == object_id)
                .ok_or(ExceptionCode::IllegalDataAddress)?;
            vec![object]
        }
        _ => return Err(ExceptionCode::IllegalDataValue),
    };
    let mut payload = vec![0x0E, read_code, 0x82, 0x00, 0x00, selected.len() as u8];
    for (id, value) in selected {
        payload.push(id);
        payload.push(u8::try_from(value.len()).map_err(|_| ExceptionCode::IllegalDataValue)?);
        payload.extend(value);
    }
    Ok(payload)
}

fn device_objects() -> Vec<(u8, &'static [u8])> {
    vec![
        (0x00, PRODUCT_NAME),
        (0x01, b"mb"),
        (0x02, env!("CARGO_PKG_VERSION").as_bytes()),
        (0x03, env!("CARGO_PKG_REPOSITORY").as_bytes()),
        (0x04, PRODUCT_NAME),
        (0x05, b"memory-server"),
        (0x06, b""),
    ]
}

/// A write request changes coils, holding registers, or file records.
pub(crate) fn is_write(request: &Request<'_>) -> bool {
    matches!(
        request,
        Request::WriteSingleCoil(_, _)
            | Request::WriteSingleRegister(_, _)
            | Request::WriteMultipleCoils(_, _)
            | Request::WriteMultipleRegisters(_, _)
            | Request::MaskWriteRegister(_, _, _)
            | Request::ReadWriteMultipleRegisters(_, _, _, _)
            | Request::Custom(0x15, _)
    )
}

/// One verbose line: station, function, start address, quantity, and outcome.
pub fn summarize(
    station: u8,
    request: &Request<'_>,
    outcome: &Result<Option<Response>, ExceptionCode>,
) -> String {
    let function = request.function_code().value();
    let (addr, qty) = request_span(request);
    let addr = addr
        .map(|value| value.to_string())
        .unwrap_or_else(|| "-".to_string());
    let qty = qty
        .map(|value| value.to_string())
        .unwrap_or_else(|| "-".to_string());
    let result = match outcome {
        Ok(Some(_)) => "ok".to_string(),
        Ok(None) => "no-response".to_string(),
        Err(code) => format!("exception 0x{:02X}", u8::from(*code)),
    };
    format!("station={station} fc=0x{function:02X} addr={addr} qty={qty} result={result}")
}

fn request_span(request: &Request<'_>) -> (Option<u16>, Option<u16>) {
    match request {
        Request::ReadCoils(addr, qty)
        | Request::ReadDiscreteInputs(addr, qty)
        | Request::ReadHoldingRegisters(addr, qty)
        | Request::ReadInputRegisters(addr, qty) => (Some(*addr), Some(*qty)),
        Request::WriteSingleCoil(addr, _)
        | Request::WriteSingleRegister(addr, _)
        | Request::MaskWriteRegister(addr, _, _) => (Some(*addr), Some(1)),
        Request::WriteMultipleCoils(addr, values) => {
            (Some(*addr), u16::try_from(values.len()).ok())
        }
        Request::WriteMultipleRegisters(addr, values) => {
            (Some(*addr), u16::try_from(values.len()).ok())
        }
        Request::ReadWriteMultipleRegisters(addr, qty, _, _) => (Some(*addr), Some(*qty)),
        Request::Custom(0x18, bytes) if bytes.len() >= 2 => {
            (Some(u16::from_be_bytes([bytes[0], bytes[1]])), None)
        }
        _ => (None, None),
    }
}
