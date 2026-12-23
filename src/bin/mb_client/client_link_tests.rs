//! Replies from devices that answer late, wrongly, or not at all.

use std::time::Duration;

use crate::ascii::{LINE_FEED, encode};
use crate::ascii_link::AsciiLink;
use crate::cli::{Cli, Command, Common, ReadArea};
use crate::link::{CheckedClient, ReplyFilter, SerialLine};
use crate::rtu::crc16;
use crate::serial::{DataBits, Parity, StopBits};
use crate::session::{Access, check_station, transport_retries};
use clap::Parser;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::time::timeout;
use tokio_modbus::client::{Context, Reader, Writer, rtu, tcp};
use tokio_modbus::prelude::{Client, ExceptionCode, Request, Response, Slave};

const WAIT: Duration = Duration::from_millis(300);

fn hex(text: &str) -> Vec<u8> {
    let digits: String = text.split_whitespace().collect();
    (0..digits.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&digits[at..at + 2], 16).unwrap())
        .collect()
}

fn framed(text: &str) -> Vec<u8> {
    let mut frame = hex(text);
    frame.extend(crc16(&frame).to_le_bytes());
    frame
}

fn tcp_client(unit: u8) -> (Context, DuplexStream) {
    let (near, device) = tokio::io::duplex(4096);
    let inner = tcp::attach_slave(ReplyFilter::tcp(near), Slave(unit));
    (CheckedClient::context(inner, unit, None), device)
}

fn rtu_client(station: u8) -> (Context, DuplexStream) {
    let (near, device) = tokio::io::duplex(4096);
    let line = SerialLine {
        gap: Duration::from_millis(4),
        baud: 115_200,
        bits_per_character: 11,
        longest_frame: 256,
    };
    let inner = rtu::attach_slave(ReplyFilter::rtu(near, line.gap), Slave(station));
    (CheckedClient::context(inner, station, Some(line)), device)
}

