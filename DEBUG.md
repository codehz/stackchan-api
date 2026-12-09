# stackchan-api

Stack-chan（ESP32-S3）Rust 固件工作区。

当前固件：`firmware/stackchan` —— `no_std` 固件骨架，目前仍每秒通过 USB-Serial-JTAG 打印一次心跳。

## 已验证环境

| 项目 | 值 |
|---|---|
| 主机 | CachyOS (Arch), x86_64 |
| 芯片 | ESP32-S3 rev v0.2 |
| Flash | 16 MB |
| USB | Espressif USB JTAG/serial (`303a:1001`) → `/dev/ttyACM0` |
| Rust 工具链 | `esp` = 1.97.0-nightly（espup 0.19.0 安装） |
| GCC | `xtensa-esp-elf` 16.1.0_20260609 |
| esp-clang | esp-21.1.3_20260408 |
| espflash | 4.7.0（`~/.local/bin/espflash`） |
| esp-generate | 2.0.0（`~/.local/bin/esp-generate`） |
| esp-hal | `~1.2.2`（Cargo 实际解析到 1.2.3） |
| esp-println | 0.18.0，`auto` 后端自动选 USB-Serial-JTAG |
| 烧录分区 | app 位于 `0x10000`，大小约 80 KB / 16 MB |

## 快速开始

```bash
source ~/export-esp.sh          # 每个新终端都要执行：设置 xtensa GCC 的 PATH 和 LIBCLANG_PATH
cd firmware/stackchan
cargo run --release             # 编译 + 烧录 + 串口监控（.cargo/config.toml 的 runner）
```

手动分步：

```bash
cd firmware/stackchan
cargo build --release
espflash flash --chip esp32s3 --port /dev/ttyACM0 \
  target/xtensa-esp32s3-none-elf/release/stackchan
espflash flash --monitor --chip esp32s3 --port /dev/ttyACM0 \
  target/xtensa-esp32s3-none-elf/release/stackchan   # 同时看启动日志
```

正常启动应看到：

```text
ESP-ROM:esp32s3-20210327
...
boot: Loaded app from partition at offset 0x10000

pmu: rails up, LCD reset released
py32: servo power enabled
camera: GC0308 ready
lcd: ILI9342C ready
pmu: battery 95% 4090mV
motion: servos ready yaw=0.3 pitch=45.3

stackchan 0.1.0 starting on ESP32-S3 (reset: Some(CoreSw))
wifi: no credentials
wifi: idle until credentials are set
serial: wifi show|set|clear, camera sleep|test, servo read|cycle [ms], look <yaw> <pitch> [speed], drive <yaw_vel> <pitch>, stop, home, pose, reboot
ip=none yaw=0.3 pitch=45.3 spinning=false batt=97%
```

## 一次性安装（复现用）

```bash
# 1. 工具（此处用官方预编译包，避免长时间 cargo install）
#    https://github.com/esp-rs/espup/releases        v0.19.0
#    https://github.com/esp-rs/espflash/releases     v4.7.0
#    https://github.com/esp-rs/esp-generate/releases v2.0.0
install -m755 espup espflash esp-generate ~/.local/bin/

# 2. Xtensa 工具链（只装 esp32s3，别用默认 all）
espup install -t esp32s3
source ~/export-esp.sh

# 3. 串口权限
sudo tee /etc/udev/rules.d/99-esp32.rules >/dev/null <<'EOF'
SUBSYSTEM=="tty", ATTRS{idVendor}=="303a", MODE="0666"
EOF
sudo udevadm control --reload-rules
sudo udevadm trigger --subsystem-match=tty
sudo usermod -aG uucp "$USER"     # 可选；需重新登录生效

# 4. 生成工程
esp-generate --headless -o esp32s3 -o esp32s3-wroom-1 -O firmware stackchan
```

## 排查记录（本次实际踩过的坑）

### 1. `cargo build` 报 `can't find crate for core` / `'esp32s3' is not a recognized processor`

完整症状：

```text
'esp32s3' is not a recognized processor for this target (ignoring processor)
error[E0463]: can't find crate for `core`
  = note: the `xtensa-esp32s3-none-elf` target may not be installed
  = help: consider building the standard library from source with `cargo build -Zbuild-std`
```

原因：用了普通 stable 工具链，而不是 espup 装的 `esp`（Xtensa）工具链。若 shell 里存在
`RUSTUP_TOOLCHAIN` 环境变量，它会**覆盖** `rust-toolchain.toml` 的 `channel = "esp"`。

修复：

```bash
unset RUSTUP_TOOLCHAIN
cargo +esp build --release      # 或显式指定工具链
cargo -V                        # 应显示 1.97.0-nightly (1.97.0.0)
```

### 2. `build.rs` panic：`Xtensa linker ... was not found in PATH`

