use crate::serial::{DataBits, FlowControl, Parity, StopBits};
use clap::{Parser, Subcommand};
use std::{net::IpAddr, path::PathBuf};

/// Modbus TCP and RTU memory server.
#[derive(Parser, Debug)]
#[command(
    name = "mb_server",
    author,
    version,
    about = "Modbus TCP, UDP, RTU, and ASCII memory server",
    after_help = "EXAMPLES:\n    # Start TCP server on 0.0.0.0:502 serving unit 1\n    mb_server\n    # Serve units 1 and 2 on TCP port 5020\n    mb_server --port 5020 --unit 1 --unit 2\n    # Serve RTU frames over TCP port 5020\n    mb_server --rtu-over-tcp --port 5020\n    # Serve serial RTU on /dev/ttyUSB0 for unit 1\n    mb_server --device /dev/ttyUSB0 --unit 1"
)]
pub struct Cli {
    /// IP address to bind to (TCP and UDP)
    #[arg(long, value_parser = clap::value_parser!(IpAddr), conflicts_with = "device", display_order = 1)]
    pub ip: Option<IpAddr>,

    /// Port to listen on (TCP and UDP)
    #[arg(long, default_value_t = 502, display_order = 2)]
    pub port: u16,

    /// Serial device path
    #[arg(long, conflicts_with = "ip", display_order = 3)]
    pub device: Option<PathBuf>,

    /// Baud rate of the serial line
    #[arg(long, default_value_t = 19200, display_order = 4)]
    pub baud: u32,

    /// Parity of the serial line
    #[arg(long, value_enum, default_value = "even", display_order = 5)]
    pub parity: Parity,

    /// Stop bits of the serial line. The default is 1 with parity and 2 without
    #[arg(long, value_enum, display_order = 6)]
    pub stop_bits: Option<StopBits>,

    /// Data bits for a serial line. The default is 8 for RTU and 7 for ASCII
    #[arg(long, value_enum, display_order = 7)]
    pub data_bits: Option<DataBits>,

