# Repository Guidelines

LAN remote presence for **M5Stack CoreS3 + StackChan (SKU K151, ESP32-S3)**: JPEG camera, two servos, RGB, mic/speaker. The device speaks a private hop to one hop peer (NSH app or the debug Linux relay); browsers and CLI talk only to the relay.

`docs/DESIGN.md` is the product/behavior spec. `docs/NSH-APP.md` is the NSH client. `DEBUG.md` is toolchain and flashing. Do not resurrect device HTTP / MJPEG / WebSocket.

There is **no root Cargo workspace**. Independent packages, each with its own `Cargo.lock`:

| Package | Path | Role |
|---|---|---|
| `stackchan` | `firmware/stackchan` | `no_std` embassy firmware |
| `stackchan-host` | `host/` | tokio debug relay + CLI + WebRTC |
| `stackchan-link` | `crates/stackchan-link` | hop client (`Device`) |
| `stackchan-native` | `app/ext/stackchan-native` | NSH nshm (`Session`) |
| `stackchan-proto` | `crates/stackchan-proto` | shared hop framing (`no_std`, optional `std`) |

Host must stay on the host toolchain. Firmware `rust-toolchain.toml` lives only under `firmware/stackchan/`.

## Architecture & Data Flow

```
Browser / CLI  --HTTP :8080 + WebRTC VP8/Opus-->  host/  --stackchan-link UDP :3232-->  firmware
NSH app        --nshm stackchan-native-->         stackchan-link UDP :3232-->  firmware
```

- Hop peer **dials** the device (`stackchan.local` by default). Device listens one UDP socket on 3232: `SCN1` binary control (kind 4) and media. One session = the source address of the last `hello`; a new `hello` kicks the old one (`stop` + PTT off, not deep idle).
- Media is drop-not-queue: JPEG fragments and 20 ms PCM datagrams. Incomplete JPEG is discarded (new `seq` or 100 ms timeout). UDP send that cannot complete immediately drops the frame.
- Debug host encodes **once** (JPEG→VP8 via oxideav-vp8, PCM↔Opus via opus-pure) and fans RTP to many `PeerConnection`s. ICE is host-only, one SDP, no STUN/TURN.
- No auth, no TLS. Threat model = trusted LAN.

**Control path:** `host/src/http.rs` `/v1/*` → `stackchan_link::Device::command(Command)` (oneshot, 3 s) → UDP `SCN1` kind 4 binary body, protocol version `CONTROL_VERSION` (same bytes retried every 400 ms) → `firmware/stackchan/src/link/dispatch.rs` → `motion` / RGB / PTT / health.

**Media path:** core-1 camera publishes latest JPEG (`camera::latest` / `wait_for_frame`); `link` fragments to UDP. Mic PCM is pub/sub; PTT gates speaker downlink and mutes uplink.

**Firmware cores:** core 0 = embassy net + link + audio + HUD. Core 1 = LCD_CAM DMA + JPEG. Shared I2C and motion UART are serialized with `Exclusive<T>` (`async` mutex around `UnsafeCell`).

**Invariants to keep:**

- Angles at the API edge are degrees; firmware converts to servo raw (`raw = zero + deg * 3.2`). Clamp yaw `[−128, 128]`, pitch `[5, 85]`. Out-of-range `look` still `ok: true` with clamped `pose`.
- `home` is `look(0, 45)`, not a zero-point rewrite. Pitch never PWM-spins; `drive` slews it in position mode to the requested absolute angle, clamped to 5°–85°.
- `drive` is yaw PWM velocity (−1000…1000) plus an absolute pitch target (5°–85°, position mode). Non-zero `yaw_vel` needs a refresh within 10 s (firmware watchdog) and 2 s (host watchdog); `yaw_vel = 0` stops yaw only and pitch stays at its target. `stop` also halts pitch at the present angle. 10 s without control UDP, or Wi-Fi drop → `stop` + PTT off.
- Last writer wins; no control lock.
- `bsp` must not import protocol types. Host depends on `stackchan-link` + `stackchan-proto`, never the firmware crate. In-firmware callers of motion/camera/audio must use the same functions as `link`, not loop through the hop.