原因：没有 source espup 生成的环境文件，找不到 `xtensa-esp32-elf-gcc`。

修复：

```bash
source ~/export-esp.sh
```

该文件内容（版本号会变）：

```bash
export LIBCLANG_PATH="$HOME/.rustup/toolchains/esp/xtensa-esp32-elf-clang/esp-21.1.3_20260408/esp-clang/lib"
export PATH="$HOME/.rustup/toolchains/esp/xtensa-esp-elf/esp-16.1.0_20260609/xtensa-esp-elf/bin:$PATH"
```

### 3. `rustup target list --toolchain esp` 报 `invalid toolchain name: 'esp'`

这是 rustup 对 espup 自定义工具链的查询怪癖，**不代表工具链没装**：

```bash
cargo +esp -V                   # 能输出 1.97.0-nightly 即正常
rustup run esp rustc -V         # 同样可用
rustup show active-toolchain    # 在 firmware/stackchan 下应显示 esp
```

不要因为这条报错去重装 espup。

### 4. `/dev/ttyACM0: Permission denied`

本机 `/dev/ttyACM0` 属于 `root:uucp`、权限 `660`，而用户不在 `uucp` 组。
`TAG+="uaccess"` 方案在该会话没有生效（没有出现 logind 的 ACL），最终采用 udev 规则直接 `MODE="0666"`：

```bash
sudo tee /etc/udev/rules.d/99-esp32.rules >/dev/null <<'EOF'
SUBSYSTEM=="tty", ATTRS{idVendor}=="303a", MODE="0666"
EOF
sudo udevadm control --reload-rules
sudo udevadm trigger --subsystem-match=tty
```

临时救急：`sudo chmod 666 /dev/ttyACM0`。

### 5. 找不到 `/dev/ttyUSB0`

该板走芯片原生 USB（USB-Serial-JTAG），不是 CP210x/CH340，所以设备是 `/dev/ttyACM0`。
确认芯片与端口：

```bash
espflash board-info --port /dev/ttyACM0
```

### 6. `espflash monitor` 报 `Failed to initialize input reader`

原因：monitor 需要交互式 TTY，管道/非交互环境会失败。
在真实终端里直接运行即可；脚本抓日志用：

```bash
timeout 10 script -qec "espflash flash --monitor --chip esp32s3 --port /dev/ttyACM0 \
  target/xtensa-esp32s3-none-elf/release/stackchan" /dev/null
```

### 7. 单独 `espflash monitor` 看不到应用输出

本次实测：`espflash monitor --after hard-reset` 连上后没有输出；
`espflash flash --monitor` 能在烧录后完整输出 ROM 日志和 `Hello, stackchan!`。
需要看日志时优先用 `flash --monitor`，或 `cargo run --release`。

### 8. 烧录后 ROM 日志里的 `rst:0x15 (USB_UART_CHIP_RESET)`

这是 espflash 通过 USB-JTAG 复位芯片的正常现象，不是错误。

### 9. `monitor options were provided, but --monitor/-M flag isn't set`

`espflash flash` 只有在显式加 `--monitor`（或通过 cargo runner）时才会进入监控模式。

## 中继

设备不再提供 HTTP。本机中继：

```bash
cargo run --release --manifest-path host/Cargo.toml -- serve --device stackchan.local
```

查看页面：`http://127.0.0.1:8080/`（WebRTC + 姿态/PTT/灯环）。CLI 子命令打同一个 HTTP。

抓 hop PCM（16 kHz mono WAV）并打印统计；`serve` 必须在跑：

```bash
cargo run --release --manifest-path host/Cargo.toml -- capture -o /tmp/mic.wav --seconds 2
```

## 配网

host CLI 直接走设备的 USB-Serial-JTAG 控制台，不需要 `espflash monitor`：

```bash
cargo run --release --manifest-path host/Cargo.toml -- wifi show
cargo run --release --manifest-path host/Cargo.toml -- wifi set <ssid> <password> --wait-ip 20
cargo run --release --manifest-path host/Cargo.toml -- wifi clear
```

不传 `--port` 时自动选 `/dev/ttyACM*`。`set`/`clear` 默认重启设备；`set` 会等到 HUD 的 `ip=` 行再退出。串口被 `espflash monitor` 占用时先退出监控。

## 常用路径

| 用途 | 路径 |
|---|---|
| 固件工程 | `firmware/stackchan` |
| 中继 | `host/` |
| 设备协议 | `crates/stackchan-proto` |
| espup 环境文件 | `~/export-esp.sh` |
| esp 工具链 | `~/.rustup/toolchains/esp` |
| 串口 udev 规则 | `/etc/udev/rules.d/99-esp32.rules` |
| 固件 ELF | `firmware/stackchan/target/xtensa-esp32s3-none-elf/release/stackchan` |
