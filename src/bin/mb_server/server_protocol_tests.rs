//! Wire-level behavior: PDU parsing, RTU framing, both receive loops, and diagnostics.

use std::sync::Arc;
use std::time::Duration;

use crate::ascii::{LINE_FEED, MAX_CHARACTERS, encode, lrc};
use crate::pdu::{decode_request, encode_response};
use crate::rtu::{Expect, Framer, crc16, frame_gap};
use crate::runtime::{ModbusData, ModbusService, ServerRuntime};
use crate::serial::{DataBits, FlowControl, Parity, SerialSettings, StopBits};
use crate::serve::{RtuTiming, pop_mbap_frame, serve_ascii, serve_mbap, serve_rtu};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::RwLock;
use tokio_modbus::prelude::{ExceptionCode, Response};

type Shared = Arc<RwLock<ModbusData>>;

fn image() -> Shared {
    let mut data = ModbusData::from_seed(16, 16, 16, 16, 1);
    data.coils.fill(false);
    data.holding_registers.fill(0);
    data.holding_registers[0] = 0x04D2;
    Arc::new(RwLock::new(data))
}

fn service(data: &Shared) -> ModbusService {
    let runtime = ServerRuntime {
        units: vec![1, 2],
        verbose: false,
        idle: None,
        delay: Duration::ZERO,
        forced: None,
        silence_writes: false,
    };
    ModbusService::new(data.clone(), &runtime)
}

fn hex(text: &str) -> Vec<u8> {
    let digits: String = text.split_whitespace().collect();
    (0..digits.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&digits[at..at + 2], 16).unwrap())
        .collect()
}

fn rtu(text: &str) -> Vec<u8> {
    let mut frame = hex(text);
    frame.extend(crc16(&frame).to_le_bytes());
    frame
}

/// Everything the peer sends within 200 ms.
async fn replies(peer: &mut DuplexStream) -> Vec<u8> {
    let mut all = Vec::new();
    let mut chunk = [0u8; 512];
    while let Ok(Ok(read)) =
        tokio::time::timeout(Duration::from_millis(200), peer.read(&mut chunk)).await
    {
        if read == 0 {
            break;
        }
        all.extend_from_slice(&chunk[..read]);
    }
    all
}

fn tcp_peer(data: &Shared) -> DuplexStream {
    let (peer, mut stream) = tokio::io::duplex(4096);
    let service = service(data).direct();
    tokio::spawn(async move { serve_mbap(&mut stream, &service, None).await });
    peer
}

fn rtu_peer(data: &Shared, timing: RtuTiming) -> DuplexStream {
    let (peer, mut stream) = tokio::io::duplex(4096);
    let service = service(data);
    tokio::spawn(async move { serve_rtu(&mut stream, &service, timing, None).await });
    peer
}

fn serial_peer(data: &Shared) -> DuplexStream {
    rtu_peer(data, RtuTiming::serial(Duration::from_millis(4)))
}

async fn respond(service: &ModbusService, station: u8, pdu: &str) -> Option<Vec<u8>> {
    service.respond(station, &hex(pdu)).await
}

#[test]
fn crc_matches_the_published_examples() {
    // Serial line guide, appendix B, and the ModScan32 manual.
    assert_eq!(crc16(&hex("02 07")).to_le_bytes(), [0x41, 0x12]);
    assert_eq!(rtu("01 03 0000 0001"), hex("01 03 0000 0001 840a"));
}

#[test]
fn frame_gap_follows_the_character_length_up_to_19200_baud() {
    assert_eq!(frame_gap(9_600, 11), Duration::from_micros(4_010));
    assert_eq!(frame_gap(9_600, 10), Duration::from_micros(3_645));
    assert_eq!(frame_gap(19_200, 11), Duration::from_micros(2_005));
    assert_eq!(frame_gap(38_400, 11), Duration::from_micros(1_750));
}

#[test]
fn a_character_stays_eleven_bits_by_default() {
    let bits = |parity, stop| {
        SerialSettings::new(19_200, parity, stop, DataBits::Eight, FlowControl::None)
            .bits_per_character()
    };
    assert_eq!(bits(Parity::Even, None), 11);
    assert_eq!(bits(Parity::None, None), 11);
    assert_eq!(bits(Parity::None, Some(StopBits::One)), 10);
}