## Key Directories

| Path | Owns |
|---|---|
| `firmware/stackchan/src/bin/main.rs` | Bring-up order and task spawn |
| `firmware/stackchan/src/bsp/` | CoreS3 rails, pin groups, PY32 servo power, LCD, shared I2C, RGB |
| `firmware/stackchan/src/motion/` | SCS0009 yaw/pitch, clamp, PWM drive, bus recover |
| `firmware/stackchan/src/camera/` | GC0308, SRAM bounce DMA, RGB565→JPEG slot |
| `firmware/stackchan/src/audio/` | ES7210 + AW88298, 16 kHz PCM, PTT |
| `firmware/stackchan/src/link/` | UDP `SCN1` binary control + media, command dispatch |
| `firmware/stackchan/src/net/` | STA, DHCP, mDNS `stackchan.local` / `_stackchan._udp` |
| `firmware/stackchan/src/provision/` | USB-serial CLI, private NVS Wi-Fi record |
| `firmware/stackchan/src/hud/` | Shared `Status`; LCD + 1 Hz serial line |
| `host/src/http.rs` | axum `/v1`, viewer HTML |
| `host/src/health_json.rs` | hop health/pose → HTTP JSON |
| `host/src/rtc.rs` | Shared VP8/Opus tracks, per-browser PC |
| `host/src/encode.rs` | JPEG→I420→VP8, PCM↔Opus |
| `crates/stackchan-link/src/lib.rs` | Device supervisor, UDP hop, JPEG assembler |
| `crates/stackchan-proto/src/lib.rs` | Ports, `CONTROL_VERSION`, UDP header, `JpegAssembler` |
| `crates/stackchan-proto/src/control.rs` | Binary control bodies: `Command`/`Reply`/`Health`, `parse_packet`/`write_packet` |

## Development Commands

**Firmware** (every new shell):

```bash
unset RUSTUP_TOOLCHAIN          # env var overrides rust-toolchain.toml
source ~/export-esp.sh          # xtensa GCC + LIBCLANG_PATH
cd firmware/stackchan
cargo run --release             # build + espflash --monitor --chip esp32s3
cargo build --release
```

Board is USB-Serial-JTAG at `/dev/ttyACM0` (VID `303a`), not `/dev/ttyUSB0`. `RUSTUP_TOOLCHAIN` set to stable yields `can't find crate for core`. `build.rs` panics if `xtensa-esp32s3-elf-gcc` is missing from `PATH`.

**Host** (pure Cargo; no libvpx/libopus):

```bash
cargo run --release --manifest-path host/Cargo.toml -- serve --device stackchan.local
# viewer: http://127.0.0.1:8080/
cargo build --release --manifest-path host/Cargo.toml
```

CLI hits the running `serve` over HTTP. A second `serve` (or any extra `hello` to the device) **kicks** the first session:

```bash
cargo run --release --manifest-path host/Cargo.toml -- health
cargo run --release --manifest-path host/Cargo.toml -- look 0 45
cargo run --release --manifest-path host/Cargo.toml -- snapshot -o x.jpg
```

**Serial (device, not relay):** `wifi show|set <ssid> <password>|clear`, `camera sleep|test`, `servo read|cycle [ms]`, `look`, `drive`, `stop`, `home`, `pose`, `reboot`. `wifi set` stores only (`saved; reboot to apply`); never log the password. `camera test` times sleep→first JPEG; `servo cycle` drops VM EN and logs every read window until the SCS0009 answer (boot is ~680 ms past the latch).

**NSH client** (Linux GTK; `Session` dials hop directly):

```bash
nsh check app
nsh test app
nsh run app --target linux
```

Keep `nsh-core` / `nsh-base` at the CLI version (0.8.1). The nshm crate has its own empty `[workspace]` so it is not part of a root workspace. Hop I/O runs on nshm's tokio runtime; do not `block_on` on the engine thread.

