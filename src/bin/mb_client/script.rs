//! ModScan test scripts: comma-separated requests with the response each one expects.

use crate::actions::area_style;
use crate::cli::Common;
use crate::link::is_broadcast_function;
use crate::session::{Access, check_station, now_stamp, open_connection, transport_retries};
use crate::table::format_address;
use anyhow::Context as _;
use std::borrow::Cow;
use std::fmt::Display;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::time::Duration;
use tokio::time::timeout;
use tokio_modbus::client::{Client, Context};
use tokio_modbus::prelude::*;

/// The control code of one test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    /// `T`: a normal response whose data matches.
    Data,
    /// `D`: a normal response of the right size.
    Quantity,
    /// `1`, `2`, `3`, or `4`: this exception.
    Exception(u8),
    /// `R`: no response.
    Silence,
    /// `C`: a frame with a bad CRC. It is skipped.
    BadCrc,
}

/// The values of the DATA fields, in the form the function uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Values {
    /// The response data is not checked.
    Ignored,
    Bits(Vec<bool>),
    Words(Vec<u16>),
}

/// One test of a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Test {
    pub line: usize,
    pub name: String,
    pub node: u8,
    pub function: u8,
    /// PDU address, one less than the ADDRESS field.
    pub address: u16,
    pub length: u16,
    pub values: Values,
    pub expect: Expect,
}

/// Read every test up to `end`. An error names its line.
pub fn parse_script(text: &str) -> anyhow::Result<Vec<Test>> {
    let mut tests = Vec::new();
    // The fields of a test that a `\` continues on the next line.
    let mut open: Option<(usize, Vec<&str>)> = None;
    for (index, line) in text.lines().enumerate() {
        let (number, line) = (index + 1, line.trim());
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if open.is_none() && line.eq_ignore_ascii_case("end") {
            break;
        }
        let mut fields: Vec<&str> = line.split(',').map(str::trim).collect();
        let control = fields.pop().unwrap_or_default();
        let (first_line, fields) = match open.take() {
            None if fields.len() < 6 => anyhow::bail!(
                "line {number}: a test has at least 7 fields: name, node, function, address, length, data, control code"
            ),
            None => (number, fields),
            // The name field of a continuation line is ignored.
            Some((first_line, mut started)) => {
                started.extend(fields.into_iter().skip(1));
                (first_line, started)
            }
        };
        if control == "\\" {
            open = Some((first_line, fields));
            continue;
        }
        let test = parse_test(first_line, &fields, control)
            .map_err(|reason| anyhow::anyhow!("line {first_line}: {reason}"))?;
        tests.push(test);
    }
    if let Some((line, _)) = open {
        anyhow::bail!("line {line}: the continuation line is missing");
    }
    if tests.is_empty() {
        anyhow::bail!("the script has no tests");
    }
    Ok(tests)
}

fn parse_test(line: usize, fields: &[&str], control: &str) -> Result<Test, String> {
    let number = |name: &str, text: &str, range: std::ops::RangeInclusive<u32>| {
        text.parse()
            .ok()
            .filter(|value| range.contains(value))
            .ok_or_else(|| {
                let (min, max) = range.into_inner();
                format!("{name} '{text}' must be a decimal number {min}-{max}")
            })
    };
    let node = number("node", fields[1], 0..=255)? as u8;
    let function = number("function", fields[2], 1..=127)? as u8;
    let address = (number("address", fields[3], 1..=65536)? - 1) as u16;
    let length = number("length", fields[4], 0..=65535)? as u16;
    let expect = match control {
        "" | "T" | "t" => Expect::Data,
        "D" | "d" => Expect::Quantity,
        "1" => Expect::Exception(1),
        "2" => Expect::Exception(2),
        "3" => Expect::Exception(3),
        "4" => Expect::Exception(4),
        "R" | "r" => Expect::Silence,
        "C" | "c" => Expect::BadCrc,
        _ => {
            return Err(format!(
                "control code '{control}' is not T, D, 1, 2, 3, 4, R, C, or \\"
            ));
        }
    };
    let max_write = match function {
        1..=4 => None,
        5 | 6 => Some(1),
        15 => Some(1968),
        16 => Some(123),
        _ => return Err(format!("function {function} is not 1-6, 15, or 16")),
    };
    if let Some(max) = max_write
        && !(1..=max).contains(&length)
    {
        return Err(format!(
            "function {function} writes 1-{max} points, not {length}"
        ));
    }
    let data: Vec<&str> = fields[5..]
        .iter()
        .copied()
        .filter(|field| !field.is_empty())
        .collect();
    let checks_data = expect == Expect::Data;
    let values = if max_write.is_none() && !checks_data {
        Values::Ignored
    } else {
        // A write that should fail may leave its data out.
        let pad = max_write.is_some() && !matches!(expect, Expect::Data | Expect::Quantity);
        match function {
            1 | 2 | 5 | 15 => Values::Bits(coil_bits(function, &data, length.into(), pad)?),
            _ => Values::Words(register_words(&data, length.into(), pad)?),
        }
    };
    Ok(Test {
        line,
        name: fields[0].to_string(),
        node,
        function,
        address,
        length,
        values,
        expect,
    })
}

