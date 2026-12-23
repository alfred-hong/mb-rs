//! `mb_client` against a live `mb_server`.
//!
//! Each test starts its own TCP server on 127.0.0.1. The snapshot makes the
//! register values known, because a bare server draws them at startup.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const SNAPSHOT: &str = "\
area,address,value
coil,0,1
coil,1,0
holding,0,1234
holding,1,7
input,0,42
input,1,8
";

fn startup_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct Server {
    child: Child,
    port: u16,
    csv: PathBuf,
    lines: std::sync::Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start(extra: &[&str]) -> Self {
        Self::start_with(SNAPSHOT, extra)
    }

    /// Start a server on a private copy of `snapshot`, because a clean stop rewrites the file.
    fn start_with(snapshot: &str, extra: &[&str]) -> Self {
        let _guard = startup_lock().lock().expect("server startup lock");
        let port = free_port();
        let csv = std::env::temp_dir().join(format!("mb-rs-{}-{port}.csv", std::process::id()));
        std::fs::write(&csv, snapshot).expect("write snapshot");

        let port_text = port.to_string();
        let csv_text = csv.to_string_lossy().into_owned();
        let mut args = vec![
            "--ip".to_string(),
            "127.0.0.1".to_string(),
            "--port".to_string(),
            port_text,
        ];
        let supplied = |name: &str| extra.contains(&name);
        if !supplied("--num-coils") {
            args.extend(["--num-coils".into(), "2".into()]);
        }
        if !supplied("--num-discrete") {
            args.extend(["--num-discrete".into(), "2".into()]);
        }
        if !supplied("--num-holding") {
            args.extend(["--num-holding".into(), "2".into()]);
        }
        if !supplied("--num-input") {
            args.extend(["--num-input".into(), "2".into()]);
        }
        args.push("--csv".into());
        args.push(csv_text);
        args.extend(extra.iter().map(|arg| (*arg).to_string()));
        let mut command = Command::new(env!("CARGO_BIN_EXE_mb_server"));
        command
            .args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("spawn mb_server");
        let stdout = child.stdout.take().expect("server stdout");
        let lines = std::sync::Arc::new(Mutex::new(Vec::new()));
        let recorded = lines.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else {
                    break;
                };
                if line.contains("listening") {
                    let _ = sender.send(());
                }
                recorded.lock().expect("server log").push(line);
            }
        });
        if receiver.recv_timeout(Duration::from_secs(5)).is_err() {
            let _ = child.kill();
            let status = child.wait();
            let stderr = child.stderr.take();
            let mut detail = String::new();
            if let Some(stderr) = stderr {
                let _ = std::io::Read::read_to_string(
                    &mut std::io::BufReader::new(stderr),
                    &mut detail,
                );
            }
            panic!("mb_server did not listen on {port}: {status:?} {detail}");
        }
        Self {
            child,
            port,
            csv,
            lines,
        }
    }

    fn stop_and_keep_snapshot(&mut self) {
        let pid = self.child.id().to_string();
        let _ = Command::new("kill").args(["-INT", &pid]).status();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("mb_server did not exit after SIGINT");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.csv);
    }
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a free port");
    listener.local_addr().expect("port").port()
}

