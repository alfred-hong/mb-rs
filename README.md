# mb-rs

Modbus TCP, UDP, RTU, and ASCII client (`mb_client`) and memory server (`mb_server`), built on [tokio-modbus](https://github.com/slowtec/tokio-modbus).

- Repository: https://github.com/alfred-hong/mb-rs
- Chinese documentation: [README-zh.md](README-zh.md)
- Modbus specifications: [www.modbus.org](https://www.modbus.org) / [specification index](https://www.modbus.org/modbus-specifications)

## Installation

Requires Rust 1.100.1 or newer.

```bash
# Install directly from GitHub
cargo install --git https://github.com/alfred-hong/mb-rs --locked
```

From a local checkout:

```bash
# Clone the repository and install both binaries locally
git clone https://github.com/alfred-hong/mb-rs
cd mb-rs
cargo install --path .
```

Shell completions (`bash`, `zsh`, `fish`, `powershell`, `elvish`):

```bash
# Generate bash completion script for mb_client
mb_client completions bash
# Generate bash completion script for mb_server
mb_server completions bash
```

## Addresses and Data Areas

- **Device address**: `--unit` (aliases: `--slave_id`, `--unit_id`, `--device_address`).
  - **TCP / UDP**: client defaults to `255` (accepts `0-255`; `0` and `255` address the device itself, `1-247` reach devices behind a gateway). Server defaults to `1` (accepts `1-247`, repeatable) and always answers `0` and `255`.
  - **Serial (RTU / ASCII)**: client requires `--unit` (`1-247`, or `0` to broadcast a write). Server defaults to `1` (accepts `1-247`, repeatable) and handles broadcasts to `0` without replying.
- **Register / coil address**: `--address` (alias: `--register_address`). Accepts:
  - Decimal PDU address starting at `0` (e.g. `0`, `40000` is PDU 40000).
  - Hexadecimal PDU address (e.g. `0x64`, `0X00FF`).
  - 5- or 6-digit Modicon reference (`00001`-`09999`, `400001`-`465536`; PDU = offset - 1). A prefix from another area is rejected.
- `--value`, `--and`, `--or`, and `--data` accept decimal or `0x` hex words (`0-65535`). Quantities are decimal.

| Area | Aliases | Access | Modicon Prefix |
| --- | --- | --- | --- |
| `coil` | `discrete-output`, `0xxxx` | read/write bits | `0XXXX` |
| `discrete` | `discrete-input`, `1xxxx` | read-only bits | `1XXXX` |
| `input` | `input-register`, `3xxxx` | read-only 16-bit words | `3XXXX` |
| `holding` | `holding-register`, `4xxxx` | read/write 16-bit words | `4XXXX` |

## Client (`mb_client`)

Connection and common flags follow the subcommand (`read`, `write`, `read-write`, `diagnostics`, `raw`, `script`). `--ip` and `--device` are mutually exclusive and one is required.

### Common Options

| Flag | Default | Description |
| --- | --- | --- |
| `--ip <ADDR>` | — | TCP or UDP server IP address |
| `--port <PORT>` | `502` | TCP or UDP port |
| `--udp` | off | Send each request as a UDP datagram (TCP frame format). Requires `--ip` |
| `--device <PATH>` | — | Serial device path (e.g. `/dev/ttyUSB0`, `COM1`) |
| `--baud <RATE>` | `19200` | Serial baud rate |
| `--parity <MODE>` | `even` | Serial parity: `none`, `even`, `odd` |
| `--stop-bits <N>` | `1` / `2` | Stop bits (`1` or `2`). Defaults to `1` with parity, `2` with `--parity none` |
| `--data-bits <N>` | `8` / `7` | Data bits (`5`, `6`, `7`, `8`). Defaults to `8` for RTU (required) and `7` for ASCII |
| `--ascii` | off | Use Modbus ASCII instead of RTU. Requires `--device` |
| `--ascii-delimiter <BYTE>` | `10` (LF) | Byte after CR ending an ASCII frame (decimal or `0x`). Requires `--ascii` |
| `--flow-control <MODE>` | `none` | Serial handshake: `none`, `hardware` (RTS/CTS), `software` (XON/XOFF) |
| `--unit`, `--slave_id`, `--unit_id`, `--device_address <ID>` | `255` (TCP/UDP) | Device address (station ID). Required with `--device` |
| `--response-timeout <SEC>` | `5` | Timeout for connecting and for each response |
| `--retries <COUNT>` | `2` | Extra attempts after a timeout or broken connection (`0` = no retry) |
| `--notation <MODE>` | `pdu` | Address column: `pdu`, `hex` (`0x0064`), or `modicon` (`40001`, 6 digits past 9999) |
| `--verbose`, `-v` | off | Print transmitted (`tx`) and received (`rx`) frames in hex; add hex column to raw tables |

### `read`

```bash
# General read syntax
mb_client read <SUBCOMMAND> [options] [common options]
```

| Subcommand | Options | Description |
| --- | --- | --- |
| `coil` | `--address` / `--register_address <ADDR>`, `--qty <1-2000>` (default `1`), `--save-values <FILE>` | Read coils (FC 01) |
| `discrete` | `--address` / `--register_address <ADDR>`, `--qty <1-2000>` (default `1`) | Read discrete inputs (FC 02) |
| `holding` | `--address` / `--register_address <ADDR>`, `--qty <1-125>` (default `1`), `--save-values <FILE>`, decode options | Read holding registers (FC 03) |
| `input` | `--address` / `--register_address <ADDR>`, `--qty <1-125>` (default `1`), decode options | Read input registers (FC 04) |
| `exception-status` | — | Read exception status (FC 07) |
| `event-counter` | — | Read communication event counter (FC 11) |
| `event-log` | — | Read communication event log (FC 12) |
| `server-id` | — | Report server ID (FC 17) |
| `fifo` | `--address` / `--register_address <ADDR>`, decode options | Read FIFO queue (FC 24, max 31 values, non-destructive) |
| `file` | `--group <FILE:REC:LEN>` (repeatable), decode options | Read file records (FC 20, file `1-65535`, record `0-9999`) |
| `device-id` | `--code <basic\|regular\|extended\|specific>` (default `basic`), `--object <0-255>` (default `0`) | Read device identification (FC 43/14) |

**Polling & logging options** (supported by all `read` subcommands):

| Flag | Default | Description |
| --- | --- | --- |
| `--timeout <SEC>` | once | Repeat reads for `<SEC>` seconds; `0` or negative repeats until interrupted. Redraws in place on a TTY and prints `requests=N valid=M` |
| `--interval <MS>` | `1000` | Milliseconds between sample starts (`0` = immediate) |
| `--log <FILE>` | — | Append one line per sample with UTC timestamp `YYYY-MM-DDTHH:MM:SSZ` |

```bash
# Read 4 holding registers from Modicon 40001 on unit 1 and decode as f32
mb_client read holding --ip 127.0.0.1 --unit 1 --address 40001 --qty 4 --decode f32
# Poll 10 holding registers for 10 seconds every 500 ms and log to scan.log
mb_client read holding --ip 127.0.0.1 --unit 1 --address 0 --qty 10 --timeout 10 --interval 500 --log scan.log
# Read 8 coils over Modbus ASCII on /dev/ttyUSB0 from unit 1
mb_client read coil --device /dev/ttyUSB0 --ascii --unit 1 --address 0 --qty 8
# Read two file record groups (file 4 record 1 len 2, and file 3 record 9 len 2)
mb_client read file --ip 127.0.0.1 --unit 1 --group 4:1:2 --group 3:9:2
# Read regular device identification objects (0x00-0x06)
mb_client read device-id --ip 127.0.0.1 --unit 1 --code regular
```

### `write`

```bash
# General write syntax
mb_client write <SUBCOMMAND> [options] [common options]
```

| Subcommand | Options | Description |
| --- | --- | --- |
| `coil` | `--address` / `--register_address <ADDR>`, `--value <V,...>` or `--value-file <FILE>`, `--multiple` | Write 1 coil (FC 05) or 2–1968 coils (FC 15). `0` = OFF, non-zero = ON. `--multiple` forces FC 15 |
| `holding` | `--address` / `--register_address <ADDR>`, `--value <V,...>` or `--value-file <FILE>`, encode options, `--multiple` | Write 1 register (FC 06) or 2–123 registers (FC 16). `--multiple` forces FC 16 |
| `mask` | `--address` / `--register_address <ADDR>`, `--and <MASK>`, `--or <MASK>` | Mask write holding register (FC 22): `(current AND and) OR (or AND NOT and)` |
| `file` | `--group <FILE:REC:V1,V2,...>` (repeatable) | Write file records (FC 21, file `1-65535`, record `0-9999`) |

`write discrete` and `write input` are rejected before connecting. Lists starting with a negative number must use `=`: `--value=-1,-2`.

`--value-file` reads values separated by commas, whitespace, or newlines (`#` starts a comment). `--save-values` writes raw words (or `0`/`1` for coils) in the same format; write them back without `--encode`.

On a serial line, device address `0` broadcasts writes (FC 05, 06, 15, 16, 21, 22), waits the turnaround delay (200 ms + 256-char transmission time), and exits `0` without expecting a reply.

```bash
# Write 4 coils starting at address 0
mb_client write coil --ip 127.0.0.1 --address 0 --value 1,0,1,1
# Encode two f32 floats and write them to holding registers starting at address 0
mb_client write holding --ip 127.0.0.1 --address 0 --encode f32 --value 1.5,2.25
# Write holding register values loaded from a file
mb_client write holding --ip 127.0.0.1 --address 0 --value-file registers.txt
# Mask-write holding register 4 on unit 1 with AND 0x00F2 and OR 0x0025
mb_client write mask --ip 127.0.0.1 --unit 1 --address 4 --and 0x00F2 --or 0x0025
```

### `read-write` (FC 23)

Writes holding registers first, then reads holding registers in one request.

```bash
# Write registers 0-1 and then read 2 registers from address 0, decoded as i32
mb_client read-write --ip 127.0.0.1 --unit 1 --read-address 0 --read-qty 2 --address 0 --value 9,8 --decode i32
```

- `--read-address` (alias `--read_register_address`): first register to read. `--read-qty`: `1-125` (default `1`).
- `--address` (alias `--register_address`): first register to write. `--value`: `1-121` registers (after encoding).
- `--order` and `--swap-bytes` apply to both written and read values.

### Decode and Encode Options

- `--decode <FORMAT>` (repeatable): applies to `read holding`, `read input`, `read fifo`, `read file`, and `read-write`. Replaces the raw decimal table.
- `--encode <FORMAT>`: applies to `write holding` and `read-write`.
- `--order <msrf|lsrf>` (default `msrf`): register order for 32-bit / 64-bit values (`msrf` = most significant register first, `lsrf` = least significant register first).
- `--swap-bytes`: swap the two bytes inside every 16-bit register. `--swap-bytes` and `--order lsrf` require `--decode` or `--encode`.

| Format | Decode | Encode | Registers | Notes |
| --- | --- | --- | --- | --- |
| `bin` | yes | yes | 1 | 1–16 binary digits (encode allows `0b` and `_`) |
| `hex` | yes | — | 1 | 16-bit hexadecimal |
| `ansi` | yes | — | 1 | 2 Latin-1 chars, high byte first; non-printable shown as `.` |
| `u16` / `i16` | yes | yes | 1 | Unsigned (dec or `0x`) / signed 16-bit integer |
| `u32` / `i32` | yes | yes | 2 | Unsigned (dec or `0x`) / signed 32-bit integer |
| `u64` / `i64` | yes | yes | 4 | Unsigned (dec or `0x`) / signed 64-bit integer |
| `f32` / `f64` | yes | yes | 2 / 4 | IEEE 754 float (encode accepts `nan`, `inf`, `-inf`) |

### `diagnostics` (FC 08)

```bash
# Echo 0x1234 back from unit 1
mb_client diagnostics --ip 127.0.0.1 --unit 1 --sub return-query --data 0x1234
```

`--data` defaults to `0`. Sub-functions:

| `--sub` | Code | `--sub` | Code |
| --- | --- | --- | --- |
| `return-query`, `echo` | `0` | `bus-comm-errors` | `12` (`0x0C`) |
| `restart` | `1` | `bus-exceptions` | `13` (`0x0D`) |
| `diagnostic-register` | `2` | `server-messages` | `14` (`0x0E`) |
| `ascii-delimiter` | `3` | `server-no-response` | `15` (`0x0F`) |
| `listen-only` | `4` | `server-nak` | `16` (`0x10`) |
| `clear-counters` | `10` (`0x0A`) | `server-busy` | `17` (`0x11`) |
| `bus-messages` | `11` (`0x0B`) | `bus-overrun` / `clear-overrun` | `18` (`0x12`) / `20` (`0x14`) |

Notes: `restart` accepts `0x0000` (clear counters) or `0xFF00` (also clear event log); `ascii-delimiter` puts the new delimiter in the high byte (e.g. `0x2100` for `!`, then pass `--ascii-delimiter 0x21` on later commands); `listen-only` produces no reply and is exited with `restart`.

### `raw`

Send one function code (`1-127`, decimal or `0x`) with hex payload bytes separated by commas or spaces:

```bash
# Send raw FC 03 to read 1 holding register starting at 0x0000 from unit 1
mb_client raw --ip 127.0.0.1 --unit 1 --function 3 --data 00,00,00,01
```

`--data` bypasses `--qty` limits so exception responses can be tested. For `--function 5`, the value word must be `FF,00` or `00,00`.

### `script`

Run a [ModScan32](https://advdownload.advantech.com/productfile/Downloadfile2/1-1I7CBWZ/Modscan32-Man.pdf) 7-field CSV test script:

```bash
# Run test.csv twice over TCP and append timestamped results to script.log
mb_client script test.csv --repeat 2 --log script.log --ip 127.0.0.1
```

- `--repeat <COUNT>`: number of runs (default `1`; `0` repeats until interrupted).
- `--log <FILE>`: append timestamped results.
- Format: `NAME,NODE,FUNCTION,ADDRESS,LENGTH,DATA,CONTROL` (`//` comments, `end` stops the script).
  - `NODE`: station `0-255` (`--unit` is not used). `FUNCTION`: `1-6`, `15`, `16`. `ADDRESS`: 1-based (`1-65536`, PDU = address - 1).
  - Control codes: `T` or empty (normal + data match), `D` (normal + length match), `1`/`2`/`3`/`4` (expected exception), `R` (expect timeout, sent once), `\` (continue DATA on next line), `C` (bad CRC: never sent, reported as `SKIP`).
  - Exits `1` if any line reports `FAIL`.

### Retries and Reply Checks

- `--retries` retries timeouts, broken connections, and mismatched replies; Modbus exceptions and serial broadcasts are never retried.
- Replies with a mismatched transaction ID, protocol ID, station ID, or bad CRC/LRC are ignored until `--response-timeout`. Replies with a mismatched quantity, address, or echoed value fail the attempt.

## Server (`mb_server`)

With no arguments, `mb_server` listens on TCP `0.0.0.0:502` and serves device address `1`.

```bash
# Start TCP server on 0.0.0.0:502 serving unit 1
mb_server
# Serve units 1 and 2 on TCP port 5020 with request logging
mb_server --port 5020 --unit 1 --unit 2 --verbose
# Start Modbus UDP server on port 5020
mb_server --udp --port 5020
# Serve RTU frames over TCP port 5020
mb_server --rtu-over-tcp --port 5020
# Start Modbus ASCII server on /dev/ttyUSB0 serving unit 1
mb_server --device /dev/ttyUSB0 --ascii --unit 1
# Load CSV snapshot, add 50 ms reply delay, and force exception 02 on FC 06
mb_server --csv map.csv --delay-ms 50 --exception-function 6 --exception-code 2
```

### Server Options

| Flag | Default | Description |
| --- | --- | --- |
| `--ip <ADDR>` | `0.0.0.0` | TCP or UDP bind address. Conflicts with `--device` |
| `--port <PORT>` | `502` | TCP or UDP listen port |
| `--udp` | off | Serve Modbus UDP. Conflicts with `--device`, `--rtu-over-tcp`, `--idle-timeout` |
| `--rtu-over-tcp` | off | Serve RTU frames over TCP. Conflicts with `--device`, `--udp` |
| `--device <PATH>` | — | Serve serial RTU (or ASCII with `--ascii`). Conflicts with `--ip`, `--udp`, `--rtu-over-tcp`, `--idle-timeout` |
| `--baud <RATE>` | `19200` | Serial baud rate |
| `--parity <MODE>` | `even` | Serial parity: `none`, `even`, `odd` |
| `--stop-bits <N>` | `1` / `2` | Stop bits (`1` with parity, `2` with `--parity none`) |
| `--data-bits <N>` | `8` / `7` | Data bits (`8` for RTU, `7` for ASCII) |
| `--ascii` | off | Use Modbus ASCII on the serial line. Requires `--device`, conflicts with `--frame-gap-us` |
| `--flow-control <MODE>` | `none` | Serial handshake: `none`, `hardware`, `software` |
| `--frame-gap-us <US>` | 3.5 chars | RTU end-of-frame silence in microseconds (`100-1000000`; default 1750 above 19200 baud). Requires `--device` |
| `--unit`, `--slave_id`, `--unit_id`, `--device_address <ID>` | `1` | Served device address (`1-247`), repeatable. All stations share one memory image |
| `--timeout <SEC>` | `5` | Seconds to wait when opening the serial port |
| `--idle-timeout <SEC>` | `0` | Close idle TCP connections after `<SEC>` seconds (`0` = keep open) |
| `--num-coils <N>` | `10000` | Number of coils (`0-65535`), initialized to random `0`/`1` |
| `--num-discrete <N>` | `10000` | Number of discrete inputs (`0-65535`), initialized to `0` (OFF) |
| `--num-holding <N>` | `10000` | Number of holding registers (`0-65535`), initialized to random `0-65535` |
| `--num-input <N>` | `10000` | Number of input registers (`0-65535`), initialized to random `0-65535` |
| `--csv <FILE>` | — | Load initial `coil`/`holding`/`input` values and save snapshot on clean exit or serial failure |
| `--delay-ms <MS>` | — | Wait `<MS>` ms after applying a normal request and before replying |
| `--exception-function <FC>` | — | Return `--exception-code` for this function code without modifying memory |
| `--exception-code <2\|3\|4>` | — | Exception code paired with `--exception-function` (`2`, `3`, or `4`) |
| `--silence-writes` | off | Accept write requests without storing them or replying |
| `--verbose`, `-v` | off | Log each request (`station`, `fc`, `addr`, `qty`, `result`, peer) |

### CSV Snapshot

`--csv <FILE>` loads rows with header `area,address,value` (`area` is `coil`, `holding`, or `input`; `address` uses the same forms as `--address`; values are decimal `0-65535` for registers, `0` or `1` for coils; last row wins). Addresses outside `--num-*` are rejected. On clean exit (including Ctrl+C) or serial-port failure during serving, the file is rewritten with all addresses in those three areas.

[`examples/server-map.csv`](examples/server-map.csv) is a sample snapshot, and [`examples/modscan-test.csv`](examples/modscan-test.csv) is a test script that passes against it. Work on a copy of the snapshot, because the server rewrites its file.

```bash
# Copy the sample snapshot so the original stays unchanged
cp examples/server-map.csv map.csv
# Serve the copy on TCP port 5020
mb_server --ip 127.0.0.1 --port 5020 --csv map.csv
# In another terminal, run the sample test script against that server
mb_client script examples/modscan-test.csv --ip 127.0.0.1 --port 5020 --response-timeout 1
```

## Supported Functions and Known Limits

Both commands implement all public function codes in MODBUS Application Protocol V1.1b3 except FC 43/13, over TCP, UDP, RTU, ASCII, and RTU over TCP.

| FC | Operation | Limit / Notes |
| --- | --- | --- |
| 01 / 02 | Read coils / discrete inputs | 1–2000 |
| 03 / 04 | Read holding / input registers | 1–125 |
| 05 / 15 | Write single / multiple coils | 1 / 2–1968 |
| 06 / 16 | Write single / multiple holding registers | 1 / 2–123 |
| 07 | Read exception status | First 8 coils |
| 08 | Diagnostics | Sub-functions listed above |
| 11 / 12 | Event counter / event log | Retains 64 newest events |
| 17 | Report server ID | Station, run status, `mb-rs` |
| 20 / 21 | Read / write file record | File `1-65535`, record `0-9999`, ref type `6` |
| 22 | Mask write register | One holding register |
| 23 | Read/write multiple registers | Write 1–121, read 1–125 |
| 24 | Read FIFO queue | Max 31 values, non-destructive |
| 43 / 14 | Read device identification | Conformity `0x82`: `0x00` `mb-rs`, `0x01` `mb`, `0x02` version, `0x03` repo URL, `0x04` `mb-rs`, `0x05` `memory-server`, `0x06` empty |
| 43 / 13 | CANopen general reference | Not implemented (returns exception `01`) |

**Known limits:**

- **RS-485 RTS direction control** is not yet implemented (tracked in [issue #7](https://github.com/alfred-hong/mb-rs/issues/7)).
- **Software flow control** (`--flow-control software`) strips bytes `0x11` and `0x13` and will corrupt binary RTU frames that contain them (such as FC 17). Hardware flow control has not been tested on real hardware.
- **Serial timing**: serial tests run on pseudo-terminals without real baud rate or parity; inter-character 1.5-char gaps are not enforced.
- **Serial-only functions on TCP**: FC 07, 08, 11, 12, and 17 are also answered on TCP/UDP.
- **Diagnostics & exceptions**: NAK, busy, and overrun counters stay `0`; exception codes `05`, `06`, `08`, `0A`, and `0B` are not produced.

## License

MIT. See [LICENSE](LICENSE).

## Origin

- **Upstream:** https://github.com/wkrettek/mb-cli
- **Thanks:** Warren Krettek, for the original `mb-cli` client, memory server, and the work this repository continues.