#[test]
fn malformed_requests_have_the_specified_exception() {
    use ExceptionCode::{IllegalDataValue, IllegalFunction};
    for (pdu, exception) in [
        ("03 0000", IllegalDataValue),
        ("05 0000 1234", IllegalDataValue),
        ("0f 0000 0009 01 ff", IllegalDataValue),
        ("0f 0000 0000 00", IllegalDataValue),
        ("10 0000 0002 02 0001", IllegalDataValue),
        ("10 0000 0001 03 000100", IllegalDataValue),
        ("17 0000 0001 0000 0002 02 0001", IllegalDataValue),
        ("07 00", IllegalDataValue),
        ("2b 0e 05 00", IllegalDataValue),
        ("2b 0e 01", IllegalDataValue),
        ("2b 0d 00 00", IllegalFunction),
        ("41", IllegalFunction),
    ] {
        assert_eq!(decode_request(&hex(pdu)).unwrap_err(), exception, "{pdu}");
    }
}

#[test]
fn responses_match_the_specification_examples() {
    let bits: Vec<bool> = hex("cd 6b 05")
        .iter()
        .flat_map(|byte| (0..8).map(move |bit| byte >> bit & 1 == 1))
        .take(19)
        .collect();
    for (function, response, pdu) in [
        (0x01, Response::ReadCoils(bits), "01 03 cd 6b 05"),
        (
            0x03,
            Response::ReadHoldingRegisters(vec![0x022B, 0, 0x64]),
            "03 06 022b 0000 0064",
        ),
        (0x05, Response::WriteSingleCoil(0xAC, true), "05 00ac ff00"),
        (0x0F, Response::WriteMultipleCoils(0x13, 10), "0f 0013 000a"),
        (0x10, Response::WriteMultipleRegisters(1, 2), "10 0001 0002"),
        (
            0x16,
            Response::MaskWriteRegister(4, 0xF2, 0x25),
            "16 0004 00f2 0025",
        ),
    ] {
        assert_eq!(encode_response(function, &Ok(response)), hex(pdu));
    }
    assert_eq!(
        encode_response(0x03, &Err(ExceptionCode::IllegalDataAddress)),
        [0x83, 0x02]
    );
}

#[test]
fn a_frame_is_found_after_noise_and_after_another_frame() {
    let mut framer = Framer::new(Expect::RequestsAndReplies);
    framer.push(&[0x55; 30], true);
    assert!(framer.take(true).is_none());
    let request = rtu("01 03 0000 0001");
    framer.push(&[request.clone(), request].concat(), true);
    let first = framer.take(true).unwrap();
    assert_eq!((first.station, first.skipped), (1, 30));
    assert_eq!(first.pdu, hex("03 0000 0001"));
    assert_eq!(framer.take(true).unwrap().skipped, 0);
    assert!(framer.is_empty());
}

#[test]
fn an_mbap_length_out_of_range_is_an_error() {
    assert!(pop_mbap_frame(&mut hex("0001 0000 0001 01")).is_err());
    assert!(pop_mbap_frame(&mut hex("0001 0000 00ff 01")).is_err());
    assert_eq!(
        pop_mbap_frame(&mut hex("0001 0000 0006 01 03")).unwrap(),
        None
    );
}

#[tokio::test]
async fn an_illegal_coil_value_does_not_touch_its_neighbor_in_the_same_segment() {
    let data = image();
    data.write().await.coils[1] = true;
    let mut peer = tcp_peer(&data);
    let valid = hex("0001 0000 0006 01 05 0000 ff00");
    let illegal = hex("0002 0000 0006 01 05 0001 1234");
    peer.write_all(&[valid, illegal].concat()).await.unwrap();
    assert_eq!(
        replies(&mut peer).await,
        hex("0001 0000 0006 01 05 0000 ff00 0002 0000 0003 01 85 03")
    );
    assert_eq!(data.read().await.coils[..2], [true, true]);
}

#[tokio::test]
async fn tcp_answers_a_malformed_request_and_keeps_the_connection() {
    let mut peer = tcp_peer(&image());
    for (request, reply) in [
        (
            "0001 0000 0009 01 10 0000 0002 02 0001",
            "0001 0000 0003 01 90 03",
        ),
        ("0002 0000 0005 01 2b 0e 05 00", "0002 0000 0003 01 ab 03"),
        // Another protocol id is dropped without a reply.
        ("0003 0001 0006 01 03 0000 0001", ""),
        (
            "0004 0000 0006 01 03 0000 0001",
            "0004 0000 0005 01 03 02 04d2",
        ),
    ] {
        peer.write_all(&hex(request)).await.unwrap();
        assert_eq!(replies(&mut peer).await, hex(reply), "{request}");
    }
}