fn expect_server_rejects(args: &[&str], needle: &str) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_mb_server"))
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mb_server");
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(status) = child.try_wait().expect("server status") {
            let mut err = String::new();
            if let Some(mut stderr) = child.stderr.take() {
                let _ = std::io::Read::read_to_string(&mut stderr, &mut err);
            }
            let _ = child.kill();
            let _ = child.wait();
            assert!(!status.success(), "server accepted {:?}\n{err}", args);
            assert!(err.contains(needle), "expected {needle} in:\n{err}");
            return;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("mb_server kept running; expected it to reject {args:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn run_client(port: u16, args: &[&str]) -> Output {
    let port = port.to_string();
    Command::new(env!("CARGO_BIN_EXE_mb_client"))
        .args(args)
        .args(["--ip", "127.0.0.1", "--port", &port])
        .output()
        .expect("spawn mb_client")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn expect_no_response(output: &Output) {
    assert!(
        !output.status.success(),
        "client should fail when the server stays silent:\n{}",
        stdout(output)
    );
    let err = stderr(output);
    assert!(
        err.contains("timed out") || err.contains("Operation now in progress"),
        "{err}"
    );
}

fn expect_ok(output: &Output) -> String {
    let text = stdout(output);
    assert!(
        output.status.success(),
        "client failed: {}\n{text}",
        stderr(output)
    );
    text
}

fn client_ok(port: u16, args: &[&str]) -> String {
    let output = run_client(port, args);
    expect_ok(&output)
}

fn assert_client_ok(port: u16, args: &[&str], needle: &str) {
    let text = client_ok(port, args);
    assert!(
        text.contains(needle),
        "expected {needle} in:\n{text}\nargs: {args:?}"
    );
}

fn assert_client_err(port: u16, args: &[&str], needle: &str) {
    let output = run_client(port, args);
    assert!(
        !output.status.success(),
        "client accepted {:?}\n{}",
        args,
        stdout(&output)
    );
    let err = format!("{}{}", stderr(&output), stdout(&output));
    assert!(err.contains(needle), "expected {needle} in:\n{err}");
}

fn read_holding(port: u16, station: u8, address: u16, qty: u16) -> String {
    let station = station.to_string();
    let address = address.to_string();
    let qty = qty.to_string();
    let output = run_client(
        port,
        &[
            "read",
            "holding",
            "--unit",
            &station,
            "--address",
            &address,
            "--qty",
            &qty,
        ],
    );
    expect_ok(&output)
}

#[test]
fn client_reads_the_server_snapshot() {
    let server = Server::start(&[]);

    let holding = read_holding(server.port, 1, 0, 2);
    assert!(holding.contains("0        1234"));
    assert!(holding.contains("1        7"));

    let decoded = run_client(
        server.port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "1",
            "--decode",
            "hex",
        ],
    );
    let decoded = expect_ok(&decoded);
    assert!(decoded.contains("0x04D2"), "{decoded}");

    let coils = run_client(
        server.port,
        &[
            "read",
            "coil",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "2",
        ],
    );
    let coils = expect_ok(&coils);
    assert!(coils.contains("0        ON"), "{coils}");
    assert!(coils.contains("1        OFF"), "{coils}");

    let inputs = run_client(
        server.port,
        &[
            "read",
            "input",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "1",
        ],
    );
    let inputs = expect_ok(&inputs);
    assert!(inputs.contains("0        42"), "{inputs}");

    let discrete = run_client(
        server.port,
        &[
            "read",
            "discrete",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "2",
        ],
    );
    let discrete = expect_ok(&discrete);
    assert!(discrete.contains("0        OFF"), "{discrete}");
    assert!(discrete.contains("1        OFF"), "{discrete}");
}

#[test]
fn client_write_is_visible_from_the_other_station() {
    let server = Server::start(&["--unit", "1", "--unit", "2"]);

    let written = run_client(
        server.port,
        &[
            "write",
            "holding",
            "--unit",
            "2",
            "--address",
            "0",
            "--value",
            "99",
        ],
    );
    let written = expect_ok(&written);
    assert!(written.contains("Wrote holding register at address 0 with value 99"));

    let seen = read_holding(server.port, 1, 0, 1);
    assert!(seen.contains("0        99"), "{seen}");

    let coil = run_client(
        server.port,
        &[
            "write",
            "coil",
            "--unit",
            "1",
            "--address",
            "1",
            "--value",
            "1",
        ],
    );
    expect_ok(&coil);
    let coils = run_client(
        server.port,
        &[
            "read",
            "coil",
            "--unit",
            "2",
            "--address",
            "1",
            "--qty",
            "1",
        ],
    );
    let coils = expect_ok(&coils);
    assert!(coils.contains("1        ON"), "{coils}");
}

#[test]
fn address_outside_the_window_is_exception_02() {
    let server = Server::start(&[]);
    let output = run_client(
        server.port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "2",
            "--qty",
            "1",
        ],
    );
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("IllegalDataAddress"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn forced_exception_does_not_change_the_register() {
    let server = Server::start(&["--exception-function", "6", "--exception-code", "2"]);
    let output = run_client(
        server.port,
        &[
            "write",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--value",
            "55",
        ],
    );
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("IllegalDataAddress"),
        "{}",
        stderr(&output)
    );

    let holding = read_holding(server.port, 1, 0, 1);
    assert!(holding.contains("0        1234"), "{holding}");
}

#[test]
fn unknown_station_gets_no_response() {
    let server = Server::start(&[]);
    let output = run_client(
        server.port,
        &[
            "read",
            "holding",
            "--unit",
            "9",
            "--address",
            "0",
            "--qty",
            "1",
            "--response-timeout",
            "1",
        ],
    );
    assert!(!output.status.success());
    expect_no_response(&output);
}

#[test]
fn silence_discards_a_client_write() {
    let server = Server::start(&["--silence-writes"]);
    let output = run_client(
        server.port,
        &[
            "write",
            "holding",
            "--unit",
            "1",
            "--address",
            "1",
            "--value",
            "55",
            "--response-timeout",
            "1",
        ],
    );
    assert!(!output.status.success());
    expect_no_response(&output);

    let holding = read_holding(server.port, 1, 1, 1);
    assert!(holding.contains("1        7"), "{holding}");
}

#[test]
fn clean_stop_rewrites_the_snapshot() {
    let mut server = Server::start(&[]);
    let written = run_client(
        server.port,
        &[
            "write",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--value",
            "99",
        ],
    );
    expect_ok(&written);
    let csv = server.csv.clone();
    server.stop_and_keep_snapshot();
    let text = std::fs::read_to_string(&csv).expect("read snapshot");
    assert!(text.contains("holding,0,99"), "{text}");
    assert_eq!(text.lines().next(), Some("area,address,value"));
}

#[test]
fn verbose_log_names_the_request_and_the_peer() {
    let server = Server::start(&["-v"]);
    let holding = read_holding(server.port, 1, 0, 1);
    assert!(holding.contains("0        1234"), "{holding}");
    let log = server.lines.lock().expect("log").join("\n");
    assert!(log.contains("station=1"), "{log}");
    assert!(log.contains("fc=0x03"), "{log}");
    assert!(log.contains("addr=0"), "{log}");
    assert!(log.contains("qty=1"), "{log}");
    assert!(log.contains("result=ok"), "{log}");
    assert!(log.contains("from 127.0.0.1"), "{log}");
}

#[test]
fn response_delay_is_visible_to_the_client() {
    let server = Server::start(&["--delay-ms", "400"]);
    let started = Instant::now();
    let holding = read_holding(server.port, 1, 0, 1);
    assert!(holding.contains("0        1234"), "{holding}");
    assert!(started.elapsed() >= Duration::from_millis(300));
}

#[test]
fn tcp_unit_0_and_an_omitted_station_reach_the_device() {
    let server = Server::start(&[]);
    assert_client_ok(
        server.port,
        &[
            "write",
            "holding",
            "--unit",
            "0",
            "--address",
            "0",
            "--value",
            "77",
        ],
        "Wrote holding",
    );
    assert_client_ok(
        server.port,
        &["read", "holding", "--address", "0"],
        "0        77",
    );
}

#[test]
fn device_failure_exception_does_not_return_the_register() {
    let server = Server::start(&["--exception-function", "3", "--exception-code", "4"]);
    let output = run_client(
        server.port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "1",
        ],
    );
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("ServerDeviceFailure"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn server_rejects_bad_arguments_and_snapshots() {
    expect_server_rejects(&["--unit", "0"], "broadcast");
    expect_server_rejects(&["--unit", "248"], "1-247");
    expect_server_rejects(
        &["--ip", "127.0.0.1", "--device", "/dev/null"],
        "cannot be used with",
    );
    expect_server_rejects(
        &["--device", "/dev/null", "--rtu-over-tcp"],
        "cannot be used with",
    );
    expect_server_rejects(
        &["--exception-function", "6"],
        "--exception-function requires --exception-code",
    );
    expect_server_rejects(
        &["--exception-function", "6", "--exception-code", "9"],
        "must be 2, 3, or 4",
    );

    let dir = std::env::temp_dir();
    let discrete = dir.join(format!("mb-rs-discrete-{}.csv", std::process::id()));
    std::fs::write(&discrete, "area,address,value\ndiscrete,0,1\n").unwrap();
    expect_server_rejects(
        &[
            "--ip",
            "127.0.0.1",
            "--num-discrete",
            "2",
            "--csv",
            discrete.to_str().unwrap(),
        ],
        "discrete",
    );
    let _ = std::fs::remove_file(&discrete);

    let outside = dir.join(format!("mb-rs-outside-{}.csv", std::process::id()));
    std::fs::write(&outside, "area,address,value\nholding,5,1\n").unwrap();
    expect_server_rejects(
        &[
            "--ip",
            "127.0.0.1",
            "--num-holding",
            "2",
            "--csv",
            outside.to_str().unwrap(),
        ],
        "outside",
    );
    let _ = std::fs::remove_file(&outside);

    let missing = dir.join(format!("mb-rs-missing-{}.csv", std::process::id()));
    let _ = std::fs::remove_file(&missing);
    expect_server_rejects(
        &["--ip", "127.0.0.1", "--csv", missing.to_str().unwrap()],
        "reading",
    );
}

#[test]
fn client_reports_a_closed_port() {
    let port = free_port();
    let output = run_client(
        port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "1",
        ],
    );
    assert!(!output.status.success());
    let err = stderr(&output);
    assert!(
        err.contains("Failed to connect") || err.contains("Connection refused"),
        "{err}"
    );
}

#[test]
fn server_reports_a_port_already_in_use() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("hold a port");
    let port = listener.local_addr().expect("port").port().to_string();
    expect_server_rejects(
        &["--ip", "127.0.0.1", "--port", &port],
        "Address already in use",
    );
}

#[test]
fn idle_client_is_disconnected() {
    let server = Server::start(&["--idle-timeout", "1"]);
    let addr = format!("127.0.0.1:{}", server.port);
    let mut stream = std::net::TcpStream::connect(addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut buf = [0u8; 8];
    let n = std::io::Read::read(&mut stream, &mut buf).expect("read until close");
    assert_eq!(n, 0);
}

#[test]
fn scan_interval_is_shorter_than_one_second() {
    let server = Server::start(&["-v"]);
    let output = run_client(
        server.port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "1",
            "--timeout",
            "2",
            "--interval",
            "400",
        ],
    );
    expect_ok(&output);
    let text = stdout(&output);
    assert!(text.contains("requests="), "{text}");
    let log = server.lines.lock().expect("log").join("\n");
    let samples = log.matches("fc=0x03").count();
    assert!(samples >= 3, "samples={samples}\n{log}");
}

