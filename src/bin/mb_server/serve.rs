//! Listeners and receive loops for Modbus TCP, UDP, RTU over TCP, serial RTU, and serial ASCII.

use crate::ascii::{AsciiFramer, Event, encode};
use crate::rtu::{Expect, Found, Framer, crc16};
use crate::runtime::{ModbusData, ModbusService, ServerRuntime, log_line};
use crate::serial::SerialSettings;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream, UdpSocket};
use tokio::sync::RwLock;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout};
use tokio_serial::SerialStream;

/// Transaction id, protocol id, and length.
const MBAP_PREFIX: usize = 6;

/// When received bytes are treated as a complete or a broken RTU frame.
#[derive(Debug, Clone, Copy)]
pub struct RtuTiming {
    /// Silence that ends a frame.
    gap: Duration,
    /// Further silence before bytes that are not a frame are dropped. Serial adapters and the
    /// operating system deliver one frame in pieces, so the gap alone cannot condemn it.
    discard: Duration,
    /// Answer as soon as the function code implies a complete frame. Silence has no meaning on TCP.
    eager: bool,
}

impl RtuTiming {
    pub fn serial(gap: Duration) -> Self {
        Self {
            gap,
            discard: Duration::from_millis(50).max(2 * gap),
            eager: false,
        }
    }

    pub fn over_tcp() -> Self {
        Self {
            gap: Duration::from_millis(20),
            discard: Duration::from_millis(500),
            eager: true,
        }
    }
}

/// Read once. `Ok(None)` means nothing arrived within `limit`.
async fn read_within<S: AsyncRead + Unpin>(
    stream: &mut S,
    chunk: &mut [u8],
    limit: Option<Duration>,
) -> io::Result<Option<usize>> {
    match limit {
        None => stream.read(chunk).await.map(Some),
        Some(limit) => match timeout(limit, stream.read(chunk)).await {
            Ok(read) => read.map(Some),
            Err(_) => Ok(None),
        },
    }
}

/// One Modbus TCP frame.
#[derive(Debug, PartialEq, Eq)]
pub struct MbapFrame {
    pub transaction: [u8; 2],
    pub protocol: u16,
    pub unit: u8,
    pub pdu: Vec<u8>,
}

/// Remove one frame. `Ok(None)` means more bytes are needed.
///
/// A length outside 2-254 hides where the next frame starts, so it is an error.
pub fn pop_mbap_frame(buffer: &mut Vec<u8>) -> io::Result<Option<MbapFrame>> {
    let Some(prefix) = buffer.get(..MBAP_PREFIX) else {
        return Ok(None);
    };
    let transaction = [prefix[0], prefix[1]];
    let protocol = u16::from_be_bytes([prefix[2], prefix[3]]);
    let length = usize::from(u16::from_be_bytes([prefix[4], prefix[5]]));
    if !(2..=1 + crate::pdu::MAX_PDU).contains(&length) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("MBAP length {length} is outside 2-254"),
        ));
    }
    if buffer.len() < MBAP_PREFIX + length {
        return Ok(None);
    }
    let frame: Vec<u8> = buffer.drain(..MBAP_PREFIX + length).collect();
    Ok(Some(MbapFrame {
        transaction,
        protocol,
        unit: frame[MBAP_PREFIX],
        pdu: frame[MBAP_PREFIX + 1..].to_vec(),
    }))
}

/// Frame a reply PDU with the transaction and unit of its request.
fn mbap_reply(request: &MbapFrame, reply: &[u8]) -> Vec<u8> {
    let length = u16::try_from(1 + reply.len()).unwrap_or(u16::MAX);
    let mut adu = Vec::with_capacity(MBAP_PREFIX + 1 + reply.len());
    adu.extend(request.transaction);
    adu.extend([0, 0]);
    adu.extend(length.to_be_bytes());
    adu.push(request.unit);
    adu.extend(reply);
    adu
}

