use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio_modbus::prelude::*;

/// Runtime options shared by the TCP and RTU servers.
#[derive(Clone)]
pub struct ServerRuntime {
    pub units: Vec<u8>,
    pub verbose: bool,
    /// Close a TCP connection after this much silence. `None` keeps it open.
    pub idle: Option<Duration>,
    pub delay: Duration,
    /// Function code that returns `exception` and does not change memory.
    pub forced: Option<(u8, ExceptionCode)>,
    pub silence_writes: bool,
}

/// TCP, UDP, RTU-over-TCP, or serial RTU listener.
#[derive(Debug, PartialEq, Eq)]
pub enum ServerListen {
    Tcp(IpAddr),
    Udp(IpAddr),
    RtuOverTcp(IpAddr),
    Rtu(PathBuf),
}

/// Select the listener. No `--device` means TCP, or UDP or RTU over TCP when asked.
/// The default address is `0.0.0.0`.
pub fn server_listen(
    ip: Option<IpAddr>,
    device: Option<PathBuf>,
    rtu_over_tcp: bool,
    udp: bool,
) -> anyhow::Result<ServerListen> {
    if udp && (device.is_some() || rtu_over_tcp) {
        return Err(anyhow::anyhow!(
            "Cannot combine --udp with --device or --rtu-over-tcp"
        ));
    }
    if device.is_some() && (ip.is_some() || rtu_over_tcp) {
        return Err(anyhow::anyhow!(
            "Cannot combine --device with --ip or --rtu-over-tcp"
        ));
    }
    if let Some(device) = device {
        return Ok(ServerListen::Rtu(device));
    }
    let ip = ip.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    if udp {
        Ok(ServerListen::Udp(ip))
    } else if rtu_over_tcp {
        Ok(ServerListen::RtuOverTcp(ip))
    } else {
        Ok(ServerListen::Tcp(ip))
    }
}

pub(crate) fn log_line(verbose: bool, peer: Option<&str>, message: &str) {
    if !verbose {
        return;
    }
    match peer {
        Some(peer) => println!("{message} from {peer}"),
        None => println!("{message}"),
    }
}

/// Counters and flags for function 08/11/12.
#[derive(Debug, Clone)]
pub struct Diagnostics {
    pub register: u16,
    pub delimiter: u8,
    pub listen_only: bool,
    pub event_count: u16,
    pub message_count: u16,
    pub comm_error_count: u16,
    pub exception_count: u16,
    pub server_message_count: u16,
    pub no_response_count: u16,
    pub nak_count: u16,
    pub busy_count: u16,
    pub overrun_count: u16,
    pub events: VecDeque<u8>,
}

impl Default for Diagnostics {
    fn default() -> Self {
        Self {
            register: 0,
            delimiter: crate::ascii::LINE_FEED,
            listen_only: false,
            event_count: 0,
            message_count: 0,
            comm_error_count: 0,
            exception_count: 0,
            server_message_count: 0,
            no_response_count: 0,
            nak_count: 0,
            busy_count: 0,
            overrun_count: 0,
            events: VecDeque::new(),
        }
    }
}

#[derive(Debug)]
pub struct ModbusData {
    pub coils: Vec<bool>,
    pub discrete_inputs: Vec<bool>,
    pub holding_registers: Vec<u16>,
    pub input_registers: Vec<u16>,
    /// File records addressed by `(file number, record number)`.
    pub files: HashMap<(u16, u16), u16>,
    pub diagnostics: Diagnostics,
}

impl ModbusData {
    /// Draw a new value for every coil, holding register, and input register.
    /// Discrete inputs stay OFF. The draw changes on each call.
    pub fn new(num_coils: u16, num_discrete: u16, num_holding: u16, num_input: u16) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos() as u64)
            .unwrap_or(1);
        let seed = nanos ^ (u64::from(std::process::id()) << 32);
        Self::from_seed(num_coils, num_discrete, num_holding, num_input, seed)
    }

    /// Same layout as [`Self::new`], from a fixed seed. Used by tests and startup.
    pub fn from_seed(
        num_coils: u16,
        num_discrete: u16,
        num_holding: u16,
        num_input: u16,
        seed: u64,
    ) -> Self {
        let mut rng = SplitMix::new(seed);
        Self {
            coils: (0..num_coils).map(|_| rng.next_u64() & 1 == 1).collect(),
            discrete_inputs: vec![false; usize::from(num_discrete)],
            holding_registers: (0..num_holding).map(|_| rng.next_u64() as u16).collect(),
            input_registers: (0..num_input).map(|_| rng.next_u64() as u16).collect(),
            files: HashMap::new(),
            diagnostics: Diagnostics::default(),
        }
    }
}