#[test]
fn a_failed_scan_stays_up_and_counts_the_miss() {
    let server = Server::start(&["--exception-function", "3", "--exception-code", "2"]);
    let output = run_client(
        server.port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "1",
            "--timeout",
            "2",
            "--interval",
            "400",
        ],
    );
    expect_ok(&output);
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(text.contains("valid=0"), "{text}");
    assert!(text.contains("IllegalDataAddress"), "{text}");
}

#[test]
fn scan_log_records_each_sample() {
    let server = Server::start(&[]);
    let path = std::env::temp_dir().join(format!("mb-rs-scan-{}.log", std::process::id()));
    let log = path.to_str().expect("log path");
    let output = run_client(
        server.port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "1",
            "--timeout",
            "2",
            "--interval",
            "400",
            "--log",
            log,
        ],
    );
    expect_ok(&output);
    let text = std::fs::read_to_string(&path).expect("read scan log");
    let _ = std::fs::remove_file(&path);
    assert!(text.lines().count() >= 2, "{text}");
    assert!(text.contains("1234"), "{text}");
    assert!(text.contains('T') && text.contains('Z'), "{text}");
}

#[test]
fn modicon_notation_prints_the_area_reference() {
    let server = Server::start(&[]);
    let holding = run_client(
        server.port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "1",
            "--notation",
            "modicon",
        ],
    );
    expect_ok(&holding);
    let text = stdout(&holding);
    assert!(text.contains("40001"), "{text}");
    assert!(text.contains("1234"), "{text}");
}

#[test]
fn hex_notation_covers_coil_register_and_decoded_tables() {
    let server = Server::start(&["--num-holding", "200"]);
    let port = server.port;
    let write = ["write", "holding", "--address", "100", "--value", "5,6"];
    let hex = ["--notation", "hex"];
    for (args, needle) in [
        (
            &["read", "coil", "--address", "0", "--qty", "2"][..],
            "0x0001   OFF",
        ),
        (&write, "0x0065   6"),
        (
            &["read", "holding", "--address", "100", "--qty", "2"],
            "0x0064   5",
        ),
        (
            &[
                "read",
                "holding",
                "--address",
                "100",
                "--qty",
                "2",
                "--decode",
                "u16",
            ],
            "0x0065   6",
        ),
    ] {
        assert_client_ok(port, &[args, &hex].concat(), needle);
    }
}

#[test]
fn encoded_writes_read_back_with_the_same_flags() {
    let server = Server::start(&["--num-holding", "200"]);
    let port = server.port;
    let layouts = [
        &[][..],
        &["--order", "lsrf"],
        &["--swap-bytes"],
        &["--order", "lsrf", "--swap-bytes"],
    ];
    for layout in layouts {
        for (format, value) in [("f32", "--value=-1.5,2.25"), ("i32", "--value=-7,8")] {
            let write = [
                "write",
                "holding",
                "--address",
                "10",
                "--encode",
                format,
                value,
            ];
            assert_client_ok(port, &[&write, layout].concat(), "Wrote 4 holding");
            let read = [
                "read",
                "holding",
                "--address",
                "10",
                "--qty",
                "4",
                "--decode",
                format,
            ];
            let text = client_ok(port, &[&read, layout].concat());
            for expected in value.trim_start_matches("--value=").split(',') {
                assert!(
                    text.contains(&format!(" {expected}\n")),
                    "{layout:?} {text}"
                );
            }
        }
        let both = [
            "read-write",
            "--read-address",
            "20",
            "--read-qty",
            "2",
            "--address",
            "20",
            "--value",
            "-9",
            "--encode",
            "i32",
            "--decode",
            "i32",
        ];
        assert_client_ok(port, &[&both, layout].concat(), "20       -9");
    }
    let one = ["write", "holding", "--address", "0", "--value"];
    for (rest, needle) in [
        (&["70000", "--encode", "u16"][..], "u16 value"),
        (&["70000"], "0-65535"),
        (&["1", "--swap-bytes"], "require --encode"),
    ] {
        assert_client_err(port, &[&one, rest].concat(), needle);
    }
    // 62 f32 values need 124 registers.
    let many = vec!["1"; 62].join(",");
    assert_client_err(
        port,
        &[&one[..], &[&many, "--encode", "f32"]].concat(),
        "at most 123",
    );
}

#[test]
fn saved_values_can_be_written_back() {
    let server = Server::start(&["--num-holding", "20", "--num-coils", "20"]);
    let port = server.port;
    let path = std::env::temp_dir().join(format!("mb-rs-values-{}.txt", std::process::id()));
    let file = path.to_str().unwrap();

    client_ok(
        port,
        &[
            "read",
            "holding",
            "--address",
            "0",
            "--qty",
            "2",
            "--save-values",
            file,
        ],
    );
    client_ok(
        port,
        &["write", "holding", "--address", "10", "--value-file", file],
    );
    let copied = client_ok(port, &["read", "holding", "--address", "10", "--qty", "2"]);
    assert!(
        copied.contains("10       1234") && copied.contains("11       7"),
        "{copied}"
    );

    client_ok(
        port,
        &[
            "read",
            "coil",
            "--address",
            "0",
            "--qty",
            "2",
            "--save-values",
            file,
        ],
    );
    client_ok(
        port,
        &["write", "coil", "--address", "10", "--value-file", file],
    );
    let copied = client_ok(port, &["read", "coil", "--address", "10", "--qty", "2"]);
    assert!(
        copied.contains("10       ON") && copied.contains("11       OFF"),
        "{copied}"
    );

    let write = ["write", "holding", "--address", "0", "--value-file", file];
    std::fs::write(&path, "1\nfive\n").unwrap();
    assert_client_err(port, &write, "line 2");
    assert_client_err(
        port,
        &[&write[..], &["--value", "1"]].concat(),
        "cannot be used with",
    );
    let _ = std::fs::remove_file(&path);
    assert_client_err(port, &write, "reading");
}

#[test]
fn multiple_uses_the_multiple_write_function_for_one_value() {
    let server = Server::start(&[]);
    for (area, single, multiple) in [("coil", "05", "0F"), ("holding", "06", "10")] {
        let write = [
            "write",
            area,
            "--address",
            "0",
            "--value",
            "1",
            "--unit",
            "1",
            "-v",
        ];
        for (extra, function) in [(&[][..], single), (&["--multiple"], multiple)] {
            let output = run_client(server.port, &[&write, extra].concat());
            expect_ok(&output);
            let frames = stderr(&output).to_uppercase();
            assert!(
                frames.contains(&format!(" 01 {function} 00 00")),
                "{frames}"
            );
        }
    }
}

/// A UDP device that answers the numbered requests. Each reply is a PDU sent with the request's
/// transaction id plus an offset, or raw bytes.
enum UdpReply {
    Pdu(u16, &'static [u8]),
    Raw(&'static [u8]),
}

fn udp_device(script: Vec<Vec<UdpReply>>) -> (u16, std::thread::JoinHandle<Vec<Vec<u8>>>) {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let port = socket.local_addr().unwrap().port();
    let device = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for replies in script {
            let mut buf = [0u8; 512];
            let (size, peer) = socket.recv_from(&mut buf).expect("a request");
            let transaction = u16::from_be_bytes([buf[0], buf[1]]);
            for reply in replies {
                let bytes = match reply {
                    UdpReply::Raw(bytes) => bytes.to_vec(),
                    UdpReply::Pdu(offset, pdu) => {
                        let mut frame = transaction.wrapping_add(offset).to_be_bytes().to_vec();
                        frame.extend([0, 0, 0, pdu.len() as u8 + 1, buf[6]]);
                        frame.extend(pdu);
                        frame
                    }
                };
                socket.send_to(&bytes, peer).unwrap();
            }
            requests.push(buf[..size].to_vec());
        }
        requests
    });
    (port, device)
}