#[tokio::test]
async fn tcp_units_0_and_255_are_the_device_itself() {
    let data = image();
    let service = service(&data).direct();
    for unit in [0, 1, 255] {
        assert_eq!(
            respond(&service, unit, "06 0003 0007").await,
            Some(hex("06 0003 0007")),
            "unit {unit}"
        );
    }
    assert_eq!(respond(&service, 9, "03 0000 0001").await, None);
}

#[tokio::test]
async fn an_idle_connection_closes_only_when_asked() {
    let data = image();
    let service = service(&data);
    let (_peer, mut stream) = tokio::io::duplex(64);
    let idle = Some(Duration::from_millis(20));
    serve_mbap(&mut stream, &service, idle).await.unwrap();
    serve_rtu(&mut stream, &service, RtuTiming::over_tcp(), idle)
        .await
        .unwrap();
    let open = serve_mbap(&mut stream, &service, None);
    assert!(
        tokio::time::timeout(Duration::from_millis(60), open)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn rtu_keeps_answering_after_every_kind_of_bad_input() {
    let good = rtu("01 03 0000 0001");
    let answer = rtu("01 03 02 04d2");
    let mut broken = good.clone();
    broken[7] ^= 0xFF;
    for (input, reply) in [
        (rtu("01 41"), rtu("01 c1 01")),
        (rtu("01 05 0000 1234"), rtu("01 85 03")),
        (rtu("01 0f 0000 0009 01 ff"), rtu("01 8f 03")),
        (rtu("01 10 0000 0002 02 0001"), rtu("01 90 03")),
        (rtu("01 2b 0e 05 00"), rtu("01 ab 03")),
        (rtu("01 2b 0d 00 00"), rtu("01 ab 01")),
        (rtu("09 05 0000 1234"), vec![]),
        // Another station's reply on the same bus.
        (
            rtu("09 03 14 0011 0011 0011 0011 0011 0011 0011 0011 0011 0011"),
            vec![],
        ),
        // An exception reply is never answered.
        (rtu("01 83 02"), vec![]),
        (broken.clone(), vec![]),
        (vec![0x55; 30], vec![]),
        (vec![0x55; 2000], vec![]),
    ] {
        for timing in [
            RtuTiming::serial(Duration::from_millis(4)),
            RtuTiming::over_tcp(),
        ] {
            let mut peer = rtu_peer(&image(), timing);
            peer.write_all(&input).await.unwrap();
            assert_eq!(replies(&mut peer).await, reply, "{input:02X?} {timing:?}");
            peer.write_all(&good).await.unwrap();
            assert_eq!(replies(&mut peer).await, answer, "after {input:02X?}");
        }
    }
}

#[tokio::test]
async fn rtu_serves_diagnostics_and_file_records() {
    let mut peer = serial_peer(&image());
    for (request, reply) in [
        ("01 08 0000 a537", "01 08 0000 a537"),
        ("01 08 0000 a537 1122 3344", "01 08 0000 a537 1122 3344"),
        (
            "01 15 09 06 0004 0007 0001 06af",
            "01 15 09 06 0004 0007 0001 06af",
        ),
        ("01 14 07 06 0004 0007 0001", "01 14 04 03 06 06af"),
    ] {
        peer.write_all(&rtu(request)).await.unwrap();
        assert_eq!(replies(&mut peer).await, rtu(reply), "{request}");
    }
}

#[tokio::test]
async fn an_rtu_frame_delivered_in_pieces_is_answered_once() {
    let mut peer = serial_peer(&image());
    let request = rtu("01 03 0000 0001");
    for piece in request.chunks(3) {
        peer.write_all(piece).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(replies(&mut peer).await, rtu("01 03 02 04d2"));
}

#[tokio::test(start_paused = true)]
async fn the_frame_gap_sets_when_a_frame_ends() {
    let data = image();
    // The length of a six-byte echo is not implied, so only the silence ends the frame.
    let echo = rtu("01 08 0000 1111 2222 3333");
    let read = rtu("01 03 0000 0001");
    let ms = Duration::from_millis;
    for (gap, pause, answered) in [(4, 30, true), (4, 150, false), (100, 150, true)] {
        let mut peer = rtu_peer(&data, RtuTiming::serial(ms(gap)));
        let started = tokio::time::Instant::now();
        peer.write_all(&echo).await.unwrap();
        let mut reply = vec![0u8; echo.len()];
        peer.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply, echo);
        let elapsed = started.elapsed();
        assert!(elapsed >= ms(gap) && elapsed <= ms(gap + 2), "{elapsed:?}");

        peer.write_all(&read[..5]).await.unwrap();
        tokio::time::sleep(ms(pause)).await;
        peer.write_all(&read[5..]).await.unwrap();
        let expected = if answered {
            rtu("01 03 02 04d2")
        } else {
            vec![]
        };
        assert_eq!(
            replies(&mut peer).await,
            expected,
            "gap {gap}, pause {pause}"
        );
    }
}

#[tokio::test]
async fn an_rtu_broadcast_write_is_stored_and_counted_without_a_reply() {
    let data = image();
    let mut peer = serial_peer(&data);
    peer.write_all(&rtu("00 06 0003 0009")).await.unwrap();
    assert!(replies(&mut peer).await.is_empty());
    let data = data.read().await;
    assert_eq!(data.holding_registers[3], 9);
    assert_eq!(data.diagnostics.no_response_count, 1);
}

#[tokio::test]
async fn bus_counters_include_other_stations_and_crc_errors() {
    let data = image();
    let mut peer = serial_peer(&data);
    peer.write_all(&rtu("09 03 0000 0001")).await.unwrap();
    replies(&mut peer).await;
    peer.write_all(&hex("01 03 0000 0001 ffff")).await.unwrap();
    replies(&mut peer).await;
    let diagnostics = data.read().await.diagnostics.clone();
    assert_eq!(diagnostics.message_count, 1);
    assert_eq!(diagnostics.server_message_count, 0);
    assert_eq!(diagnostics.comm_error_count, 1);
    assert_eq!(diagnostics.events, [0x82]);
}

#[tokio::test]
async fn diagnostics_data_fields_are_checked() {
    let service = service(&image());
    for (request, reply) in [
        ("08 000b 0001", "88 03"),
        ("08 0001 1234", "88 03"),
        ("08 0003 0a01", "88 03"),
        ("08 0003 0a00", "08 0003 0a00"),
        ("08 0000", "88 03"),
        ("08 0005 0000", "88 01"),
        ("08 0014 0000", "08 0014 0000"),
    ] {
        assert_eq!(respond(&service, 1, request).await, Some(hex(reply)));
    }
}

#[tokio::test]
async fn restart_clears_counters_and_keeps_the_log_unless_asked() {
    let data = image();
    let service = service(&data);
    respond(&service, 1, "03 ffff 0001").await;
    assert_eq!(data.read().await.diagnostics.exception_count, 1);

    let restart = respond(&service, 1, "08 0001 0000").await;
    assert_eq!(restart, Some(hex("08 0001 0000")));
    let after = data.read().await.diagnostics.clone();
    assert_eq!((after.exception_count, after.message_count), (0, 0));
    // Newest first: restart, response and request of the restart, then the exception.
    assert_eq!(after.events, [0x00, 0x40, 0x80, 0x41, 0x80]);

    respond(&service, 1, "08 000a 0000").await;
    assert_eq!(data.read().await.diagnostics.events.len(), 7);

    respond(&service, 1, "08 0001 ff00").await;
    assert_eq!(data.read().await.diagnostics.events, [0x00]);
}

#[tokio::test]
async fn listen_only_mode_ends_with_a_silent_restart() {
    let data = image();
    let service = service(&data);
    assert_eq!(respond(&service, 1, "08 0004 0000").await, None);
    assert_eq!(respond(&service, 1, "06 0003 0009").await, None);
    assert_eq!(respond(&service, 1, "05 0000 1234").await, None);
    let listening = data.read().await.diagnostics.clone();
    assert_eq!(listening.events, [0x60, 0xA0, 0x60, 0xA0, 0x60, 0x04, 0x80]);
    assert_eq!(listening.no_response_count, 3);
    assert_eq!(respond(&service, 1, "08 0001 0000").await, None);
    assert_eq!(
        respond(&service, 1, "03 0003 0001").await,
        Some(hex("03 02 0000"))
    );
}

#[tokio::test]
async fn broadcast_events_carry_the_broadcast_bit() {
    let data = image();
    let service = service(&data);
    respond(&service, 0, "06 0003 0009").await;
    respond(&service, 0, "06 ffff 0009").await;
    let diagnostics = data.read().await.diagnostics.clone();
    assert_eq!(diagnostics.events, [0x40, 0xC0, 0x40, 0xC0]);
    assert_eq!(diagnostics.exception_count, 1);
    assert_eq!(diagnostics.no_response_count, 2);
}

#[tokio::test]
async fn a_file_write_with_one_bad_group_stores_nothing() {
    let data = image();
    let service = service(&data);
    let request = "15 12 06 0001 0000 0001 beef 06 0001 2710 0001 1111";
    assert_eq!(respond(&service, 1, request).await, Some(hex("95 02")));
    assert!(data.read().await.files.is_empty());
}

#[test]
fn both_commands_use_the_same_rtu_and_serial_code() {
    assert_eq!(include_str!("rtu.rs"), include_str!("../mb_client/rtu.rs"));
    assert_eq!(
        include_str!("ascii.rs"),
        include_str!("../mb_client/ascii.rs")
    );
    assert_eq!(
        include_str!("serial.rs"),
        include_str!("../mb_client/serial.rs")
    );
}

fn ascii_peer(data: &Shared) -> DuplexStream {
    let (peer, mut stream) = tokio::io::duplex(4096);
    let service = service(data);
    tokio::spawn(async move { serve_ascii(&mut stream, &service).await });
    peer
}

async fn ascii_reply(peer: &mut DuplexStream, request: &str) -> String {
    peer.write_all(request.as_bytes()).await.unwrap();
    String::from_utf8(replies(peer).await).unwrap()
}

const READ_ASCII: &str = ":010300000001FB\r\n";
const REPLY_ASCII: &str = ":01030204D224\r\n";

#[test]
fn ascii_frames_match_the_manual() {
    assert_eq!(lrc(&hex("02 01 00 00 00 08")), 0xF5);
    let frame = encode(1, &hex("03 0000 0001"), LINE_FEED);
    assert_eq!(frame, READ_ASCII.as_bytes());
    assert_eq!(encode(1, &[0x41; 253], LINE_FEED).len(), MAX_CHARACTERS);
}

#[tokio::test]
async fn ascii_answers_after_every_kind_of_damage() {
    let data = image();
    let mut peer = ascii_peer(&data);
    for (damage, name) in [
        (":010300000001FA\r\n", "wrong LRC"),
        (":0103000G0001FB\r\n", "not hexadecimal"),
        (":01030000", "cut short by the next frame"),
        (":01030000000FB\r\n", "odd number of digits"),
        (":010300000001FB\rX", "no delimiter"),
        (":\r\n", "empty"),
        (&format!(":{}\r\n", "00".repeat(256)), "too long"),
    ] {
        let errors = data.read().await.diagnostics.comm_error_count;
        let reply = ascii_reply(&mut peer, &format!("{damage}{READ_ASCII}")).await;
        assert_eq!(reply, REPLY_ASCII, "{name}");
        let counted = data.read().await.diagnostics.comm_error_count - errors;
        assert_eq!(counted, 1, "{name}");
    }
    let noise = ascii_reply(&mut peer, &format!("noise 01\r\n{READ_ASCII}")).await;
    assert_eq!(noise, REPLY_ASCII);
    let lower = ascii_reply(&mut peer, &READ_ASCII.to_lowercase()).await;
    assert_eq!(lower, REPLY_ASCII);
    let two = ascii_reply(&mut peer, &READ_ASCII.repeat(2)).await;
    assert_eq!(two, REPLY_ASCII.repeat(2));
    // Station 9 is not served.
    assert_eq!(ascii_reply(&mut peer, ":090300000001F3\r\n").await, "");
}

#[tokio::test(start_paused = true)]
async fn an_ascii_frame_may_pause_for_one_second() {
    let data = image();
    for (pause, answered) in [(990, true), (1010, false)] {
        let mut peer = ascii_peer(&data);
        peer.write_all(&READ_ASCII.as_bytes()[..9]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(pause)).await;
        let reply = ascii_reply(&mut peer, &READ_ASCII[9..]).await;
        assert_eq!(reply == REPLY_ASCII, answered, "{pause} ms: {reply}");
    }
}

#[tokio::test]
async fn the_ascii_delimiter_changes_after_the_reply() {
    let mut peer = ascii_peer(&image());
    let change = String::from_utf8(encode(1, &hex("08 0003 2100"), LINE_FEED)).unwrap();
    assert_eq!(ascii_reply(&mut peer, &change).await, change);
    assert_eq!(ascii_reply(&mut peer, READ_ASCII).await, "");
    let bang = |text: &str| text.replace('\n', "!");
    let reply = ascii_reply(&mut peer, &bang(READ_ASCII)).await;
    assert_eq!(reply, bang(REPLY_ASCII));
}