/// One DATA field.
enum Number {
    Integer(i64),
    Float(f32),
}

fn parse_number(text: &str) -> Result<Number, String> {
    let invalid = || {
        format!("data '{text}' is not a 32-bit decimal, 0x hexadecimal, or floating-point value")
    };
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        let value = u32::from_str_radix(hex, 16).map_err(|_| invalid())?;
        return Ok(Number::Integer(value.into()));
    }
    if text.contains(['.', 'e', 'E']) {
        let value = text.parse::<f32>().ok().filter(|value| value.is_finite());
        return value.map(Number::Float).ok_or_else(invalid);
    }
    let range = i64::from(i32::MIN)..=i64::from(u32::MAX);
    let value = text.parse().ok().filter(|value| range.contains(value));
    value.map(Number::Integer).ok_or_else(invalid)
}

/// Each field holds 32 coils, and the lowest bit is the first coil.
fn coil_bits(function: u8, data: &[&str], length: usize, pad: bool) -> Result<Vec<bool>, String> {
    let mut bits = Vec::new();
    for text in data {
        let Number::Integer(value) = parse_number(text)? else {
            return Err(format!("data '{text}' must be an integer for coils"));
        };
        if function == 5 {
            // Any value but 0 is ON, so 1 and 0xFF00 both work.
            bits.push(value != 0);
        } else {
            bits.extend((0..32).map(|bit| value >> bit & 1 != 0));
        }
    }
    if bits.len() < length && !pad {
        return Err(format!(
            "{} data field(s) are not enough for {length} points",
            data.len()
        ));
    }
    if bits.iter().skip(length).any(|bit| *bit) {
        return Err(format!("the data has bits set after {length} points"));
    }
    bits.resize(length, false);
    Ok(bits)
}

/// A floating-point value fills two registers, high register first. The manual does not give the
/// size of an integer, so LENGTH decides: every integer fills one register, or every integer two.
fn register_words(data: &[&str], length: usize, pad: bool) -> Result<Vec<u16>, String> {
    let numbers = data
        .iter()
        .map(|text| parse_number(text))
        .collect::<Result<Vec<_>, _>>()?;
    let floats = numbers
        .iter()
        .filter(|number| matches!(number, Number::Float(_)))
        .count();
    let integers = numbers.len() - floats;
    let one_each = 2 * floats + integers;
    let wide = one_each != length && 2 * (floats + integers) == length;
    if one_each != length && !wide && !(pad && one_each < length) {
        return Err(format!(
            "{integers} integer and {floats} floating-point value(s) do not fill {length} register(s)"
        ));
    }
    let mut words = Vec::new();
    for (number, text) in numbers.iter().zip(data) {
        let bits = match number {
            Number::Float(value) => value.to_bits(),
            Number::Integer(value) if wide => *value as u32,
            Number::Integer(value @ -32768..=65535) => {
                words.push(*value as u16);
                continue;
            }
            Number::Integer(_) => return Err(format!("data '{text}' does not fit one register")),
        };
        words.extend([(bits >> 16) as u16, bits as u16]);
    }
    words.resize(length, 0);
    Ok(words)
}