#[test]
fn udp_requests_use_one_datagram_and_ignore_foreign_replies() {
    use UdpReply::{Pdu, Raw};
    let read = ["read", "holding", "--address", "0", "--udp"];
    let (port, device) = udp_device(vec![vec![
        Raw(b"noise"),
        Raw(&[0, 0, 0, 0, 0, 5, 255, 3, 2, 0, 1, 9]),
        Pdu(7, &[3, 2, 0, 5]),
        Pdu(0, &[3, 2, 0, 42]),
    ]]);
    assert_client_ok(port, &read, "0        42");
    let requests = device.join().unwrap();
    assert_eq!(requests[0][2..], [0, 0, 0, 6, 255, 3, 0, 0, 0, 1]);

    let (port, device) = udp_device(vec![vec![Pdu(0, &[0x83, 2])]]);
    assert_client_err(port, &read, "IllegalDataAddress");
    device.join().unwrap();

    // The first reply is lost. It arrives before the reply to the second request.
    let (port, device) = udp_device(vec![
        vec![],
        vec![Pdu(0xFFFF, &[3, 2, 0, 1]), Pdu(0, &[3, 2, 0, 2])],
    ]);
    let wait = ["--response-timeout", "1"];
    assert_client_ok(port, &[&read[..], &wait].concat(), "0        2");
    let requests = device.join().unwrap();
    assert_ne!(requests[0][..2], requests[1][..2]);

    let (port, device) = udp_device(vec![]);
    device.join().unwrap();
    assert_client_err(
        port,
        &[&read[..], &wait].concat(),
        "timed out after 1 seconds",
    );
}