/// Answer Modbus TCP requests in the order they arrive, until the peer closes or stays idle.
pub async fn serve_mbap<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    service: &ModbusService,
    idle: Option<Duration>,
) -> io::Result<()> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        while let Some(frame) = pop_mbap_frame(&mut buffer)? {
            if frame.protocol != 0 {
                continue;
            }
            let Some(reply) = service.respond(frame.unit, &frame.pdu).await else {
                continue;
            };
            stream.write_all(&mbap_reply(&frame, &reply)).await?;
            stream.flush().await?;
        }
        match read_within(stream, &mut chunk, idle).await? {
            None | Some(0) => return Ok(()),
            Some(read) => buffer.extend_from_slice(&chunk[..read]),
        }
    }
}

/// Answer RTU requests until the stream ends or stays idle. A bad frame is counted and dropped.
pub async fn serve_rtu<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    service: &ModbusService,
    timing: RtuTiming,
    idle: Option<Duration>,
) -> io::Result<()> {
    let mut framer = Framer::new(Expect::RequestsAndReplies);
    let mut chunk = [0u8; 512];
    let mut quiet = true;
    loop {
        let limit = match (framer.is_empty(), quiet) {
            (true, _) => idle,
            (false, false) => Some(timing.gap),
            (false, true) => Some(timing.discard),
        };
        match read_within(stream, &mut chunk, limit).await? {
            Some(0) => return Ok(()),
            Some(read) => {
                framer.push(&chunk[..read], quiet);
                quiet = false;
                if timing.eager {
                    answer_frames(stream, service, &mut framer, false).await?;
                }
                if framer.is_overfull() {
                    framer.clear();
                    service.communication_error().await;
                }
            }
            None if framer.is_empty() => return Ok(()),
            None if quiet => {
                framer.clear();
                service.communication_error().await;
            }
            None => {
                quiet = true;
                answer_frames(stream, service, &mut framer, true).await?;
            }
        }
    }
}

async fn answer_frames<S: AsyncWrite + Unpin>(
    stream: &mut S,
    service: &ModbusService,
    framer: &mut Framer,
    quiet: bool,
) -> io::Result<()> {
    while let Some(Found {
        station,
        pdu,
        skipped,
    }) = framer.take(quiet)
    {
        if skipped > 0 {
            service.communication_error().await;
        }
        // Codes 128-255 are exception replies. Answering one from another device, or an echo
        // of our own, would start an endless exchange.
        if pdu[0] >= 0x80 {
            service.bus_message().await;
            continue;
        }
        if let Some(reply) = service.respond(station, &pdu).await {
            let mut frame = Vec::with_capacity(reply.len() + 3);
            frame.push(station);
            frame.extend(reply);
            frame.extend(crc16(&frame).to_le_bytes());
            stream.write_all(&frame).await?;
            stream.flush().await?;
        }
    }
    Ok(())
}

/// Transmission mode of a serial line.
#[derive(Debug, Clone, Copy)]
pub enum SerialMode {
    /// The silence that ends a frame.
    Rtu(Duration),
    Ascii,
}

async fn serve_line<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    service: &ModbusService,
    mode: SerialMode,
) -> io::Result<()> {
    match mode {
        SerialMode::Rtu(gap) => serve_rtu(stream, service, RtuTiming::serial(gap), None).await,
        SerialMode::Ascii => serve_ascii(stream, service).await,
    }
}

/// Answer ASCII requests until the stream ends. A damaged frame is counted and dropped.
pub async fn serve_ascii<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    service: &ModbusService,
) -> io::Result<()> {
    let mut framer = AsciiFramer::new();
    let mut delimiter = service.delimiter().await;
    let mut chunk = [0u8; 512];
    loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        let now = Instant::now();
        for character in &chunk[..read] {
            let (station, pdu) = match framer.push(*character, delimiter, now) {
                None => continue,
                Some(Event::Damaged) => {
                    service.communication_error().await;
                    continue;
                }
                Some(Event::Frame { station, pdu }) => (station, pdu),
            };
            // An exception reply from another device. See `answer_frames`.
            if pdu[0] >= 0x80 {
                service.bus_message().await;
                continue;
            }
            if let Some(reply) = service.respond(station, &pdu).await {
                stream
                    .write_all(&encode(station, &reply, delimiter))
                    .await?;
                stream.flush().await?;
            }
            // A new delimiter applies to the messages after this reply.
            delimiter = service.delimiter().await;
        }
    }
}