impl Test {
    fn request(&self) -> Request<'static> {
        let (address, length) = (self.address, self.length);
        match (self.function, &self.values) {
            (1, _) => Request::ReadCoils(address, length),
            (2, _) => Request::ReadDiscreteInputs(address, length),
            (3, _) => Request::ReadHoldingRegisters(address, length),
            (4, _) => Request::ReadInputRegisters(address, length),
            (5, Values::Bits(bits)) => Request::WriteSingleCoil(address, bits[0]),
            (6, Values::Words(words)) => Request::WriteSingleRegister(address, words[0]),
            (15, Values::Bits(bits)) => {
                Request::WriteMultipleCoils(address, Cow::Owned(bits.clone()))
            }
            (16, Values::Words(words)) => {
                Request::WriteMultipleRegisters(address, Cow::Owned(words.clone()))
            }
            _ => unreachable!("parse_test accepts only these functions"),
        }
    }

    /// The connection flags for this test's station.
    fn common(&self, common: &Common) -> Common {
        let mut common = common.clone();
        common.unit = Some(self.node);
        common
    }

    fn access(&self) -> Access {
        if is_broadcast_function(self.function) {
            Access::Write
        } else {
            Access::Read
        }
    }

    /// `Ok` describes a passed test, and `Err` says what was wrong.
    fn judge(&self, outcome: &Outcome, common: &Common) -> Result<String, String> {
        let expected = match self.expect {
            Expect::Data | Expect::Quantity => "a normal response".to_string(),
            Expect::Exception(code) => format!("exception {code:02}"),
            Expect::Silence | Expect::BadCrc => "no response".to_string(),
        };
        match (self.expect, outcome) {
            (Expect::Silence, Outcome::Silence) => Ok("no response".to_string()),
            (Expect::Exception(code), Outcome::Exception(got)) if code == *got => {
                Ok(format!("exception {code:02}"))
            }
            (Expect::Quantity, Outcome::Normal(_)) => Ok(format!("{} point(s)", self.length)),
            (Expect::Data, Outcome::Normal(response)) => self.compare(response, common),
            (_, outcome) => Err(format!("expected {expected}, got {outcome}")),
        }
    }

    /// The reply checks already compared a write's echo and a read's size with the request.
    fn compare(&self, response: &Response, common: &Common) -> Result<String, String> {
        let (expected, got): (Vec<u16>, Vec<u16>) = match (&self.values, response) {
            (Values::Bits(bits), Response::ReadCoils(got) | Response::ReadDiscreteInputs(got)) => (
                bits.iter().map(|bit| u16::from(*bit)).collect(),
                got.iter().map(|bit| u16::from(*bit)).collect(),
            ),
            (
                Values::Words(words),
                Response::ReadHoldingRegisters(got) | Response::ReadInputRegisters(got),
            ) => (words.clone(), got.clone()),
            _ => return Ok(format!("wrote {} point(s)", self.length)),
        };
        let mut wrong = (0..)
            .zip(expected.iter().zip(&got))
            .filter(|(_, (want, got))| want != got);
        let Some((offset, (want, first))) = wrong.next() else {
            return Ok(format!("{} point(s) match", self.length));
        };
        let prefix = [0, 1, 4, 3][usize::from(self.function - 1)];
        let address = format_address(
            area_style(common.notation, prefix),
            u32::from(self.address) + offset,
        );
        Err(format!(
            "{} of {} point(s) differ, first at address {address}: expected {want}, got {first}",
            1 + wrong.count(),
            self.length
        ))
    }
}

/// What came back for one request.
#[derive(Debug)]
enum Outcome {
    Normal(Response),
    Exception(u8),
    Silence,
    Failed(String),
}

impl Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Normal(_) => write!(f, "a normal response"),
            Self::Exception(code) => write!(f, "exception {code:02}"),
            Self::Silence => write!(f, "no response"),
            Self::Failed(reason) => write!(f, "an error: {reason}"),
        }
    }
}