#[test]
fn udp_needs_an_ip_address() {
    for args in [&["--udp"][..], &["--udp", "--device", "/dev/null"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_mb_client"))
            .args(["read", "coil", "--address", "0"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
    }
}

/// Run every public function against a fresh server with at least 200 points in each area.
fn check_every_public_function(run: impl Fn(&[&str]) -> Output) {
    for (args, needle) in [
        (
            &["write", "coil", "--address", "0", "--value", "1"][..],
            "ON",
        ),
        (
            &["write", "coil", "--address", "1", "--value", "0,1"],
            "Wrote 2",
        ),
        (
            &["read", "coil", "--address", "0", "--qty", "3"],
            "2        ON",
        ),
        (&["read", "discrete", "--address", "0"], "OFF"),
        (
            &["write", "holding", "--address", "0", "--value", "2"],
            "Wrote",
        ),
        (
            &["write", "holding", "--address", "1", "--value", "18,9"],
            "Wrote 2",
        ),
        (
            &["read", "holding", "--address", "0", "--qty", "125"],
            "2        9",
        ),
        (&["read", "input", "--address", "0"], "Read 1"),
        (&["read", "exception-status"], "coil 0: ON"),
        (
            &["diagnostics", "--sub", "echo", "--data", "0xA537"],
            "0xA537",
        ),
        (&["read", "event-counter"], "ready"),
        (&["read", "event-log"], "receive"),
        (&["read", "server-id"], "mb-rs"),
        (&["write", "file", "--group", "4:7:1711,2"], "Wrote 1 file"),
        (&["read", "file", "--group", "4:7:2"], "1711"),
        (&["read", "fifo", "--address", "0"], "count 2"),
        (
            &[
                "write",
                "mask",
                "--address",
                "1",
                "--and",
                "0xF2",
                "--or",
                "0x25",
            ],
            "Mask",
        ),
        (
            &[
                "read-write",
                "--read-address",
                "1",
                "--address",
                "3",
                "--value",
                "5",
            ],
            "1        23",
        ),
        (&["read", "device-id", "--code", "regular"], "VendorUrl"),
    ] {
        let text = expect_ok(&run(&[args, &["--unit", "1"]].concat()));
        assert!(text.contains(needle), "{args:?}: {text}");
    }
    let unknown = run(&["raw", "--function", "65", "--unit", "1"]);
    assert!(stderr(&unknown).contains("IllegalFunction"), "{unknown:?}");
}

const LARGE: [&str; 8] = [
    "--num-coils",
    "200",
    "--num-discrete",
    "200",
    "--num-holding",
    "200",
    "--num-input",
    "200",
];

#[test]
fn every_public_function_works_over_udp() {
    let mut server = Server::start(&[&LARGE[..], &["--udp"]].concat());
    let port = server.port;
    check_every_public_function(|args| run_client(port, &[args, &["--udp"]].concat()));
    let write = [
        "write",
        "holding",
        "--address",
        "9",
        "--value",
        "99",
        "--udp",
    ];
    assert_client_ok(port, &write, "Wrote");
    let csv = server.csv.clone();
    server.stop_and_keep_snapshot();
    let saved = std::fs::read_to_string(csv).unwrap();
    assert!(saved.contains("holding,9,99\n"), "{saved}");
}

#[test]
fn udp_server_drops_malformed_datagrams_and_delays_only_the_response() {
    let server = Server::start(&["--udp", "--delay-ms", "500"]);
    let peer = || {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.connect(("127.0.0.1", server.port)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        socket
    };
    let (first, second) = (peer(), peer());
    let read = [0, 1, 0, 0, 0, 6, 1, 3, 0, 0, 0, 1];
    first.send(&read[..11]).unwrap();
    first.send(&[&read[..], &[0]].concat()).unwrap();
    first.send(&[0, 1, 0, 1, 0, 6, 1, 3, 0, 0, 0, 1]).unwrap();
    first.send(&[0; 400]).unwrap();
    // Station 9 is not served.
    first.send(&[0, 1, 0, 0, 0, 6, 9, 3, 0, 0, 0, 1]).unwrap();

    let started = Instant::now();
    for transaction in 2..7 {
        let mut request = read;
        request[1] = transaction;
        first.send(&request).unwrap();
        second.send(&request).unwrap();
    }
    let mut seen = Vec::new();
    let mut buf = [0u8; 300];
    for _ in 2..7 {
        let size = first.recv(&mut buf).unwrap();
        assert_eq!(buf[2..size], [0, 0, 0, 5, 1, 3, 2, 0x04, 0xD2]);
        seen.push(buf[1]);
        second.recv(&mut buf).unwrap();
    }
    seen.sort();
    assert_eq!(seen, [2, 3, 4, 5, 6]);
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(500), "{elapsed:?}");
    assert!(elapsed < Duration::from_millis(1500), "{elapsed:?}");
}

#[test]
fn udp_server_applies_faults_like_tcp() {
    let udp = ["--udp", "--response-timeout", "1", "--retries", "0"];
    let write = [
        &["write", "holding", "--address", "0", "--value", "5"][..],
        &udp,
    ]
    .concat();
    let forced = Server::start(&[
        "--udp",
        "--exception-function",
        "6",
        "--exception-code",
        "4",
    ]);
    assert_client_err(forced.port, &write, "ServerDeviceFailure");
    let silent = Server::start(&["--udp", "--silence-writes"]);
    expect_no_response(&run_client(silent.port, &write));
    let read = [&["read", "holding", "--address", "0"][..], &udp].concat();
    assert_client_ok(silent.port, &read, "0        1234");
    for other in [
        &["--rtu-over-tcp"][..],
        &["--device", "/dev/null"],
        &["--idle-timeout", "1"],
    ] {
        expect_server_rejects(&[&["--udp"][..], other].concat(), "cannot be used with");
    }
}

fn script_file(name: &str, text: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("mb-rs-{name}-{}.csv", std::process::id()));
    std::fs::write(&path, text).unwrap();
    path
}

#[test]
fn the_example_script_passes_against_the_example_map() {
    let size = "10000";
    let server = Server::start_with(
        include_str!("../examples/server-map.csv"),
        &[
            "--num-coils",
            size,
            "--num-discrete",
            size,
            "--num-holding",
            size,
            "--num-input",
            size,
        ],
    );
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/modscan-test.csv");
    let text = client_ok(server.port, &["script", script, "--response-timeout", "1"]);
    assert!(text.ends_with("14 passed, 0 failed, 0 skipped\n"), "{text}");
}

#[test]
fn a_script_passes_when_every_response_is_expected() {
    let server = Server::start(&["--num-coils", "200", "--num-holding", "200"]);
    let path = script_file(
        "script-ok",
        "\
Write coils,1,15,100,20,0xAAAAA,T
Read coils,1,1,100,20,0xAAAAA,T
Quantity only,1,3,1,100,0,D
Past the window,1,3,190,20,0,2
Too many,1,3,100,1000,0,3
Unknown node,73,1,1,1,0,R
Known after a timeout,1,4,1,1,42,T
Coil,1,5,1,1,1,T
Register,1,6,150,1,-2,T
Floats,1,16,100,6,1.00,\\
,2.00,3.00,,,,T
Read floats,1,3,100,6,1.00,\\
,2.00,3.00,,,,T
Bad CRC,1,1,1,1,0,C
end
",
    );
    let log = path.with_extension("log");
    let (file, log_file) = (path.to_str().unwrap(), log.to_str().unwrap());
    let args = [
        "script",
        file,
        "--repeat",
        "2",
        "--response-timeout",
        "1",
        "--log",
        log_file,
    ];
    let text = client_ok(server.port, &args);
    assert!(
        text.contains("PASS line 5 Too many: exception 03"),
        "{text}"
    );
    assert!(text.contains("SKIP line 14 Bad CRC"), "{text}");
    assert!(text.ends_with("22 passed, 0 failed, 2 skipped\n"), "{text}");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert_eq!(logged.lines().count(), 25, "{logged}");
    // The script's address 100 is PDU address 99.
    assert_client_ok(
        server.port,
        &[
            "read",
            "holding",
            "--address",
            "99",
            "--qty",
            "2",
            "--decode",
            "f32",
        ],
        "99       1.0",
    );
    let _ = (std::fs::remove_file(&path), std::fs::remove_file(&log));
}

#[test]
fn a_script_with_a_failed_test_exits_with_status_1() {
    let server = Server::start(&[]);
    let path = script_file(
        "script-bad",
        "\
Wrong data,1,3,1,2,1234,8,T
Wrong exception,1,3,100,1,0,1
Answered,1,3,1,1,0,R
No answer,9,3,1,1,0,D
",
    );
    let file = path.to_str().unwrap();
    let base = ["script", file, "--response-timeout", "1", "--retries", "0"];
    let output = run_client(server.port, &base);
    assert_eq!(output.status.code(), Some(1));
    let text = stdout(&output);
    for needle in [
        "FAIL line 1 Wrong data: 1 of 2 point(s) differ, first at address 1: expected 8, got 7",
        "FAIL line 2 Wrong exception: expected exception 01, got exception 02",
        "FAIL line 3 Answered: expected no response, got a normal response",
        "FAIL line 4 No answer: expected a normal response, got no response",
        "0 passed, 4 failed, 0 skipped",
    ] {
        assert!(text.contains(needle), "{needle} in {text}");
    }
    assert_client_err(
        server.port,
        &[&base[..], &["--unit", "1"]].concat(),
        "names its node",
    );

    std::fs::write(&path, "ok,1,3,1,1,0,D\nbad,1,3,1,1,0,Z\n").unwrap();
    assert_client_err(server.port, &base, "line 2: control code");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn verbose_client_prints_frame_bytes() {
    let server = Server::start(&[]);
    let output = run_client(
        server.port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "1",
            "-v",
        ],
    );
    expect_ok(&output);
    let err = stderr(&output);
    assert!(err.contains("tx "), "{err}");
    assert!(err.contains("rx "), "{err}");
}

#[test]
fn response_timeout_ends_a_silent_station_sooner() {
    let server = Server::start(&[]);
    let started = Instant::now();
    let output = run_client(
        server.port,
        &[
            "read",
            "holding",
            "--unit",
            "9",
            "--address",
            "0",
            "--qty",
            "1",
            "--response-timeout",
            "1",
        ],
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_secs(2) && elapsed < Duration::from_secs(5),
        "three one-second attempts took {elapsed:?}"
    );
    expect_no_response(&output);
}

#[test]
fn mei_type_13_returns_illegal_function_on_the_same_connection() {
    let server = Server::start(&[]);
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", server.port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("read timeout");
    let mei13 = [0x00, 0x11, 0x00, 0x00, 0x00, 0x04, 0x01, 0x2B, 0x0D, 0x00];
    std::io::Write::write_all(&mut stream, &mei13).expect("write mei 13");
    let mut buf = [0u8; 16];
    let n = std::io::Read::read(&mut stream, &mut buf).expect("read exception");
    assert_eq!(
        &buf[..n],
        &[0x00, 0x11, 0x00, 0x00, 0x00, 0x03, 0x01, 0xAB, 0x01]
    );
    let read = [
        0x00, 0x12, 0x00, 0x00, 0x00, 0x06, 0x01, 0x03, 0x00, 0x00, 0x00, 0x01,
    ];
    std::io::Write::write_all(&mut stream, &read).expect("write holding read");
    let n = std::io::Read::read(&mut stream, &mut buf).expect("read holding");
    assert!(n >= 11, "short response {n} {buf:?}");
    assert_eq!(buf[7], 0x03, "function {buf:?}");
    assert_eq!(&buf[9..11], &1234u16.to_be_bytes());
}

#[test]
fn illegal_coil_value_returns_exception_03_and_leaves_the_coil() {
    let server = Server::start(&[]);
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", server.port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("read timeout");
    let illegal = [
        0x00, 0x21, 0x00, 0x00, 0x00, 0x06, 0x01, 0x05, 0x00, 0x00, 0x00, 0x01,
    ];
    std::io::Write::write_all(&mut stream, &illegal).expect("write illegal coil");
    let mut buf = [0u8; 16];
    let n = std::io::Read::read(&mut stream, &mut buf).expect("read exception");
    assert_eq!(
        &buf[..n],
        &[0x00, 0x21, 0x00, 0x00, 0x00, 0x03, 0x01, 0x85, 0x03]
    );
    let read = [
        0x00, 0x22, 0x00, 0x00, 0x00, 0x06, 0x01, 0x01, 0x00, 0x00, 0x00, 0x01,
    ];
    std::io::Write::write_all(&mut stream, &read).expect("write coil read");
    let n = std::io::Read::read(&mut stream, &mut buf).expect("read coil");
    assert!(n >= 10, "short response {n} {buf:?}");
    assert_eq!(buf[7], 0x01, "function {buf:?}");
    assert_eq!(buf[9], 0x01, "coil 0 changed: {buf:?}");
}

#[test]
fn raw_function_reads_the_same_holding_register() {
    let server = Server::start(&[]);
    let output = run_client(
        server.port,
        &[
            "raw",
            "--unit",
            "1",
            "--function",
            "3",
            "--data",
            "00,00,00,01",
        ],
    );
    expect_ok(&output);
    assert!(stdout(&output).contains("1234"), "{}", stdout(&output));
}

#[test]
fn every_read_area_address_form_and_decode() {
    let server = Server::start(&[]);
    let port = server.port;

    assert_client_ok(
        port,
        &[
            "read",
            "coil",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "2",
        ],
        "0        ON",
    );
    assert_client_ok(
        port,
        &[
            "read",
            "0xxxx",
            "--unit",
            "1",
            "--address",
            "00001",
            "--qty",
            "2",
        ],
        "1        OFF",
    );
    assert_client_ok(
        port,
        &[
            "read",
            "discrete-input",
            "--unit",
            "1",
            "--address",
            "10001",
            "--qty",
            "2",
        ],
        "0        OFF",
    );
    assert_client_ok(
        port,
        &[
            "read",
            "input-register",
            "--unit",
            "1",
            "--address",
            "30001",
        ],
        "0        42",
    );
    assert_client_ok(
        port,
        &[
            "read",
            "holding-register",
            "--unit",
            "1",
            "--address",
            "40001",
            "--qty",
            "2",
        ],
        "1        7",
    );
    assert_client_ok(
        port,
        &["read", "4xxxx", "--unit", "1", "--address", "0x0"],
        "0        1234",
    );

    assert_client_ok(
        port,
        &[
            "read",
            "coil",
            "--unit",
            "1",
            "--address",
            "0",
            "--notation",
            "modicon",
        ],
        "00001",
    );
    assert_client_ok(
        port,
        &[
            "read",
            "discrete",
            "--unit",
            "1",
            "--address",
            "0",
            "--notation",
            "modicon",
        ],
        "10001",
    );
    assert_client_ok(
        port,
        &[
            "read",
            "input",
            "--unit",
            "1",
            "--address",
            "0",
            "--notation",
            "modicon",
        ],
        "30001",
    );

    assert_client_ok(
        port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--decode",
            "hex",
        ],
        "0x04D2",
    );
    assert_client_ok(
        port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--decode",
            "bin",
        ],
        "0000_0100_1101_0010",
    );
    assert_client_ok(
        port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--decode",
            "i16",
        ],
        "1234",
    );
    assert_client_ok(
        port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--decode",
            "u16",
            "--swap-bytes",
        ],
        "53764",
    );
    assert_client_ok(
        port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "2",
            "--decode",
            "u32",
        ],
        "80871431",
    );
    assert_client_ok(
        port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "2",
            "--decode",
            "u32",
            "--order",
            "lsrf",
        ],
        "459986",
    );
    assert_client_ok(
        port,
        &[
            "read",
            "input",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "2",
            "--decode",
            "i32",
        ],
        "2752520",
    );
    assert_client_ok(
        port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "2",
            "--decode",
            "f32",
        ],
        "4.9370788e-36",
    );
    let ansi = client_ok(
        port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--decode",
            "ansi",
        ],
    );
    assert!(ansi.contains(".\u{d2}"), "{ansi}");
    let wide = client_ok(
        port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "2",
            "--decode",
            "u64",
        ],
    );
    assert!(wide.contains("needs 4 registers"), "{wide}");
}

