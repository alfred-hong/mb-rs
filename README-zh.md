# mb-rs

Modbus TCP、UDP、RTU 与 ASCII 客户端（`mb_client`）和内存服务器（`mb_server`），基于 [tokio-modbus](https://github.com/slowtec/tokio-modbus)。

- 仓库：https://github.com/alfred-hong/mb-rs
- 英文文档：[README.md](README.md)
- Modbus 规范：[www.modbus.org](https://www.modbus.org) / [specification index](https://www.modbus.org/modbus-specifications)

## 安装

需要 Rust 1.100.1 或更新版本。

```bash
# 直接从 GitHub 安装
cargo install --git https://github.com/alfred-hong/mb-rs --locked
```

从本地源码安装：

```bash
# 克隆仓库并本地安装两个可执行文件
git clone https://github.com/alfred-hong/mb-rs
cd mb-rs
cargo install --path .
```

生成 Shell 补全脚本（`bash`、`zsh`、`fish`、`powershell`、`elvish`）：

```bash
# 生成 mb_client 的 bash 补全脚本
mb_client completions bash
# 生成 mb_server 的 bash 补全脚本
mb_server completions bash
```

## 地址与数据区

- **设备地址（站号）**：`--unit`（别名：`--slave_id`、`--unit_id`、`--device_address`）。
  - **TCP / UDP**：客户端默认 `255`（接受 `0–255`；`0` 和 `255` 表示设备本身，`1–247` 用于网关后的设备）。服务器默认 `1`（接受 `1–247`，可重复）且始终应答 `0` 和 `255`。
  - **串口（RTU / ASCII）**：客户端必须指定 `--unit`（`1–247`，或 `0` 广播写入）。服务器默认 `1`（接受 `1–247`，可重复），收到发往 `0` 的广播写入时不回复。
- **寄存器 / 线圈地址**：`--address`（别名：`--register_address`），支持三种写法：
  - 从 `0` 起的十进制 PDU 地址（如 `0`；`40000` 表示 PDU 40000）。
  - 十六进制 PDU 地址（如 `0x64`、`0X00FF`）。
  - 5 位或 6 位 Modicon 引用（`00001`–`09999`、`400001`–`465536`；PDU = 偏移 - 1）。属于其他数据区的前缀会被拒绝。
- `--value`、`--and`、`--or` 和 `--data` 接受十进制或 `0x` 十六进制字（`0–65535`）。数量始终为十进制。

| 数据区 | 别名 | 访问权限 | Modicon 前缀 |
| --- | --- | --- | --- |
| `coil` | `discrete-output`、`0xxxx` | 可读写位 | `0XXXX` |
| `discrete` | `discrete-input`、`1xxxx` | 只读位 | `1XXXX` |
| `input` | `input-register`、`3xxxx` | 只读 16 位字 | `3XXXX` |
| `holding` | `holding-register`、`4xxxx` | 可读写 16 位字 | `4XXXX` |

## 客户端（`mb_client`）

连接与通用参数写在子命令（`read`、`write`、`read-write`、`diagnostics`、`raw`、`script`）之后。`--ip` 和 `--device` 互斥且必须二选一。

### 通用选项

| 参数 | 默认值 | 说明 |
| --- | --- | --- |
| `--ip <ADDR>` | — | TCP 或 UDP 服务器 IP 地址 |
| `--port <PORT>` | `502` | TCP 或 UDP 端口 |
| `--udp` | 关闭 | 以 UDP 数据报发送每个请求（TCP 帧格式），需配合 `--ip` |
| `--device <PATH>` | — | 串口设备路径（如 `/dev/ttyUSB0`、`COM1`） |
| `--baud <RATE>` | `19200` | 串口波特率 |
| `--parity <MODE>` | `even` | 串口校验：`none`、`even`、`odd` |
| `--stop-bits <N>` | `1` / `2` | 停止位（`1` 或 `2`）。有校验时默认 `1`，`--parity none` 时默认 `2` |
| `--data-bits <N>` | `8` / `7` | 数据位（`5`、`6`、`7`、`8`）。RTU 默认且必须为 `8`，ASCII 默认 `7` |
| `--ascii` | 关闭 | 使用 Modbus ASCII 替代 RTU，需配合 `--device` |
| `--ascii-delimiter <BYTE>` | `10`（LF） | ASCII 帧中 CR 后的结束字节（十进制或 `0x`），需配合 `--ascii` |
| `--flow-control <MODE>` | `none` | 串口流控：`none`、`hardware`（RTS/CTS）、`software`（XON/XOFF） |
| `--unit`、`--slave_id`、`--unit_id`、`--device_address <ID>` | `255`（TCP/UDP） | 设备地址（站号）；使用 `--device` 时必填 |
| `--response-timeout <SEC>` | `5` | 连接与每次响应的超时秒数 |
| `--retries <COUNT>` | `2` | 超时或连接中断后的额外重试次数（`0` 表示不重试） |
| `--notation <MODE>` | `pdu` | 地址列格式：`pdu`、`hex`（`0x0064`）或 `modicon`（`40001`，超过 9999 用 6 位） |
| `--verbose`、`-v` | 关闭 | 以十六进制打印收发帧（`tx`/`rx`）；原始表增加十六进制列 |

### `read`

```bash
# 读取命令通用语法
mb_client read <SUBCOMMAND> [选项] [通用选项]
```

| 子命令 | 选项 | 说明 |
| --- | --- | --- |
| `coil` | `--address` / `--register_address <ADDR>`、`--qty <1-2000>`（默认 `1`）、`--save-values <FILE>` | 读线圈（FC 01） |
| `discrete` | `--address` / `--register_address <ADDR>`、`--qty <1-2000>`（默认 `1`） | 读离散输入（FC 02） |
| `holding` | `--address` / `--register_address <ADDR>`、`--qty <1-125>`（默认 `1`）、`--save-values <FILE>`、解码选项 | 读保持寄存器（FC 03） |
| `input` | `--address` / `--register_address <ADDR>`、`--qty <1-125>`（默认 `1`）、解码选项 | 读输入寄存器（FC 04） |
| `exception-status` | — | 读异常状态（FC 07） |
| `event-counter` | — | 读通信事件计数器（FC 11） |
| `event-log` | — | 读通信事件日志（FC 12） |
| `server-id` | — | 报告服务器 ID（FC 17） |
| `fifo` | `--address` / `--register_address <ADDR>`、解码选项 | 读 FIFO 队列（FC 24，最多 31 个值，不清空队列） |
| `file` | `--group <FILE:REC:LEN>`（可重复）、解码选项 | 读文件记录（FC 20，文件号 `1–65535`，记录 `0–9999`） |
| `device-id` | `--code <basic\|regular\|extended\|specific>`（默认 `basic`）、`--object <0-255>`（默认 `0`） | 读设备标识（FC 43/14） |

**轮询与日志选项**（适用于所有 `read` 子命令）：

| 参数 | 默认值 | 说明 |
| --- | --- | --- |
| `--timeout <SEC>` | 单次 | 持续读取 `<SEC>` 秒；`0` 或负数一直重复直到中断。终端原地刷新并显示 `requests=N valid=M` |
| `--interval <MS>` | `1000` | 两次采样开始的间隔毫秒数（`0` 表示立即发送下一次） |
| `--log <FILE>` | — | 为每次采样追加一行带 UTC 时间戳 `YYYY-MM-DDTHH:MM:SSZ` 的日志 |

```bash
# 读取设备 1 的保持寄存器 40001 起共 4 个寄存器，并按 f32 解码
mb_client read holding --ip 127.0.0.1 --unit 1 --address 40001 --qty 4 --decode f32
# 持续 10 秒、每 500 ms 轮询 10 个保持寄存器，并将采样写入 scan.log
mb_client read holding --ip 127.0.0.1 --unit 1 --address 0 --qty 10 --timeout 10 --interval 500 --log scan.log
# 通过 /dev/ttyUSB0 使用 Modbus ASCII 读取设备 1 的 8 个线圈
mb_client read coil --device /dev/ttyUSB0 --ascii --unit 1 --address 0 --qty 8
# 读取两组文件记录（文件 4 记录 1 长度 2，以及文件 3 记录 9 长度 2）
mb_client read file --ip 127.0.0.1 --unit 1 --group 4:1:2 --group 3:9:2
# 读取常规设备标识对象（0x00–0x06）
mb_client read device-id --ip 127.0.0.1 --unit 1 --code regular
```

### `write`

```bash
# 写入命令通用语法
mb_client write <SUBCOMMAND> [选项] [通用选项]
```

| 子命令 | 选项 | 说明 |
| --- | --- | --- |
| `coil` | `--address` / `--register_address <ADDR>`、`--value <V,...>` 或 `--value-file <FILE>`、`--multiple` | 写单个线圈（FC 05）或 2–1968 个线圈（FC 15）。`0` 为 OFF，非 0 为 ON。`--multiple` 强制使用 FC 15 |
| `holding` | `--address` / `--register_address <ADDR>`、`--value <V,...>` 或 `--value-file <FILE>`、编码选项、`--multiple` | 写单个寄存器（FC 06）或 2–123 个寄存器（FC 16）。`--multiple` 强制使用 FC 16 |
| `mask` | `--address` / `--register_address <ADDR>`、`--and <MASK>`、`--or <MASK>` | 屏蔽写保持寄存器（FC 22）：`(当前值 AND and) OR (or AND NOT and)` |
| `file` | `--group <FILE:REC:V1,V2,...>`（可重复） | 写文件记录（FC 21，文件号 `1–65535`，记录 `0–9999`） |

`write discrete` 和 `write input` 在连接前即被拒绝。以负数开头的列表需使用等号：`--value=-1,-2`。

`--value-file` 读取以逗号、空白或换行分隔的值（`#` 开头为注释）。`--save-values` 以相同格式保存原始字（线圈保存 `0`/`1`），写回时不要加 `--encode`。

在串口上，设备地址 `0` 为广播写入（FC 05、06、15、16、21、22），发送后等待周转延迟（200 ms + 256 字符传输时间）并以状态 `0` 退出，不等待响应。

```bash
# 从地址 0 开始写入 4 个线圈
mb_client write coil --ip 127.0.0.1 --address 0 --value 1,0,1,1
# 将两个 f32 浮点数编码后写入地址 0 起的保持寄存器
mb_client write holding --ip 127.0.0.1 --address 0 --encode f32 --value 1.5,2.25
# 从文件加载数值并写入保持寄存器
mb_client write holding --ip 127.0.0.1 --address 0 --value-file registers.txt
# 对设备 1 的保持寄存器 4 执行屏蔽写（AND 0x00F2，OR 0x0025）
mb_client write mask --ip 127.0.0.1 --unit 1 --address 4 --and 0x00F2 --or 0x0025
```

### `read-write`（FC 23）

在单个请求中先写后读保持寄存器。

```bash
# 向地址 0 写入 9,8，然后从地址 0 读取 2 个寄存器并按 i32 解码
mb_client read-write --ip 127.0.0.1 --unit 1 --read-address 0 --read-qty 2 --address 0 --value 9,8 --decode i32
```

- `--read-address`（别名 `--read_register_address`）：读取起始寄存器；`--read-qty`：`1–125`（默认 `1`）。
- `--address`（别名 `--register_address`）：写入起始寄存器；`--value`：`1–121` 个寄存器（编码后）。
- `--order` 和 `--swap-bytes` 同时作用于写入和读取。

### 解码与编码选项

- `--decode <FORMAT>`（可重复）：适用于 `read holding`、`read input`、`read fifo`、`read file` 和 `read-write`，替代原始十进制表。
- `--encode <FORMAT>`：适用于 `write holding` 和 `read-write`。
- `--order <msrf|lsrf>`（默认 `msrf`）：32/64 位值的寄存器顺序（`msrf` 高位寄存器在前，`lsrf` 低位寄存器在前）。
- `--swap-bytes`：交换每个 16 位寄存器内部的高低字节。`--swap-bytes` 和 `--order lsrf` 需配合 `--decode` 或 `--encode`。

| 格式 | 解码 | 编码 | 寄存器数 | 说明 |
| --- | --- | --- | --- | --- |
| `bin` | 是 | 是 | 1 | 1–16 位二进制（编码允许 `0b` 和 `_`） |
| `hex` | 是 | — | 1 | 16 位十六进制 |
| `ansi` | 是 | — | 1 | 2 个 Latin-1 字符，高字节在前；不可打印字节显示为 `.` |
| `u16` / `i16` | 是 | 是 | 1 | 无符号（十进制或 `0x`）/ 有符号 16 位整数 |
| `u32` / `i32` | 是 | 是 | 2 | 无符号（十进制或 `0x`）/ 有符号 32 位整数 |
| `u64` / `i64` | 是 | 是 | 4 | 无符号（十进制或 `0x`）/ 有符号 64 位整数 |
| `f32` / `f64` | 是 | 是 | 2 / 4 | IEEE 754 浮点数（编码支持 `nan`、`inf`、`-inf`） |

### `diagnostics`（FC 08）

```bash
# 向设备 1 发送回显测试数据 0x1234
mb_client diagnostics --ip 127.0.0.1 --unit 1 --sub return-query --data 0x1234
```

`--data` 默认 `0`。子功能列表：

| `--sub` | 编号 | `--sub` | 编号 |
| --- | --- | --- | --- |
| `return-query`、`echo` | `0` | `bus-comm-errors` | `12`（`0x0C`） |
| `restart` | `1` | `bus-exceptions` | `13`（`0x0D`） |
| `diagnostic-register` | `2` | `server-messages` | `14`（`0x0E`） |
| `ascii-delimiter` | `3` | `server-no-response` | `15`（`0x0F`） |
| `listen-only` | `4` | `server-nak` | `16`（`0x10`） |
| `clear-counters` | `10`（`0x0A`） | `server-busy` | `17`（`0x11`） |
| `bus-messages` | `11`（`0x0B`） | `bus-overrun` / `clear-overrun` | `18`（`0x12`）/ `20`（`0x14`） |

说明：`restart` 接受 `0x0000`（清除计数器）或 `0xFF00`（同时清除事件日志）；`ascii-delimiter` 将新结束符放在高字节（如 `0x2100` 设为 `!`，后续命令需加 `--ascii-delimiter 0x21`）；`listen-only` 无响应，需用 `restart` 退出。

### `raw`

发送单个原始功能码（`1–127`，十进制或 `0x`）及逗号或空格分隔的十六进制载荷：

```bash
# 向设备 1 发送原始 FC 03，读取地址 0x0000 起的 1 个保持寄存器
mb_client raw --ip 127.0.0.1 --unit 1 --function 3 --data 00,00,00,01
```

`--data` 不受 `--qty` 限制，可用于测试异常响应。`--function 5` 的值字必须为 `FF,00` 或 `00,00`。

### `script`

执行 [ModScan32](https://advdownload.advantech.com/productfile/Downloadfile2/1-1I7CBWZ/Modscan32-Man.pdf) 七字段 CSV 测试脚本：

```bash
# 通过 TCP 执行 test.csv 两轮，并将带时间戳的结果追加到 script.log
mb_client script test.csv --repeat 2 --log script.log --ip 127.0.0.1
```

- `--repeat <COUNT>`：执行次数（默认 `1`；`0` 重复直到中断）。
- `--log <FILE>`：追加带 UTC 时间戳的结果。
- 格式：`NAME,NODE,FUNCTION,ADDRESS,LENGTH,DATA,CONTROL`（`//` 为注释，`end` 结束脚本）。
  - `NODE`：站号 `0–255`（不使用 `--unit`）。`FUNCTION`：`1–6`、`15`、`16`。`ADDRESS`：1 起算（`1–65536`，PDU = 地址 - 1）。
  - 控制码：`T` 或空（正常响应且数据一致）、`D`（正常响应且长度一致）、`1`/`2`/`3`/`4`（期望异常码）、`R`（期望超时，仅发一次）、`\`（DATA 在下一行继续）、`C`（错误 CRC：不发送，标记为 `SKIP`）。
  - 任一行 `FAIL` 时退出状态为 `1`。

### 重试与响应检查

- `--retries` 仅在超时、连接断开或响应不匹配时重试；Modbus 异常和串口广播不重试。
- 事务号、协议号、站号不匹配或 CRC/LRC 错误的响应会被忽略，继续等待至 `--response-timeout`。数量、地址或回显值与请求不符则计为失败。

## 服务器（`mb_server`）

不带参数时默认监听 TCP `0.0.0.0:502`，服务设备地址 `1`。

```bash
# 在 0.0.0.0:502 启动 TCP 服务器，服务设备 1
mb_server
# 在 TCP 5020 端口同时服务设备 1 和 2，并打印请求日志
mb_server --port 5020 --unit 1 --unit 2 --verbose
# 在 5020 端口启动 Modbus UDP 服务器
mb_server --udp --port 5020
# 在 TCP 5020 端口提供 RTU over TCP 服务
mb_server --rtu-over-tcp --port 5020
# 在 /dev/ttyUSB0 上启动 Modbus ASCII 服务器，服务设备 1
mb_server --device /dev/ttyUSB0 --ascii --unit 1
# 加载 CSV 快照、增加 50 ms 响应延迟，并对 FC 06 强制返回异常码 02
mb_server --csv map.csv --delay-ms 50 --exception-function 6 --exception-code 2
```

### 服务器选项

| 参数 | 默认值 | 说明 |
| --- | --- | --- |
| `--ip <ADDR>` | `0.0.0.0` | TCP 或 UDP 监听地址，与 `--device` 互斥 |
| `--port <PORT>` | `502` | TCP 或 UDP 监听端口 |
| `--udp` | 关闭 | 启动 Modbus UDP 服务，与 `--device`、`--rtu-over-tcp`、`--idle-timeout` 互斥 |
| `--rtu-over-tcp` | 关闭 | 在 TCP 上服务 RTU 帧，与 `--device`、`--udp` 互斥 |
| `--device <PATH>` | — | 启动串口 RTU（配合 `--ascii` 为 ASCII），与 `--ip`、`--udp`、`--rtu-over-tcp`、`--idle-timeout` 互斥 |
| `--baud <RATE>` | `19200` | 串口波特率 |
| `--parity <MODE>` | `even` | 串口校验：`none`、`even`、`odd` |
| `--stop-bits <N>` | `1` / `2` | 停止位（有校验默认 `1`，`--parity none` 默认 `2`） |
| `--data-bits <N>` | `8` / `7` | 数据位（RTU 默认 `8`，ASCII 默认 `7`） |
| `--ascii` | 关闭 | 串口使用 Modbus ASCII，需配合 `--device`，与 `--frame-gap-us` 互斥 |
| `--flow-control <MODE>` | `none` | 串口流控：`none`、`hardware`、`software` |
| `--frame-gap-us <US>` | 3.5 字符 | RTU 帧结束静默时间，微秒（`100–1000000`，高于 19200 波特默认 `1750`），需配合 `--device` |
| `--unit`、`--slave_id`、`--unit_id`、`--device_address <ID>` | `1` | 服务设备地址（`1–247`），可重复，多站共享同一内存映像 |
| `--timeout <SEC>` | `5` | 打开串口的超时秒数 |
| `--idle-timeout <SEC>` | `0` | 空闲 TCP 连接关闭秒数（`0` 保持连接） |
| `--num-coils <N>` | `10000` | 线圈数量（`0–65535`），初始随机 `0`/`1` |
| `--num-discrete <N>` | `10000` | 离散输入数量（`0–65535`），初始为 `0`（OFF） |
| `--num-holding <N>` | `10000` | 保持寄存器数量（`0–65535`），初始随机 `0–65535` |
| `--num-input <N>` | `10000` | 输入寄存器数量（`0–65535`），初始随机 `0–65535` |
| `--csv <FILE>` | — | 启动时加载 `coil`/`holding`/`input` 初始值，正常退出或串口故障时写回快照 |
| `--delay-ms <MS>` | — | 正常请求处理后、发送响应前的延迟毫秒数 |
| `--exception-function <FC>` | — | 对指定功能码返回 `--exception-code` 且不修改内存 |
| `--exception-code <2\|3\|4>` | — | 与 `--exception-function` 配对的异常码（`2`、`3` 或 `4`） |
| `--silence-writes` | 关闭 | 接受写入请求但不保存数据、不发送响应 |
| `--verbose`、`-v` | 关闭 | 打印每条请求日志（`station`、`fc`、`addr`、`qty`、`result`、对端地址） |

### CSV 快照

`--csv <FILE>` 使用表头 `area,address,value`（`area` 为 `coil`、`holding` 或 `input`；`address` 写法同 `--address`；寄存器值为十进制 `0–65535`，线圈为 `0` 或 `1`；重复地址以最后一行生效）。超出 `--num-*` 的地址会被拒绝。正常退出（含 Ctrl+C）或服务期间串口故障时，会用这三个数据区的全部地址重写该文件。

[`examples/server-map.csv`](examples/server-map.csv) 是快照案例，[`examples/modscan-test.csv`](examples/modscan-test.csv) 是能在该快照上全部通过的测试脚本。服务器会重写它使用的文件，因此请使用快照的副本。

```bash
# 复制快照案例，保持原文件不变
cp examples/server-map.csv map.csv
# 在 TCP 5020 端口使用该副本提供服务
mb_server --ip 127.0.0.1 --port 5020 --csv map.csv
# 在另一个终端中，对该服务器执行测试脚本案例
mb_client script examples/modscan-test.csv --ip 127.0.0.1 --port 5020 --response-timeout 1
```

## 支持的功能码与已知限制

客户端和服务器在 TCP、UDP、RTU、ASCII 和 RTU over TCP 上实现了 MODBUS 应用协议 V1.1b3 中除 FC 43/13 外的全部公开功能码。

| 功能码 | 操作 | 限制 / 说明 |
| --- | --- | --- |
| 01 / 02 | 读线圈 / 离散输入 | 1–2000 |
| 03 / 04 | 读保持 / 输入寄存器 | 1–125 |
| 05 / 15 | 写单个 / 多个线圈 | 1 / 2–1968 |
| 06 / 16 | 写单个 / 多个保持寄存器 | 1 / 2–123 |
| 07 | 读异常状态 | 前 8 个线圈 |
| 08 | 诊断 | 子功能见上表 |
| 11 / 12 | 事件计数器 / 事件日志 | 保留最新 64 条事件 |
| 17 | 报告服务器 ID | 站号、运行状态、`mb-rs` |
| 20 / 21 | 读 / 写文件记录 | 文件 `1–65535`，记录 `0–9999`，引用类型 `6` |
| 22 | 屏蔽写寄存器 | 单个保持寄存器 |
| 23 | 读/写多个寄存器 | 写 1–121，读 1–125 |
| 24 | 读 FIFO 队列 | 最多 31 个值，不清空队列 |
| 43 / 14 | 读设备标识 | 一致性 `0x82`：`0x00` `mb-rs`、`0x01` `mb`、`0x02` 版本、`0x03` 仓库 URL、`0x04` `mb-rs`、`0x05` `memory-server`、`0x06` 空 |
| 43 / 13 | CANopen 通用参考 | 未实现（返回异常 `01`） |

**已知限制：**

- **RS-485 RTS 方向控制**尚未实现（见 [issue #7](https://github.com/alfred-hong/mb-rs/issues/7)）。
- **软件流控**（`--flow-control software`）会剥离 `0x11` 和 `0x13` 字节，破坏包含这些字节的二进制 RTU 帧（如 FC 17）。硬件流控尚未在真实硬件上实测。
- **串口时序**：串口测试在伪终端上完成，没有真实波特率和校验；帧内 1.5 字符间隔不做强制拒绝。
- **TCP 上的串口功能码**：FC 07、08、11、12、17 在 TCP/UDP 上也会应答。
- **诊断与异常**：NAK、忙和超限计数恒为 `0`；不产生异常码 `05`、`06`、`08`、`0A`、`0B`。

## 许可证

MIT。见 [LICENSE](LICENSE)。

## 来源

- **上游仓库：** https://github.com/wkrettek/mb-cli
- **致谢：** Warren Krettek，感谢最初的 `mb-cli` 客户端、内存服务器，以及本仓库所延续的工作。