    /// Use Modbus ASCII instead of RTU on the serial line
    #[arg(
        long,
        requires = "device",
        conflicts_with = "frame_gap_us",
        display_order = 3
    )]
    pub ascii: bool,

    /// Handshake for the serial line. `software` can lose RTU bytes 0x11 and 0x13
    #[arg(
        long,
        value_enum,
        default_value = "none",
        value_name = "MODE",
        display_order = 7
    )]
    pub flow_control: FlowControl,

    /// Silence that ends an RTU frame, in microseconds, 100-1000000. The default is 3.5
    /// characters, or 1750 above 19200 baud
    #[arg(
        long = "frame-gap-us",
        value_name = "MICROSECONDS",
        requires = "device",
        value_parser = clap::value_parser!(u32).range(100..=1_000_000),
        display_order = 7
    )]
    pub frame_gap_us: Option<u32>,

    /// Modbus device address (station/unit ID). Repeat the flag for more than one station.
    /// Aliases: `--slave_id`, `--unit_id`, `--device_address`.
    /// Stations are 1-247. Omitting the flag serves station 1.
    #[arg(
        long = "unit",
        visible_alias = "slave_id",
        visible_alias = "unit_id",
        visible_alias = "device_address",
        value_name = "UNIT",
        action = clap::ArgAction::Append,
        display_order = 8
    )]
    pub units: Vec<u8>,

    /// Seconds to wait for the serial port to open
    #[arg(long, default_value_t = 5, display_order = 9)]
    pub timeout: u64,

    /// Close a TCP connection after this many seconds without a request. 0 keeps it open
    #[arg(
        long = "idle-timeout",
        default_value_t = 0,
        value_name = "SECONDS",
        conflicts_with = "device",
        display_order = 9
    )]
    pub idle_timeout: u64,

    /// Number of coils (0-65535)
    #[arg(long, default_value_t = 10000, display_order = 10)]
    pub num_coils: u16,

    /// Number of discrete inputs (0-65535)
    #[arg(long, default_value_t = 10000, display_order = 11)]
    pub num_discrete: u16,

    /// Number of holding registers (0-65535)
    #[arg(long, default_value_t = 10000, display_order = 12)]
    pub num_holding: u16,

    /// Number of input registers (0-65535)
    #[arg(long, default_value_t = 10000, display_order = 13)]
    pub num_input: u16,

    /// Verbose logging
    #[arg(long, short, display_order = 14)]
    pub verbose: bool,

    /// CSV file of `area,address,value` rows for coils, holding registers, and input registers
    #[arg(long, value_name = "FILE", display_order = 15)]
    pub csv: Option<PathBuf>,

    /// Wait this many milliseconds after a normal request is applied and before the response is sent
    #[arg(long = "delay-ms", value_name = "MILLISECONDS", display_order = 16)]
    pub delay_ms: Option<u64>,

    /// Function code that returns `--exception-code` and does not change memory
    #[arg(long = "exception-function", value_name = "CODE", display_order = 17)]
    pub exception_function: Option<u8>,

    /// Exception returned for `--exception-function`: 2, 3, or 4
    #[arg(long = "exception-code", value_name = "CODE", display_order = 18)]
    pub exception_code: Option<u8>,

    /// Accept write requests without storing them and without sending a response
    #[arg(long = "silence-writes", display_order = 19)]
    pub silence_writes: bool,

    /// Serve Modbus RTU frames on the TCP port instead of Modbus TCP
    #[arg(long = "rtu-over-tcp", conflicts_with = "device", display_order = 20)]
    pub rtu_over_tcp: bool,

    /// Serve Modbus UDP: one Modbus TCP frame in each datagram
    #[arg(
        long,
        conflicts_with_all = ["device", "rtu_over_tcp", "idle_timeout"],
        display_order = 20
    )]
    pub udp: bool,

    /// `mb_server completions <shell>` prints a completion script and exits.
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Commands that print and exit instead of serving.
#[derive(Subcommand, Debug)]
pub enum Command {
    /// Print a shell completion script to stdout.
    Completions {
        /// bash, elvish, fish, powershell, or zsh
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
}

/// Station ids fixed for this process. An empty list means station 1.
pub fn served_stations(units: &[u8]) -> anyhow::Result<Vec<u8>> {
    let stations = if units.is_empty() {
        vec![1]
    } else {
        units.to_vec()
    };
    if let Some(reserved) = stations.iter().find(|station| **station > 247) {
        return Err(anyhow::anyhow!(
            "station {reserved} is reserved; --unit accepts 1-247"
        ));
    }
    if stations.contains(&0) {
        return Err(anyhow::anyhow!(
            "station 0 is the broadcast address and cannot be selected with --unit"
        ));
    }
    Ok(stations)
}

/// Pair `--exception-function` with exception 2, 3, or 4.
pub fn forced_fault(
    function: Option<u8>,
    code: Option<u8>,
) -> anyhow::Result<Option<(u8, tokio_modbus::prelude::ExceptionCode)>> {
    use tokio_modbus::prelude::ExceptionCode;
    match (function, code) {
        (None, None) => Ok(None),
        (Some(function), Some(2)) => Ok(Some((function, ExceptionCode::IllegalDataAddress))),
        (Some(function), Some(3)) => Ok(Some((function, ExceptionCode::IllegalDataValue))),
        (Some(function), Some(4)) => Ok(Some((function, ExceptionCode::ServerDeviceFailure))),
        (Some(_), Some(other)) => Err(anyhow::anyhow!(
            "exception code must be 2, 3, or 4 (got {other})"
        )),
        (Some(_), None) => Err(anyhow::anyhow!(
            "--exception-function requires --exception-code"
        )),
        (None, Some(_)) => Err(anyhow::anyhow!(
            "--exception-code requires --exception-function"
        )),
    }
}