#[test]
fn every_write_file_fifo_identity_and_diagnostic() {
    let server = Server::start(&["--num-holding", "4"]);
    let port = server.port;

    assert_client_ok(
        port,
        &[
            "write",
            "coil",
            "--unit",
            "1",
            "--address",
            "0",
            "--value",
            "0,1",
        ],
        "Wrote 2 coil",
    );
    assert_client_ok(
        port,
        &["read", "coil", "--unit", "1", "--address", "1"],
        "1        ON",
    );

    assert_client_ok(
        port,
        &[
            "write",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--value",
            "11,22",
        ],
        "Wrote 2 holding",
    );
    assert_client_ok(
        port,
        &["read", "holding", "--unit", "1", "--address", "1"],
        "1        22",
    );

    assert_client_ok(
        port,
        &[
            "write",
            "mask",
            "--unit",
            "1",
            "--address",
            "1",
            "--and",
            "0",
            "--or",
            "0x00FF",
        ],
        "Mask-wrote",
    );
    assert_client_ok(
        port,
        &["read", "holding", "--unit", "1", "--address", "1"],
        "1        255",
    );

    assert_client_ok(
        port,
        &[
            "read-write",
            "--unit",
            "1",
            "--read-address",
            "0",
            "--read-qty",
            "2",
            "--address",
            "0",
            "--value",
            "9,8",
            "--decode",
            "u16",
        ],
        "9",
    );
    assert_client_ok(
        port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "2",
        ],
        "0        9",
    );

    assert_client_ok(
        port,
        &["write", "file", "--unit", "1", "--group", "4:7:0x1234,2"],
        "File 4 record 7",
    );
    let file = client_ok(
        port,
        &[
            "read", "file", "--unit", "1", "--group", "4:7:2", "--decode", "u16",
        ],
    );
    assert!(file.contains("4660"), "{file}");
    assert!(file.contains("2"), "{file}");

    assert_client_ok(
        port,
        &[
            "write",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--value",
            "1",
        ],
        "Wrote holding",
    );
    let fifo = client_ok(port, &["read", "fifo", "--unit", "1", "--address", "0"]);
    assert!(fifo.contains("count 1"), "{fifo}");
    assert!(fifo.contains("1        8"), "{fifo}");

    assert_client_ok(
        port,
        &[
            "write",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--value",
            "1,2,3,4",
        ],
        "Wrote 4 holding",
    );
    assert_client_ok(
        port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "4",
            "--decode",
            "u64",
        ],
        "281483566841860",
    );
    assert_client_ok(
        port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "4",
            "--decode",
            "i64",
        ],
        "281483566841860",
    );
    assert_client_ok(
        port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "4",
            "--decode",
            "f64",
        ],
        "1.390713602454213e-309",
    );

    let status = client_ok(port, &["read", "exception-status", "--unit", "1"]);
    assert!(status.contains("coil 0: OFF"), "{status}");
    assert!(status.contains("coil 1: ON"), "{status}");

    let counter = client_ok(port, &["read", "event-counter", "--unit", "1"]);
    assert!(counter.contains("ready"), "{counter}");
    assert!(counter.contains("Event count:"), "{counter}");

    let log = client_ok(port, &["read", "event-log", "--unit", "1"]);
    assert!(log.contains("receive"), "{log}");
    assert!(log.contains("send"), "{log}");

    let identity = client_ok(port, &["read", "server-id", "--unit", "1"]);
    assert!(identity.contains("Server ID: 1"), "{identity}");
    assert!(identity.contains("ON"), "{identity}");
    assert!(identity.contains("mb-rs"), "{identity}");

    let basic = client_ok(
        port,
        &["read", "device-id", "--unit", "1", "--code", "basic"],
    );
    assert!(basic.contains("VendorName"), "{basic}");
    assert!(basic.contains("mb-rs"), "{basic}");
    assert!(basic.contains("0x82"), "{basic}");
    let regular = client_ok(
        port,
        &["read", "device-id", "--unit", "1", "--code", "regular"],
    );
    assert!(regular.contains("VendorUrl"), "{regular}");
    let extended = client_ok(
        port,
        &["read", "device-id", "--unit", "1", "--code", "extended"],
    );
    assert!(extended.contains("0x82"), "{extended}");
    assert!(extended.contains("ModelName"), "{extended}");
    let specific = client_ok(
        port,
        &[
            "read",
            "device-id",
            "--unit",
            "1",
            "--code",
            "specific",
            "--object",
            "1",
        ],
    );
    assert!(specific.contains("ProductCode"), "{specific}");
    assert_client_err(
        port,
        &[
            "read",
            "device-id",
            "--unit",
            "1",
            "--code",
            "specific",
            "--object",
            "99",
        ],
        "IllegalDataAddress",
    );

    assert_client_ok(
        port,
        &[
            "diagnostics",
            "--unit",
            "1",
            "--sub",
            "return-query",
            "--data",
            "0x1234",
        ],
        "0x1234",
    );
    assert_client_ok(
        port,
        &["diagnostics", "--unit", "1", "--sub", "echo", "--data", "7"],
        "return query data",
    );
    assert_client_ok(
        port,
        &[
            "diagnostics",
            "--unit",
            "1",
            "--sub",
            "diagnostic-register",
            "--data",
            "0",
        ],
        "0x0000",
    );
    assert_client_ok(
        port,
        &[
            "diagnostics",
            "--unit",
            "1",
            "--sub",
            "ascii-delimiter",
            "--data",
            "0x0A00",
        ],
        "0x0A00",
    );
    for sub in [
        "clear-counters",
        "bus-messages",
        "bus-comm-errors",
        "bus-exceptions",
        "server-messages",
        "server-no-response",
        "server-nak",
        "server-busy",
        "bus-overrun",
        "clear-overrun",
        "restart",
    ] {
        assert_client_ok(
            port,
            &["diagnostics", "--unit", "1", "--sub", sub],
            "Diagnostics",
        );
    }

    let silent = run_client(
        port,
        &[
            "diagnostics",
            "--unit",
            "1",
            "--sub",
            "listen-only",
            "--response-timeout",
            "1",
        ],
    );
    expect_no_response(&silent);
    let hidden = run_client(
        port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--response-timeout",
            "1",
        ],
    );
    expect_no_response(&hidden);
    assert_client_ok(
        port,
        &[
            "diagnostics",
            "--unit",
            "1",
            "--sub",
            "restart",
            "--data",
            "0xFF00",
        ],
        "restart communications",
    );
    assert_client_ok(
        port,
        &["read", "holding", "--unit", "1", "--address", "0"],
        "0        1",
    );

    assert_client_err(
        port,
        &["raw", "--unit", "1", "--function", "65"],
        "IllegalFunction",
    );
    assert_client_err(
        port,
        &[
            "raw",
            "--unit",
            "1",
            "--function",
            "3",
            "--data",
            "00,00,00,00",
        ],
        "IllegalDataValue",
    );
    assert_client_err(
        port,
        &[
            "write",
            "discrete",
            "--unit",
            "1",
            "--address",
            "0",
            "--value",
            "1",
        ],
        "read-only",
    );
    assert_client_err(
        port,
        &[
            "write",
            "input",
            "--unit",
            "1",
            "--address",
            "0",
            "--value",
            "1",
        ],
        "read-only",
    );
    assert_client_err(
        port,
        &[
            "read",
            "holding",
            "--unit",
            "1",
            "--address",
            "0",
            "--qty",
            "0",
        ],
        "1-125",
    );
}