/// SplitMix64. Every `u16` it produces is an integer, which is a rational number.
struct SplitMix {
    state: u64,
}

impl SplitMix {
    fn new(seed: u64) -> Self {
        Self {
            state: seed ^ 0x9E37_79B9_7F4A_7C15,
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.state;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }
}

/// Applies requests to the shared image and decides which of them are answered.
#[derive(Clone)]
pub struct ModbusService {
    data: Arc<tokio::sync::RwLock<ModbusData>>,
    units: Vec<u8>,
    verbose: bool,
    delay: Duration,
    forced: Option<(u8, ExceptionCode)>,
    silence_writes: bool,
    peer: Option<String>,
    direct: bool,
}

impl ModbusService {
    pub fn new(data: Arc<tokio::sync::RwLock<ModbusData>>, runtime: &ServerRuntime) -> Self {
        Self {
            data,
            units: runtime.units.clone(),
            verbose: runtime.verbose,
            delay: runtime.delay,
            forced: runtime.forced,
            silence_writes: runtime.silence_writes,
            peer: None,
            direct: false,
        }
    }

    pub fn with_peer(mut self, peer: String) -> Self {
        self.peer = Some(peer);
        self
    }

    /// Modbus TCP reaches this device by IP address. Unit 0 and 255 then mean the device
    /// itself, not a broadcast.
    pub fn direct(mut self) -> Self {
        self.direct = true;
        self
    }

    /// Answer one request PDU after the configured delay. `None` means nothing is sent.
    pub async fn respond(&self, station: u8, pdu: &[u8]) -> Option<Vec<u8>> {
        let reply = self.prepare(station, pdu).await?;
        self.wait_delay().await;
        Some(reply)
    }

    /// Second end character of an ASCII frame. FC 08 sub-function 03 changes it.
    pub async fn delimiter(&self) -> u8 {
        self.data.read().await.diagnostics.delimiter
    }

    /// The time between applying a request and sending its response.
    pub async fn wait_delay(&self) {
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
    }

    /// Apply one request PDU now. The caller sends the response after the delay.
    pub async fn prepare(&self, station: u8, pdu: &[u8]) -> Option<Vec<u8>> {
        let (&function, body) = pdu.split_first()?;
        let decoded = crate::pdu::decode_request(pdu);
        let logged = self.verbose.then(|| {
            decoded
                .clone()
                .unwrap_or_else(|_| Request::Custom(function, body.to_vec().into()))
        });
        let outcome = self.apply(station, function, decoded).await;
        if let Some(request) = logged {
            log_line(
                self.verbose,
                self.peer.as_deref(),
                &crate::handle::summarize(station, &request, &outcome),
            );
        }
        let outcome = outcome.transpose()?;
        Some(crate::pdu::encode_response(function, &outcome))
    }

    async fn apply(
        &self,
        station: u8,
        function: u8,
        decoded: Result<Request<'static>, ExceptionCode>,
    ) -> Result<Option<Response>, ExceptionCode> {
        let unit = if self.direct && matches!(station, 0 | 255) {
            self.units[0]
        } else {
            station
        };
        let broadcast = unit == 0;
        if !broadcast && !self.units.contains(&unit) {
            self.bus_message().await;
            return Ok(None);
        }
        let decoded = match self.forced {
            Some((code, exception)) if code == function => Err(exception),
            _ => decoded,
        };
        let outcome = crate::handle::process(
            &mut *self.data.write().await,
            decoded,
            unit,
            self.silence_writes,
        );
        if broadcast {
            return Ok(None);
        }
        outcome
    }

    /// A valid frame for another station. The bus message count includes it.
    pub async fn bus_message(&self) {
        let diagnostics = &mut self.data.write().await.diagnostics;
        diagnostics.message_count = diagnostics.message_count.saturating_add(1);
    }

    /// Bytes that are not a frame with a valid CRC.
    pub async fn communication_error(&self) {
        self.data.write().await.diagnostics.communication_error();
        log_line(self.verbose, self.peer.as_deref(), "communication error");
    }

    #[cfg(test)]
    pub async fn call(
        &self,
        station: u8,
        request: Request<'static>,
    ) -> Result<Option<Response>, ExceptionCode> {
        let function = request.function_code().value();
        self.apply(station, function, Ok(request)).await
    }
}
