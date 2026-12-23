//! Serial-line settings shared by the client and the server.

use clap::ValueEnum;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Parity {
    None,
    Even,
    Odd,
}

impl From<Parity> for tokio_serial::Parity {
    fn from(parity: Parity) -> Self {
        match parity {
            Parity::None => tokio_serial::Parity::None,
            Parity::Even => tokio_serial::Parity::Even,
            Parity::Odd => tokio_serial::Parity::Odd,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum StopBits {
    #[value(name = "1")]
    One,
    #[value(name = "2")]
    Two,
}

impl From<StopBits> for tokio_serial::StopBits {
    fn from(stop_bits: StopBits) -> Self {
        match stop_bits {
            StopBits::One => tokio_serial::StopBits::One,
            StopBits::Two => tokio_serial::StopBits::Two,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DataBits {
    #[value(name = "5")]
    Five,
    #[value(name = "6")]
    Six,
    #[value(name = "7")]
    Seven,
    #[value(name = "8")]
    Eight,
}

impl DataBits {
    /// RTU sends whole bytes. ASCII sends 7-bit characters.
    pub fn default_for(ascii: bool) -> Self {
        if ascii { Self::Seven } else { Self::Eight }
    }
}

impl From<DataBits> for tokio_serial::DataBits {
    fn from(data_bits: DataBits) -> Self {
        match data_bits {
            DataBits::Five => tokio_serial::DataBits::Five,
            DataBits::Six => tokio_serial::DataBits::Six,
            DataBits::Seven => tokio_serial::DataBits::Seven,
            DataBits::Eight => tokio_serial::DataBits::Eight,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum FlowControl {
    /// No handshake.
    None,
    /// RTS and CTS lines.
    Hardware,
    /// XON (0x11) and XOFF (0x13) bytes. Modbus RTU data can contain both.
    Software,
}

impl From<FlowControl> for tokio_serial::FlowControl {
    fn from(flow_control: FlowControl) -> Self {
        match flow_control {
            FlowControl::None => tokio_serial::FlowControl::None,
            FlowControl::Hardware => tokio_serial::FlowControl::Hardware,
            FlowControl::Software => tokio_serial::FlowControl::Software,
        }
    }
}

/// One serial line. The specification's default is 19200 baud with even parity.
#[derive(Debug, Clone, Copy)]
pub struct SerialSettings {
    pub baud: u32,
    pub parity: Parity,
    pub stop_bits: StopBits,
    pub data_bits: DataBits,
    pub flow_control: FlowControl,
}

impl SerialSettings {
    /// `stop_bits` defaults to one with parity and two without, so a character stays 11 bits.
    pub fn new(
        baud: u32,
        parity: Parity,
        stop_bits: Option<StopBits>,
        data_bits: DataBits,
        flow_control: FlowControl,
    ) -> Self {
        let stop_bits = stop_bits.unwrap_or(match parity {
            Parity::None => StopBits::Two,
            Parity::Even | Parity::Odd => StopBits::One,
        });
        Self {
            baud,
            parity,
            stop_bits,
            data_bits,
            flow_control,
        }
    }

    pub fn builder(&self, device: &Path) -> tokio_serial::SerialPortBuilder {
        tokio_serial::new(device.to_string_lossy(), self.baud)
            .parity(self.parity.into())
            .stop_bits(self.stop_bits.into())
            .data_bits(self.data_bits.into())
            .flow_control(self.flow_control.into())
    }

    /// Start bit, data bits, parity bit, and stop bits.
    pub fn bits_per_character(&self) -> u32 {
        let data = match self.data_bits {
            DataBits::Five => 5,
            DataBits::Six => 6,
            DataBits::Seven => 7,
            DataBits::Eight => 8,
        };
        let parity = u32::from(self.parity != Parity::None);
        let stop = match self.stop_bits {
            StopBits::One => 1,
            StopBits::Two => 2,
        };
        1 + data + parity + stop
    }
}