#[test]
fn completions_survive_a_closed_pipe() {
    for (bin, args) in [
        (
            env!("CARGO_BIN_EXE_mb_client"),
            &["completions", "bash"][..],
        ),
        (env!("CARGO_BIN_EXE_mb_server"), &["completions", "zsh"][..]),
    ] {
        let mut child = Command::new(bin)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn completions");
        let mut stdout = child.stdout.take().expect("stdout");
        let mut sample = [0u8; 64];
        let _ = std::io::Read::read(&mut stdout, &mut sample);
        drop(stdout);
        let status = child.wait().expect("wait");
        let mut err = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut stderr, &mut err);
        }
        assert!(status.success(), "{bin} {args:?} failed: {err}");
        assert!(!err.contains("panicked"), "{bin} panicked:\n{err}");
    }
}

fn usage_text(args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_mb_client"))
        .args(args)
        .output()
        .expect("spawn mb_client");
    assert!(
        !output.status.success(),
        "{args:?} was accepted\n{}",
        String::from_utf8_lossy(&output.stdout)
    );
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    )
}

#[test]
fn validation_errors_name_the_limit_before_connecting() {
    let cases: &[(&[&str], &str)] = &[
        (&["read", "holding", "--qty", "0"], "1-125"),
        (&["read", "holding", "--qty", "-1"], "1-125"),
        (&["read", "coil", "--qty", "2001"], "1-2000"),
        (
            &["read", "holding", "--address", "30001"],
            "an input register",
        ),
        (&["read", "holding", "--address", "465537"], "1-65536"),
        (&["read", "holding", "--address", "-1"], "0-65535"),
        (
            &["write", "holding", "--address", "0", "--value", "0xGG"],
            "hexadecimal value",
        ),
        (&["diagnostics", "--sub", "nope"], "sub-function"),
        (&["read", "file", "--group", "0:0:1"], "1-65535"),
        (&["read", "file", "--group", "1:10000:1"], "0x270F"),
        (&["read", "holding", "--interval", "-1"], "milliseconds"),
        (&["read", "holding", "--unit", "-1"], "0-255"),
        (&["read", "holding", "--unit", "256"], "0-255"),
        (
            &["write", "discrete", "--address", "0", "--value", "1"],
            "read-only",
        ),
        (
            &["write", "input", "--address", "0", "--value", "1"],
            "read-only",
        ),
        (
            &[
                "read",
                "holding",
                "--ip",
                "127.0.0.1",
                "--address",
                "0",
                "--order",
                "lsrf",
                "--response-timeout",
                "1",
            ],
            "--order lsrf requires --decode",
        ),
        (
            &[
                "read",
                "holding",
                "--ip",
                "127.0.0.1",
                "--address",
                "0",
                "--swap-bytes",
                "--response-timeout",
                "1",
            ],
            "--swap-bytes requires --decode",
        ),
        (
            &["--ip", "127.0.0.1", "read", "holding", "--address", "0"],
            "after the command",
        ),
    ];
    for (args, needle) in cases {
        let text = usage_text(args);
        assert!(
            text.contains(needle),
            "expected {needle} in:\n{text}\nargs: {args:?}"
        );
        assert!(
            !text.contains("Connection refused"),
            "validation opened a connection for {args:?}:\n{text}"
        );
    }
}