/// Read one request, then send each reply after a pause.
fn device(mut stream: DuplexStream, replies: Vec<Vec<u8>>) -> tokio::task::JoinHandle<Vec<u8>> {
    tokio::spawn(async move {
        let mut request = vec![0u8; 512];
        let size = stream.read(&mut request).await.unwrap();
        request.truncate(size);
        for reply in replies {
            stream.write_all(&reply).await.unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(2 * WAIT).await;
        request
    })
}

#[tokio::test]
async fn a_wrong_reply_is_an_error_not_a_panic_or_accepted_data() {
    let mask = Request::MaskWriteRegister(4, 0xF2, 0x25);
    let file = || Request::Custom(0x14, hex("07 06 0004 0001 0002").into());
    for (request, pdu) in [
        (Request::ReadCoils(0, 9), "01 01 ff"),
        (Request::ReadHoldingRegisters(0, 2), "03 02 0007"),
        (Request::ReadHoldingRegisters(0, 1), "03 04 0007 0008"),
        (Request::WriteSingleCoil(0, true), "05 0000 0000"),
        (Request::WriteSingleRegister(0, 7), "06 0000 0063"),
        (
            Request::WriteMultipleRegisters(0, vec![7, 8].into()),
            "10 0000 0001",
        ),
        (mask, "16 0004 00f2 0024"),
        (
            Request::Custom(0x08, hex("0000 a537").into()),
            "08 0000 a538",
        ),
        (
            Request::Custom(0x18, hex("0000").into()),
            "18 0006 0003 0001 0002",
        ),
        (file(), "14 04 03 06 0001"),
    ] {
        let (mut client, stream) = rtu_client(1);
        device(stream, vec![framed(&format!("01 {pdu}"))]);
        let result = timeout(WAIT, client.call(request.clone())).await.unwrap();
        let text = result.unwrap_err().to_string();
        assert!(text.contains("does not match"), "{request:?}: {text}");
    }
    let (mut client, stream) = rtu_client(1);
    device(stream, vec![framed("01 14 06 05 06 0001 0002")]);
    let reply = timeout(WAIT, client.call(file())).await.unwrap();
    assert!(
        matches!(reply, Ok(Ok(Response::Custom(0x14, _)))),
        "{reply:?}"
    );
}

#[tokio::test]
async fn tcp_skips_other_transactions_and_other_units() {
    let (mut client, stream) = tcp_client(1);
    device(
        stream,
        vec![
            hex("0009 0000 0005 01 03 02 1111"),
            hex("0000 0001 0005 01 03 02 2222"),
            hex("0000 0000 0005 09 03 02 3333"),
            hex("0000 0000 0005 01 03 02 0007"),
        ],
    );
    let values = timeout(WAIT, client.read_holding_registers(0, 1)).await;
    assert_eq!(values.unwrap().unwrap().unwrap(), [7]);
}

#[tokio::test]
async fn the_unit_of_a_direct_device_is_not_significant() {
    let (mut client, stream) = tcp_client(255);
    let seen = device(stream, vec![hex("0000 0000 0005 01 03 02 0007")]);
    let values = timeout(WAIT, client.read_holding_registers(0, 1)).await;
    assert_eq!(values.unwrap().unwrap().unwrap(), [7]);
    assert_eq!(seen.await.unwrap()[6], 0xFF);
}

#[tokio::test]
async fn rtu_skips_other_stations_and_joins_a_split_reply() {
    let (mut client, stream) = rtu_client(1);
    let reply = framed("01 03 02 0007");
    device(
        stream,
        vec![
            framed("02 03 02 1111"),
            reply[..3].to_vec(),
            reply[3..].to_vec(),
        ],
    );
    let values = timeout(WAIT, client.read_holding_registers(0, 1)).await;
    assert_eq!(values.unwrap().unwrap().unwrap(), [7]);
}

#[tokio::test]
async fn split_diagnostic_and_file_replies_are_complete() {
    for (request, pdu) in [
        (
            Request::Custom(0x08, hex("0000 a537 1122").into()),
            "08 0000 a537 1122",
        ),
        (
            Request::Custom(0x15, hex("09 06 0004 0007 0001 06af").into()),
            "15 09 06 0004 0007 0001 06af",
        ),
    ] {
        let (mut client, stream) = rtu_client(1);
        let reply = framed(&format!("01 {pdu}"));
        device(stream, reply.chunks(4).map(<[u8]>::to_vec).collect());
        let result = timeout(WAIT, client.call(request)).await.unwrap();
        let Ok(Ok(Response::Custom(_, bytes))) = result else {
            panic!("{result:?}");
        };
        assert_eq!(bytes.as_ref(), &hex(pdu)[1..]);
    }
}

#[tokio::test]
async fn an_rtu_exception_reply_is_reported() {
    let (mut client, stream) = rtu_client(1);
    device(stream, vec![framed("01 83 0b")]);
    let reply = timeout(WAIT, client.read_holding_registers(0, 1)).await;
    let exception = reply.unwrap().unwrap().unwrap_err();
    assert_eq!(exception, ExceptionCode::GatewayTargetDevice);
}

#[tokio::test]
async fn a_serial_broadcast_write_ends_after_the_turnaround_delay() {
    let (mut client, stream) = rtu_client(0);
    let seen = device(stream, vec![]);
    let written = timeout(2 * WAIT, client.write_single_register(0, 7)).await;
    written.unwrap().unwrap().unwrap();
    assert_eq!(seen.await.unwrap(), framed("00 06 0000 0007"));

    let (mut client, _stream) = rtu_client(0);
    let read = client.read_holding_registers(0, 1).await.unwrap_err();
    assert!(read.to_string().contains("writes only"), "{read}");
}

fn ascii_client(station: u8) -> (Context, DuplexStream) {
    let (near, device) = tokio::io::duplex(4096);
    let line = SerialLine {
        gap: Duration::ZERO,
        baud: 115_200,
        bits_per_character: 10,
        longest_frame: 513,
    };
    let link = AsciiLink::new(near, LINE_FEED);
    let inner = tcp::attach_slave(ReplyFilter::tcp(link), Slave(station));
    (CheckedClient::context(inner, station, Some(line)), device)
}

#[tokio::test]
async fn ascii_skips_damage_and_other_stations_and_joins_a_split_reply() {
    let (mut client, stream) = ascii_client(1);
    let seen = device(
        stream,
        vec![
            b":01030204D225\r\n".to_vec(),
            encode(2, &hex("03 02 1111"), LINE_FEED),
            b":0103020".to_vec(),
            b"4D224\r".to_vec(),
            b"\n".to_vec(),
        ],
    );
    let values = timeout(WAIT, client.read_holding_registers(0, 1)).await;
    assert_eq!(values.unwrap().unwrap().unwrap(), [1234]);
    assert_eq!(seen.await.unwrap()[..17], *b":010300000001FB\r\n");
}

#[tokio::test]
async fn an_ascii_broadcast_ends_without_a_reply() {
    let (mut client, stream) = ascii_client(0);
    let seen = device(stream, vec![]);
    client.write_single_register(0, 7).await.unwrap().unwrap();
    assert_eq!(
        seen.await.unwrap(),
        encode(0, &hex("06 0000 0007"), LINE_FEED)
    );
}

fn common(args: &[&str]) -> Common {
    let head = ["mb_client", "read", "holding", "--address", "0"];
    let cli = Cli::try_parse_from(head.iter().chain(args)).unwrap();
    match cli.cmd {
        Command::Read {
            area: ReadArea::Holding { common, .. },
        } => common,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_serial_line_needs_a_valid_station() {
    let check = |station: &[&str], access| {
        let common = common(&[&["--device", "/dev/null"], station].concat());
        check_station(&common, access).map_err(|err| err.to_string())
    };
    assert!(check(&[], Access::Read).unwrap_err().contains("--unit"));
    assert!(check(&["--unit", "0"], Access::Read).is_err());
    assert!(check(&["--unit", "0"], Access::Write).is_ok());
    assert!(check(&["--unit", "247"], Access::Read).is_ok());
    assert!(check(&["--unit", "248"], Access::Write).is_err());
}

#[test]
fn defaults_follow_the_implementation_guides() {
    let tcp = common(&["--ip", "127.0.0.1"]);
    assert_eq!(tcp.station(), 255);
    assert!(!common(&["--ip", "127.0.0.1", "--unit", "0"]).is_broadcast());
    assert_eq!(
        transport_retries(&common(&["--device", "x", "--unit", "0"])),
        0
    );

    let serial = tcp.serial_settings();
    assert_eq!((serial.baud, serial.bits_per_character()), (19_200, 11));
    assert_eq!(serial.stop_bits, StopBits::One);
    let ascii =
        |args: &[&str]| common(&[&["--device", "x", "--ascii"], args].concat()).serial_settings();
    assert_eq!(ascii(&[]).data_bits, DataBits::Seven);
    assert_eq!(
        (ascii(&[]).parity, ascii(&[]).stop_bits),
        (Parity::Even, StopBits::One)
    );
    let explicit = ascii(&["--data-bits", "8", "--parity", "odd", "--stop-bits", "2"]);
    assert_eq!(
        (explicit.data_bits, explicit.parity),
        (DataBits::Eight, Parity::Odd)
    );
    assert_eq!(explicit.stop_bits, StopBits::Two);
    let no_parity = common(&["--parity", "none"]).serial_settings();
    assert_eq!(no_parity.stop_bits, StopBits::Two);
}

/// A pseudo-terminal keeps the setting, although it has no RTS or CTS line to act on.
#[cfg(unix)]
#[tokio::test]
async fn flow_control_reaches_the_serial_port() {
    use serialport::{FlowControl, SerialPort, TTYPort};
    for (args, expected) in [
        (&[][..], FlowControl::None),
        (&["--flow-control", "none"], FlowControl::None),
        (&["--flow-control", "hardware"], FlowControl::Hardware),
        (&["--flow-control", "software"], FlowControl::Software),
    ] {
        let (_master, slave) = TTYPort::pair().unwrap();
        let path = slave.name().unwrap();
        let settings = common(args).serial_settings();
        let port = tokio_serial::SerialStream::open(&settings.builder(path.as_ref())).unwrap();
        assert_eq!(port.flow_control().unwrap(), expected, "{args:?}");
    }
}
