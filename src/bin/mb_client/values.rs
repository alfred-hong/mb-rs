//! Values for write commands: text to registers, and value files.

use crate::address::parse_word;
use crate::cli::{EncodeFormat, RegisterOrder, ValueSource};
use anyhow::Context;
use std::fmt::{Display, Write as _};
use std::num::ParseIntError;
use std::path::Path;

/// How a written value becomes registers. `None` takes 16-bit words as they are.
#[derive(Debug, Clone, Copy)]
pub struct Encoding {
    pub format: Option<EncodeFormat>,
    pub order: RegisterOrder,
    pub swap_bytes: bool,
}

/// Words without any conversion, which is also how coil values are written.
pub const PLAIN_WORDS: Encoding = Encoding {
    format: None,
    order: RegisterOrder::Msrf,
    swap_bytes: false,
};

impl Encoding {
    /// `--order` and `--swap-bytes` describe an encoded value, so they need `--encode`.
    pub fn ensure_flags(&self) -> anyhow::Result<()> {
        if self.format.is_none() && (self.swap_bytes || self.order == RegisterOrder::Lsrf) {
            anyhow::bail!("--swap-bytes and --order lsrf require --encode");
        }
        Ok(())
    }

    /// Registers for one value, in the order `--decode` with the same flags reads them.
    pub fn registers(&self, text: &str) -> Result<Vec<u16>, String> {
        let text = text.trim();
        let Some(format) = self.format else {
            return parse_word(text).map(|word| vec![word]);
        };
        let bytes = value_bytes(text, format)?;
        let (pairs, _) = bytes.as_chunks::<2>();
        let mut words: Vec<u16> = pairs.iter().map(|pair| u16::from_be_bytes(*pair)).collect();
        if self.order == RegisterOrder::Lsrf {
            words.reverse();
        }
        if self.swap_bytes {
            words.iter_mut().for_each(|word| *word = word.swap_bytes());
        }
        Ok(words)
    }

    /// Registers for the values of `--value`.
    pub fn all(&self, values: &[String]) -> anyhow::Result<Vec<u16>> {
        let mut words = Vec::new();
        for text in values {
            let registers = self
                .registers(text)
                .map_err(|reason| anyhow::anyhow!("--value: {reason}"))?;
            words.extend(registers);
        }
        Ok(words)
    }

    /// Registers for the values of `--value` or `--value-file`.
    pub fn source_registers(&self, source: &ValueSource) -> anyhow::Result<Vec<u16>> {
        match &source.file {
            None => self.all(&source.values),
            Some(path) => {
                let text = std::fs::read_to_string(path)
                    .with_context(|| format!("reading {}", path.display()))?;
                self.file_registers(&text, path)
            }
        }
    }

    /// Values separated by commas, spaces, or line breaks. `#` starts a comment.
    pub fn file_registers(&self, text: &str, path: &Path) -> anyhow::Result<Vec<u16>> {
        let mut words = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let values = line.split('#').next().unwrap_or_default();
            for value in values.split(|c: char| c == ',' || c.is_whitespace()) {
                if value.is_empty() {
                    continue;
                }
                let registers = self.registers(value).map_err(|reason| {
                    anyhow::anyhow!("{} line {}: {reason}", path.display(), index + 1)
                })?;
                words.extend(registers);
            }
        }
        if words.is_empty() {
            anyhow::bail!("{} has no values", path.display());
        }
        Ok(words)
    }
}

/// Replace `path` with one value per line, in the form `--value-file` reads.
pub fn save_values(
    path: &Path,
    heading: &str,
    values: impl Iterator<Item = u16>,
) -> anyhow::Result<()> {
    let mut text = format!("# {heading}\n");
    for value in values {
        let _ = writeln!(text, "{value}");
    }
    std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
}

/// Big-endian bytes of one value.
fn value_bytes(text: &str, format: EncodeFormat) -> Result<Vec<u8>, String> {
    macro_rules! unsigned {
        ($kind:ty) => {
            unsigned(
                text,
                <$kind>::from_str_radix,
                <$kind>::MAX,
                stringify!($kind),
            )?
            .to_be_bytes()
            .to_vec()
        };
    }
    macro_rules! signed {
        ($kind:ty) => {
            text.parse::<$kind>()
                .map_err(|_| {
                    let (name, min, max) = (stringify!($kind), <$kind>::MIN, <$kind>::MAX);
                    format!("'{text}' is not an {name} value: use a decimal number {min} to {max}")
                })?
                .to_be_bytes()
                .to_vec()
        };
    }
    macro_rules! float {
        ($kind:ty) => {{
            let name = stringify!($kind);
            let value = text
                .parse::<$kind>()
                .map_err(|_| format!("'{text}' is not an {name} number"))?;
            // Parsing turns a number that is too large into infinity.
            if value.is_infinite() && !text.to_ascii_lowercase().contains("inf") {
                return Err(format!("'{text}' is outside the {name} range"));
            }
            value.to_be_bytes().to_vec()
        }};
    }
    Ok(match format {
        EncodeFormat::Bin => {
            let digits = text.strip_prefix("0b").unwrap_or(text).replace('_', "");
            if !digits.bytes().all(|byte| matches!(byte, b'0' | b'1')) {
                return Err(format!("'{text}' is not a binary number"));
            }
            u16::from_str_radix(&digits, 2)
                .map_err(|_| format!("'{text}' must have 1-16 binary digits"))?
                .to_be_bytes()
                .to_vec()
        }
        EncodeFormat::U16 => unsigned!(u16),
        EncodeFormat::I16 => signed!(i16),
        EncodeFormat::U32 => unsigned!(u32),
        EncodeFormat::I32 => signed!(i32),
        EncodeFormat::U64 => unsigned!(u64),
        EncodeFormat::I64 => signed!(i64),
        EncodeFormat::F32 => float!(f32),
        EncodeFormat::F64 => float!(f64),
    })
}

fn unsigned<T: Display>(
    text: &str,
    parse: fn(&str, u32) -> Result<T, ParseIntError>,
    max: T,
    name: &str,
) -> Result<T, String> {
    let hex = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"));
    let (digits, radix) = hex.map_or((text, 10), |hex| (hex, 16));
    parse(digits, radix).map_err(|_| {
        format!("'{text}' is not a {name} value: use 0 to {max}, decimal or 0x hexadecimal")
    })
}