No Makefile, justfile, Docker, or CI. `cargo fmt` / `clippy` / `check` per package. Firmware denies `clippy::mem_forget` and `clippy::large_stack_frames` (`stack-size-threshold = 1024`).

**Format before every commit.** Run `cargo fmt --all` in each of the packages touched, staged or not — a commit must not contain unformatted Rust:

```bash
cargo fmt --all --manifest-path host/Cargo.toml
cargo fmt --all --manifest-path crates/stackchan-link/Cargo.toml
cargo fmt --all --manifest-path app/ext/stackchan-native/Cargo.toml
cargo fmt --all --manifest-path crates/stackchan-proto/Cargo.toml
unset RUSTUP_TOOLCHAIN && cd firmware/stackchan && cargo fmt --all
```

Firmware formatting uses the `esp` toolchain from its `rust-toolchain.toml`; `RUSTUP_TOOLCHAIN` must be unset. Verify with `cargo fmt --all -- --check` before committing.

## Code Conventions & Common Patterns

Rust `snake_case` / `CamelCase` / `SCREAMING_SNAKE`. The hop is binary (no serde); HTTP JSON is `snake_case`. Module-level `//!` comments state wiring, units, and invariants — keep them accurate.

**Errors**

- Host: `anyhow::Result` + `.context(...)`. HTTP maps link failure to `503 {"error":"device"}` and `Reply::Error(ErrorCode)` to `500 {"error": <code>}`. Never leak `anyhow` strings.
- NSH `Session`: same short codes on `Error.code`; never leak `anyhow` strings.
- Typed enums at domain edges (`MotionError`, `CodecError`). Hardware recovery is explicit (`recover_bus`, PY32 VM EN readback); no silent success.

**Async / state**

- Host / link: tokio `mpsc` / `watch` / `broadcast` / `oneshot`. `App` is built once in `serve` and injected as `State<Arc<App>>`. CLI subcommands are sync `ureq`.
- Firmware: embassy tasks + `StaticCell` buffers. HUD/camera use `critical_section::Mutex<RefCell<_>>` for short copies; camera JPEG is `Arc` so publish does not memcpy. Do not block critical sections around DMA or I2C.
- No DI traits / service locator. Concrete modules and `Spawner::spawn`.

**Logging:** `eprintln!` / `esp_println::println!` with prefixes (`device:`, `link:`, `wifi:`, `vp8:`). No tracing crate.

**Adding a device command** — proto, link, host, firmware:

1. New tag + `Command` variant (and `Reply` if the answer is new) in `crates/stackchan-proto/src/control.rs`, with encode/decode and byte-vector tests. Any incompatible change bumps `CONTROL_VERSION` — never reuse a version, never keep two parsers.
2. `Device::<name>` in `crates/stackchan-link/src/lib.rs` that builds the `Command` and calls `command`.
3. axum route + body struct in `host/src/http.rs`; reuse `forward_pose` / `map_ok` / `json_error`.
4. `dispatch` arm in `firmware/stackchan/src/link/dispatch.rs` (fields are already present; no defaults).
5. If user-visible, update `docs/DESIGN.md` (§6). NSH `Session` later.

**Adding HTTP only:** route in `router()`, `#[derive(Deserialize)]` body, `State<Arc<App>>`. `drive` must update the 50 ms rate gate; `look`/`stop`/`home` clear it.

**Do not:**
- Queue JPEG/PCM when UDP/sockets back up (`try_send` / drop).
- Encode VP8/Opus per peer.
- Depend on `webrtc` / `oxideav-vp8` from `stackchan-native` or `stackchan-link`.
- Put camera GDMA into PSRAM (rainbow banding). Keep the internal-SRAM line bounce in `camera/mod.rs`.
- Re-enable AMPDU or skip `disable_power_save` after `set_config` / connect (`net/mod.rs`). ESP-IDF re-applies modem sleep inside `esp_wifi_start`; AMPDU on this firmware + GL-MT3000 drops ~600 B+ frames.
- Change QVGA / JPEG q60 / ~100 ms capture interval without a design reason (encoder-limited ~6 fps).
- Introduce a second executor or blocking sleep on embassy/tokio hot paths.