/// `mb_client` and `mb_server` on two pseudo-terminals joined by a relay.
#[cfg(unix)]
mod serial {
    use super::*;
    use serialport::{SerialPort, TTYPort};
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, BorrowedFd};

    struct Line {
        server: Child,
        client_path: String,
        // The kernel removes a pseudo-terminal when its last handle closes.
        _ends: [TTYPort; 2],
    }

    impl Drop for Line {
        fn drop(&mut self) {
            let _ = self.server.kill();
            let _ = self.server.wait();
        }
    }

    fn relay(mut from: TTYPort, mut to: TTYPort) {
        std::thread::spawn(move || {
            let mut chunk = [0u8; 256];
            loop {
                match from.read(&mut chunk) {
                    Ok(size) if to.write_all(&chunk[..size]).is_ok() => {}
                    Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {}
                    _ => return,
                }
            }
        });
    }

    impl Line {
        fn start() -> Self {
            Self::with(&[])
        }

        fn with(server_args: &[&str]) -> Self {
            let (mut near, client_end) = TTYPort::pair().expect("client pseudo-terminal");
            let (mut far, server_end) = TTYPort::pair().expect("server pseudo-terminal");
            for port in [&mut near, &mut far] {
                port.set_timeout(Duration::from_millis(50)).unwrap();
            }
            relay(
                near.try_clone_native().unwrap(),
                far.try_clone_native().unwrap(),
            );
            relay(far, near);
            let mut server = Command::new(env!("CARGO_BIN_EXE_mb_server"))
                .args(["--device", &server_end.name().unwrap()])
                .args(server_args)
                .stdout(Stdio::piped())
                .spawn()
                .expect("spawn mb_server");
            let mut lines = BufReader::new(server.stdout.take().unwrap()).lines();
            assert!(
                lines.any(|line| line.is_ok_and(|line| line.contains("listening"))),
                "mb_server did not open the serial line"
            );
            Self {
                server,
                client_path: client_end.name().unwrap(),
                _ends: [client_end, server_end],
            }
        }

        fn client(&self, args: &[&str]) -> Output {
            Command::new(env!("CARGO_BIN_EXE_mb_client"))
                .args(args)
                .args(["--device", &self.client_path])
                .output()
                .expect("spawn mb_client")
        }
    }

    #[test]
    fn every_public_function_works_over_rtu() {
        let line = Line::start();
        check_every_public_function(|args| line.client(args));
    }

    #[test]
    fn a_longer_frame_gap_delays_the_reply() {
        let line = Line::with(&["--frame-gap-us", "300000"]);
        let started = Instant::now();
        let read = ["read", "holding", "--address", "0", "--unit", "1"];
        expect_ok(&line.client(&read));
        assert!(started.elapsed() >= Duration::from_millis(300));
        expect_server_rejects(&["--frame-gap-us", "5000"], "--device");
        expect_server_rejects(
            &["--device", "/dev/null", "--frame-gap-us", "99"],
            "100..=1000000",
        );
    }

    #[test]
    fn every_public_function_works_over_ascii() {
        let line = Line::with(&["--ascii"]);
        check_every_public_function(|args| line.client(&[args, &["--ascii"]].concat()));

        let write = [
            "write",
            "holding",
            "--address",
            "0",
            "--value",
            "77",
            "--ascii",
            "--unit",
        ];
        let text = expect_ok(&line.client(&[&write[..], &["0"]].concat()));
        assert!(text.contains("not confirmed"), "{text}");

        let ascii = [
            "--unit",
            "1",
            "--ascii",
            "--response-timeout",
            "1",
            "--retries",
            "0",
        ];
        let change = [
            "diagnostics",
            "--sub",
            "ascii-delimiter",
            "--data",
            "0x2100",
        ];
        expect_ok(&line.client(&[&change[..], &ascii].concat()));
        let read = ["read", "holding", "--address", "0", "-v"];
        expect_no_response(&line.client(&[&read[..], &ascii].concat()));
        let bang = ["--ascii-delimiter", "0x21"];
        let output = line.client(&[&read[..], &ascii, &bang].concat());
        assert!(expect_ok(&output).contains("0        77"));
        let frame = "tx 3A 30 31 30 33 30 30 30 30 30 30 30 31 46 42 0D 21";
        assert!(stderr(&output).contains(frame), "{output:?}");
    }

    #[test]
    fn ascii_needs_a_serial_line() {
        expect_server_rejects(&["--ascii"], "--device");
        expect_server_rejects(
            &["--device", "/dev/null", "--ascii", "--frame-gap-us", "5000"],
            "cannot be used with",
        );
    }

    #[test]
    fn a_script_runs_over_rtu_with_a_broadcast() {
        let line = Line::start();
        let path = script_file(
            "script-rtu",
            "Broadcast,0,6,1,1,77,R\nStored,1,3,1,1,77,T\nOther,9,3,1,1,0,R\nAgain,1,3,1,1,77,T\n",
        );
        let text = expect_ok(&line.client(&["script", path.to_str().unwrap()]));
        assert!(text.ends_with("4 passed, 0 failed, 0 skipped\n"), "{text}");
        std::fs::write(&path, "Reserved,250,3,1,1,0,D\n").unwrap();
        let output = line.client(&["script", path.to_str().unwrap()]);
        assert!(stderr(&output).contains("line 1"), "{output:?}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_failed_serial_port_ends_the_server_and_keeps_its_writes() {
        let (pair_master, slave) = TTYPort::pair().expect("pseudo-terminal");
        // The server would inherit the original master and keep the line open. A std copy is
        // closed when a child process starts.
        let master = unsafe { BorrowedFd::borrow_raw(pair_master.as_raw_fd()) };
        let mut master = File::from(master.try_clone_to_owned().unwrap());
        drop(pair_master);
        let csv = std::env::temp_dir().join(format!("mb-rs-unplug-{}.csv", std::process::id()));
        std::fs::write(&csv, SNAPSHOT).unwrap();
        let mut server = Command::new(env!("CARGO_BIN_EXE_mb_server"))
            .args(["--device", &slave.name().unwrap()])
            .args(["--csv", csv.to_str().unwrap()])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn mb_server");
        let mut lines = BufReader::new(server.stdout.take().unwrap()).lines();
        assert!(lines.any(|line| line.is_ok_and(|line| line.contains("listening"))));

        // FC 06 writes 7 to register 2, and the reply is an echo.
        let write = [0x01, 0x06, 0x00, 0x02, 0x00, 0x07, 0x69, 0xC8];
        let mut echo = [0u8; 8];
        master.write_all(&write).unwrap();
        master.read_exact(&mut echo).unwrap();
        assert_eq!(echo, write);
        drop((master, slave));

        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = server.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                let _ = server.kill();
                panic!("mb_server kept running after its serial port failed");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(!status.success());
        let saved = std::fs::read_to_string(&csv).unwrap();
        let _ = std::fs::remove_file(&csv);
        assert!(saved.contains("holding,2,7\n"));
    }

    #[test]
    fn a_broadcast_write_succeeds_and_a_broadcast_read_is_refused() {
        let line = Line::start();
        let write = [
            "write",
            "holding",
            "--address",
            "0",
            "--value",
            "77",
            "--unit",
            "0",
        ];
        let text = expect_ok(&line.client(&write));
        assert!(text.contains("not confirmed"), "{text}");
        let read = expect_ok(&line.client(&["read", "holding", "--address", "0", "--unit", "1"]));
        assert!(read.contains("0        77"), "{read}");

        let refused = line.client(&["read", "holding", "--address", "0", "--unit", "0"]);
        assert!(stderr(&refused).contains("writes only"), "{refused:?}");
        let missing = line.client(&["read", "holding", "--address", "0"]);
        assert!(stderr(&missing).contains("requires --unit"), "{missing:?}");
    }
}