/// Send a test's request. A test that expects no response is sent once.
///
/// A timeout or an error closes the connection, so a late reply cannot reach the next test.
async fn exchange(
    test: &Test,
    common: &Common,
    connection: &mut Option<Context>,
) -> anyhow::Result<Outcome> {
    let common = test.common(common);
    let mut retries = match test.expect {
        Expect::Silence => 0,
        _ => transport_retries(&common),
    };
    let limit = Duration::from_secs(common.response_timeout);
    loop {
        let client = match connection {
            Some(client) => client,
            None => connection.insert(open_connection(&common).await?),
        };
        client.set_slave(Slave(test.node));
        let outcome = match timeout(limit, client.call(test.request())).await {
            // The client answers a broadcast itself.
            Ok(Ok(Ok(_))) if common.is_broadcast() => Outcome::Silence,
            Ok(Ok(Ok(response))) => Outcome::Normal(response),
            Ok(Ok(Err(exception))) => Outcome::Exception(exception.into()),
            Ok(Err(err)) => Outcome::Failed(err.to_string()),
            Err(_) => Outcome::Silence,
        };
        if matches!(outcome, Outcome::Normal(_) | Outcome::Exception(_)) || common.is_broadcast() {
            return Ok(outcome);
        }
        *connection = None;
        if retries == 0 {
            return Ok(outcome);
        }
        retries -= 1;
    }
}

/// Counts and output of a run.
#[derive(Debug, Default)]
struct Report {
    passed: u64,
    failed: u64,
    skipped: u64,
    log: Option<File>,
}

impl Report {
    fn add(&mut self, test: &Test, verdict: Result<String, String>) -> anyhow::Result<()> {
        let (label, count, detail) = match verdict {
            _ if test.expect == Expect::BadCrc => (
                "SKIP",
                &mut self.skipped,
                "sending a bad CRC is not supported".to_string(),
            ),
            Ok(detail) => ("PASS", &mut self.passed, detail),
            Err(detail) => ("FAIL", &mut self.failed, detail),
        };
        *count += 1;
        self.print(&format!(
            "{label} line {} {}: {detail}",
            test.line, test.name
        ))
    }

    fn print(&mut self, text: &str) -> anyhow::Result<()> {
        println!("{text}");
        if let Some(log) = &mut self.log {
            writeln!(log, "{}\t{text}", now_stamp()).context("writing the log")?;
        }
        Ok(())
    }
}

/// Run a script `repeat` times. 0 repeats until interrupted. A failed test is an error.
pub async fn run(
    path: &Path,
    repeat: u64,
    log: Option<&Path>,
    common: &Common,
) -> anyhow::Result<()> {
    if common.unit.is_some() {
        anyhow::bail!("--unit is not used with a script; each line names its node");
    }
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let tests = parse_script(&String::from_utf8_lossy(&bytes))
        .with_context(|| format!("script {}", path.display()))?;
    for test in &tests {
        check_station(&test.common(common), test.access())
            .with_context(|| format!("script {} line {}", path.display(), test.line))?;
    }
    let mut report = Report::default();
    if let Some(log) = log {
        let file = OpenOptions::new().create(true).append(true).open(log);
        report.log = Some(file.with_context(|| format!("opening {}", log.display()))?);
    }
    tokio::select! {
        finished = run_tests(&tests, repeat, common, &mut report) => finished?,
        interrupted = tokio::signal::ctrl_c() => interrupted?,
    }
    let Report {
        passed,
        failed,
        skipped,
        ..
    } = report;
    report.print(&format!(
        "{passed} passed, {failed} failed, {skipped} skipped"
    ))?;
    if failed > 0 {
        anyhow::bail!("{failed} test(s) failed");
    }
    Ok(())
}

async fn run_tests(
    tests: &[Test],
    repeat: u64,
    common: &Common,
    report: &mut Report,
) -> anyhow::Result<()> {
    let mut connection = None;
    let mut round = 0;
    while repeat == 0 || round < repeat {
        for test in tests {
            let verdict = match test.expect {
                Expect::BadCrc => Ok(String::new()),
                _ => test.judge(&exchange(test, common, &mut connection).await?, common),
            };
            report.add(test, verdict)?;
        }
        round += 1;
    }
    Ok(())
}