## Important Files

| File | Why |
|---|---|
| `docs/DESIGN.md` | Topology, hop, HTTP, motion, failure table |
| `docs/NSH-APP.md` | NSH mixed client |
| `DEBUG.md` | espup, udev, flash, `RUSTUP_TOOLCHAIN` pitfalls |
| `crates/stackchan-proto/src/lib.rs` | Ports 3232, `CONTROL_VERSION=3`, `CONTROL_MAX_PAYLOAD=65`, `UDP_MAX_PAYLOAD=1200`, `PCM_BYTES=640`, `MAGIC=SCN1` |
| `crates/stackchan-link/src/lib.rs` | `Device` hop client |
| `host/src/main.rs` | clap: `serve`, `health`, `look`, `drive`, `stop`, `home`, `rgb`, `snapshot` |
| `host/src/http.rs` | `/`, `/v1/health`, `/v1/pose`, `/v1/camera/snapshot`, `/v1/motion/*`, `/v1/rgb`, `/v1/audio/ptt`, `/v1/webrtc/offer` |
| `host/src/viewer.html` | Embedded at compile time (`include_str!`) |
| `app/nsh.json` | NSH mixed app; nshm path `ext/stackchan-native` |
| `app/ext/stackchan-native/src/lib.rs` | nshm hello exports |
| `firmware/stackchan/rust-toolchain.toml` | `channel = "esp"` |
| `firmware/stackchan/.cargo/config.toml` | `xtensa-esp32s3-none-elf`, `build-std = ["core","alloc"]`, runner |
| `firmware/stackchan/.cargo/esp-config.toml` | Machine-local, **gitignored**, included by config.toml |

## Runtime/Tooling Preferences

- **Cargo only** for hop/firmware. Host/link/proto: Rust 1.85, edition 2021. Firmware: edition 2024, Cargo `rust-version = "1.95"`, verified `esp` = 1.97.0-nightly (espup). NSH nshm: edition 2024, `nsh-core`/`nsh-base` 0.8.1.
- Firmware target is `xtensa-esp32s3-none-elf`; do not `rustup target add` a stock target.
- `esp-config.toml` is not in git. Recreate an empty `[env]` file if Cargo complains about the include.
- Discovery uses the OS resolver (`stackchan.local`). Linux needs Avahi/`nss-mdns`; otherwise pass `--device <ip>`.
- Browser PTT needs localhost or HTTPS; LAN HTTP can still view/move.

## Testing & QA

Only automated tests: `crates/stackchan-proto` unit tests (control byte vectors, version/handshake rejection, header endianness, JPEG fragments, `JpegAssembler` drop-on-gap/timeout), `crates/stackchan-link` loopback tests (handshake, retry bytes, reply-type check), plus host HTTP JSON mapping. NSH: `nsh check app` / `nsh test app`. No `tests/` dirs, mocks, snapshots, or coverage gate. Firmware has no test modules.

```bash
cargo test --manifest-path crates/stackchan-proto/Cargo.toml --features std
cargo check --manifest-path crates/stackchan-proto/Cargo.toml   # default no_std
cargo test --manifest-path crates/stackchan-link/Cargo.toml
cargo test --manifest-path host/Cargo.toml                     # compiles; no native codec libs
nsh check app
```

Do not `cargo test` inside `firmware/stackchan` (Xtensa target + flash runner). After firmware edits: `source ~/export-esp.sh && cargo build --release` in that directory.

On-device checks (no CI) are the table in `docs/DESIGN.md` §16: provision, mDNS, snapshot, WebRTC, pose clamp, drive auto-stop, second `serve` takeover, PTT, RGB, USB flash path in `DEBUG.md`.