/// Keepalive is set on the listener, and each accepted connection inherits it.
fn listen(address: SocketAddr) -> io::Result<TcpListener> {
    let socket = if address.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    #[cfg(not(windows))]
    socket.set_reuseaddr(true)?;
    socket.set_keepalive(true)?;
    socket.bind(address)?;
    socket.listen(1024)
}

pub async fn run_tcp_server(
    ip_addr: IpAddr,
    port: u16,
    runtime: ServerRuntime,
    data: Arc<RwLock<ModbusData>>,
) -> anyhow::Result<()> {
    let idle = runtime.idle;
    run_listener(
        "TCP",
        SocketAddr::new(ip_addr, port),
        runtime,
        data,
        move |mut stream: TcpStream, service: ModbusService| async move {
            serve_mbap(&mut stream, &service.direct(), idle).await
        },
    )
    .await
}

/// Answer one datagram after another until Ctrl+C. Requests are applied in the order they
/// arrive, and the response delay of one client does not hold up the others.
pub async fn run_udp_server(
    ip_addr: IpAddr,
    port: u16,
    runtime: ServerRuntime,
    data: Arc<RwLock<ModbusData>>,
) -> anyhow::Result<()> {
    let socket = Arc::new(UdpSocket::bind((ip_addr, port)).await?);
    let service = ModbusService::new(data, &runtime).direct();
    println!("Modbus UDP server listening on {}", socket.local_addr()?);
    println!("Press Ctrl+C to stop the server");
    let mut delayed = JoinSet::new();
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);
    // One byte more than the largest frame, so a longer datagram does not look complete.
    let mut buffer = [0u8; MBAP_PREFIX + 1 + crate::pdu::MAX_PDU + 1];
    loop {
        let received = tokio::select! {
            signal = &mut ctrl_c => {
                signal?;
                break;
            }
            Some(_) = delayed.join_next() => continue,
            received = socket.recv_from(&mut buffer) => received,
        };
        let (size, peer) = match received {
            Ok(received) => received,
            Err(err) => {
                eprintln!("Server error: {err}");
                sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let mut datagram = buffer[..size].to_vec();
        let frame = match pop_mbap_frame(&mut datagram) {
            Ok(Some(frame)) if datagram.is_empty() && frame.protocol == 0 => frame,
            _ => {
                log_line(
                    runtime.verbose,
                    Some(&peer.to_string()),
                    "dropped a malformed datagram",
                );
                continue;
            }
        };
        let service = service.clone().with_peer(peer.to_string());
        let Some(reply) = service.prepare(frame.unit, &frame.pdu).await else {
            continue;
        };
        let adu = mbap_reply(&frame, &reply);
        let socket = socket.clone();
        let send = async move {
            service.wait_delay().await;
            if let Err(err) = socket.send_to(&adu, peer).await {
                eprintln!("Could not answer {peer}: {err}");
            }
        };
        if runtime.delay.is_zero() {
            send.await;
        } else {
            delayed.spawn(send);
        }
    }
    println!("\nUDP server stopped");
    Ok(())
}

pub async fn run_rtu_over_tcp_server(
    ip_addr: IpAddr,
    port: u16,
    runtime: ServerRuntime,
    data: Arc<RwLock<ModbusData>>,
) -> anyhow::Result<()> {
    let idle = runtime.idle;
    run_listener(
        "RTU over TCP",
        SocketAddr::new(ip_addr, port),
        runtime,
        data,
        move |mut stream: TcpStream, service: ModbusService| async move {
            serve_rtu(&mut stream, &service, RtuTiming::over_tcp(), idle).await
        },
    )
    .await
}

/// Accept connections until Ctrl+C. One failed connection does not stop the others.
async fn run_listener<F>(
    label: &str,
    address: SocketAddr,
    runtime: ServerRuntime,
    data: Arc<RwLock<ModbusData>>,
    serve: impl Fn(TcpStream, ModbusService) -> F,
) -> anyhow::Result<()>
where
    F: Future<Output = io::Result<()>> + Send + 'static,
{
    let listener = listen(address)?;
    println!("Modbus {label} server listening on {address}");
    println!("Press Ctrl+C to stop the server");
    let verbose = runtime.verbose;
    let mut connections = JoinSet::new();
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);
    loop {
        let accepted = tokio::select! {
            signal = &mut ctrl_c => {
                signal?;
                break;
            }
            Some(_) = connections.join_next() => continue,
            accepted = listener.accept() => accepted,
        };
        let (stream, peer) = match accepted {
            Ok(accepted) => accepted,
            Err(err) => {
                eprintln!("Server error: {err}");
                // Running out of file descriptors fails again at once.
                sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        if verbose {
            println!("Client connected: {peer}");
        }
        if let Err(err) = stream.set_nodelay(true) {
            eprintln!("Could not set TCP_NODELAY for {peer}: {err}");
        }
        let service = ModbusService::new(data.clone(), &runtime).with_peer(peer.to_string());
        let connection = serve(stream, service);
        connections.spawn(async move {
            if let Err(err) = connection.await {
                eprintln!("Connection {peer} closed: {err}");
            }
        });
    }
    println!("\n{label} server stopped");
    Ok(())
}

pub async fn open_serial(
    device_path: &Path,
    settings: SerialSettings,
    timeout_secs: u64,
) -> anyhow::Result<SerialStream> {
    println!("Serial Configuration:");
    println!("  Baud Rate: {}", settings.baud);
    println!("  Parity: {:?}", settings.parity);
    println!("  Stop Bits: {:?}", settings.stop_bits);
    println!("  Data Bits: {:?}", settings.data_bits);
    println!("  Flow Control: {:?}", settings.flow_control);

    let opened = timeout(Duration::from_secs(timeout_secs), async {
        SerialStream::open(&settings.builder(device_path))
    })
    .await;
    let mut serial = match opened {
        Ok(Ok(serial)) => serial,
        Ok(Err(err)) => {
            eprintln!(
                "Failed to open serial device {}: {err}",
                device_path.display()
            );
            return Err(err.into());
        }
        Err(_) => {
            eprintln!(
                "Opening {} timed out after {} seconds",
                device_path.display(),
                timeout_secs
            );
            return Err(anyhow::anyhow!("Connection timeout"));
        }
    };
    // Disable exclusive access for virtual ports
    #[cfg(unix)]
    if let Err(err) = serial.set_exclusive(false) {
        println!("Warning: Could not disable exclusive access: {err}");
    }
    Ok(serial)
}

/// Answer requests on an open serial port until Ctrl+C, or until the port fails.
pub async fn run_serial_server(
    mut serial: SerialStream,
    device_path: &Path,
    mode: SerialMode,
    runtime: ServerRuntime,
    data: Arc<RwLock<ModbusData>>,
) -> anyhow::Result<()> {
    let service = ModbusService::new(data, &runtime);
    let label = match mode {
        SerialMode::Rtu(_) => "RTU",
        SerialMode::Ascii => "ASCII",
    };
    println!(
        "Modbus {label} server listening on {}",
        device_path.display()
    );
    println!("Press Ctrl+C to stop the server");
    tokio::select! {
        signal = tokio::signal::ctrl_c() => {
            signal?;
            println!("\n{label} server stopped");
            Ok(())
        }
        served = serve_line(&mut serial, &service, mode) => {
            let reason = served.err().map_or_else(|| "end of stream".to_string(), |err| err.to_string());
            Err(anyhow::anyhow!("serial device {} failed: {reason}", device_path.display()))
        }
    }
}
