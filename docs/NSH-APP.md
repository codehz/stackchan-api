# Stack-chan NSH 客户端

状态：Linux 控制面与 Android APK 打包已落地（`Session` / `LiveJpeg` / `PcmIo` / look·drive·RGB·still）。hop 线规仍以 [`DESIGN.md`](DESIGN.md) 为准；本文只规定专用客户端。

NSH 0.9.0（本机 CLI）。Linux（GTK 4）为日常目标；Android 走同一 nshm（cpal/Oboe），打包见 §10。

---

## 1. 目标

产品壳从「浏览器打 Linux 中继」换成 **NSH 原生 app**：同一套 hop，画面/对讲不再经过 WebRTC 或 HTTPS。

成功标准（Linux v1，受信局域网）：

- `nsh run` / 打包后的 Linux 应用能解析 `stackchan.local`（或设置里的 host），维持一个 hop 会话。
- 窗口里看到约 320×240 持续画面；能拍 **VGA 640×480 q95** 快照（固件 `still`，直播暂停）。
- 能 `look` / 按钮 `drive`（◀▶ = 偏航速度，▲▼ = 绝对俯仰）/ 松手 `stop` / `home` / RGB。
- 能听现场 PCM；按住 PTT 从喇叭出声。不依赖浏览器 secure context。
- 关窗口或进程退出 → hop 会话结束 → 设备按 `DESIGN.md` §19 深空闲。
- 与 `stackchan-host serve` 互斥：后发的 `hello` 踢掉先到的会话。

---

## 2. 非目标（v1）

| 不做 | 原因 |
|---|---|
| nsh app 里的 WebRTC / VP8 / Opus | 原生 JPEG + PCM；编解码留在 debug `host/` |
| nsh app 提供 `/v1` HTTP | 扇出浏览器仍走 `host serve` |
| nsh app 当常驻无 UI daemon | 关窗口即拆会话 |
| 多设备 / 多 hop 会话 | 固件只认一个 `hello` 源地址 |
| 外网、鉴权、TLS | 与 hop 威胁模型相同 |
| Android 包、后台保活、Play 上架 | 后续；模块 API 先按跨平台写 |
| macOS / Windows / iOS / web / TUI | 未选入 |
| 把 hop 放进 `stackchan-proto` | `no_std` 固件 crate 不背 tokio |

---

## 3. 已拍板

| 项 | 选择 |
|---|---|
| 拓扑 | nsh app **直连** 设备 UDP 3232；不经 `host` HTTP |
| UI | mixed：TSX 壳 + Rust nshm |
| hop 客户端 | 新 crate `crates/stackchan-link`（从 `host/src/device.rs` 抽出） |
| nshm | `app/ext/stackchan-native`，`#[native_module("stackchan-native")]` |
| debug 中继 | `host/` 保留：axum `/v1` + WebRTC + CLI；改依赖 `stackchan-link` |
| 画面 | nshm `LiveJpeg`：JPEG → RGBA → 双缓冲 `ImageSrc::rgba`；字节不进 QuickJS |
| 音频 | nshm 播/采 16 kHz mono PCM16 LE / 20 ms；Linux cpal |
| 运行时 | `stackchan-link` 继续 tokio；nshm 自备独立 `Runtime`，不占用 NSH engine 线程 |
| 进程 | 一进程一台设备；`Session` 单例 |
| 消费者 | nshm 自己发 `media`（§7），语义对齐 `DESIGN.md` §19 |

---

## 4. 系统结构

```mermaid
flowchart LR
  subgraph nshApp [app/ NSH mixed]
    Tsx[App.tsx]
    Native[ext/stackchan-native]
    Jpeg[LiveJpeg]
    PcmIo[PcmIo cpal]
  end

  subgraph debug [host/ 调试]
    Http[axum /v1]
    Rtc[webrtc-rs VP8/Opus]
    Cli[CLI ureq]
  end

  subgraph linkCrate [crates/stackchan-link]
    Device[Device supervisor]
  end

  subgraph fw [固件]
    Hop[UDP :3232]
  end

  Tsx --> Native
  Native --> Device
  Jpeg --> Native
  PcmIo --> Native
  Http --> Device
  Rtc --> Device
  Cli --> Http
  Device -->|SCN1| Hop
```

| 模块 | 职责 | 不做什么 |
|---|---|---|
| `stackchan-proto` | 帧头、控制体、`JpegAssembler` | I/O、会话、JSON |
| `stackchan-link` | 解析、hello/重试、命令 oneshot、JPEG 拼帧、PCM 上下行、health 新鲜度 | HTTP、WebRTC、NSH、麦克风 |
| `app/ext/stackchan-native` | `Session` class、`LiveJpeg`、`PcmIo`、`media` 消费者 | 像素控件外观（TSX 管） |
| `app/` TSX | 窗口、控制栏、色块、health 条、设置里的 host | UDP |
| `host/` | `/v1`、查看器 HTML、VP8/Opus、CLI | 不再内嵌 hop 状态机 |

依赖方向：

```
firmware          → stackchan-proto (no_std)
stackchan-link    → stackchan-proto (std)
host              → stackchan-link, webrtc, axum, oxideav-vp8, opus-pure
stackchan-native  → stackchan-link, nsh-core, image, cpal
app TSX           → stackchan-native（nshm specifier）
```

禁止：`stackchan-link` 依赖 `nsh-core`；nshm 依赖 `webrtc` / `oxideav-vp8`；TSX `fetch` 打设备。

---

## 5. `stackchan-link`

从当时的 `host/src/device.rs` 迁出（含 loopback 测试）。公开 API 是 `Device`：

- `Device::spawn(host: String)`：supervisor + 断线重连（解析/`hello` 各 3 s，之后每 2 s）。
- `command` / `look` / `drive` / `stop` / `home` / `rgb` / `ptt` / `media` / `still`：oneshot，默认 3 s；`still` 8 s。
- `subscribe_jpeg() -> watch::Receiver<Option<Vec<u8>>>`
- `subscribe_pcm() -> broadcast::Receiver<[u8; PCM_BYTES]>`
- `send_pcm_down([u8; PCM_BYTES])`：`try_send`，满则丢。
- `health() -> Option<HealthView>`：类型化结构。HTTP JSON 只在 `host/src/health_json.rs` 映射（字段与现 `/v1/health` 设备段一致）。
- `set_jpeg_live` / `clear_jpeg` / `target` / `udp_stats`

不变量（与现实现相同，禁止改语义）：

- 控制版本不协商；`0xFE` 立刻失败。
- 未回复命令每 400 ms **原样**重发同一数据报。
- 10 s 无控制 UDP 拆会话；媒体不续期。`serve` 每 4 s 的 `Health` 会续期。
- JPEG 缺片/新 `seq`/超时丢整帧。
- UDP 不可立即完成 → 丢，不准排队。

`host/src/pcm.rs` 的 WAV / 频谱 / Opus round-trip **留在 host**（调试 `capture`/`play`）。link 只搬运 640 字节帧。

`host` 直接 `use stackchan_link::Device`。hop 测试在 `crates/stackchan-link`；host 测试留 HTTP JSON 与 PCM 分析。

独立 `Cargo.lock`，与现有包一样，**不**建根 workspace。

---

## 6. nshm：`stackchan-native`

`nsh init app --template mixed`（或手写同等骨架）。`nsh.json` `"dependencies"`：`{ "stackchan-native": { "path": "ext/stackchan-native" } }`。

`nsh-core` 版本锁到本机 `nsh` 0.9.0 带的那套，不自行抬。

根节点是 `<Window>`，`nsh.json` `"capabilities"` 必须含 `"windows": true` 与 `"application": true`：首个窗口同样要授权；缺 `windows` 时启动即报 `windows of the app's own are not granted by capabilities.windows`，缺 `application` 时 GTK 主窗口/菜单/托盘/退出/重启均未授权。

### 6.1 运行时桥

NSH `spawn` 不是 tokio。nshm 进程内 **一个** 多线程 `tokio::Runtime`（`OnceLock`）：

- `Session.connect` 在该 runtime 上 `Device::spawn`。
- TSX `async` 方法：`runtime.spawn` + oneshot，在 NSH 侧 `await` 成 Promise。
- JPEG/PCM/health：tokio 任务订阅 `Device` 的 watch/broadcast，再 `nsh_core` signal / 组件 props 更新。跨线程用 `nsh` 允许的方式投递（signal 本身是 `Send` 友好的；不要在 engine 线程 `block_on`）。

拆 `Session`：`disconnect` 或 class 释放 → drop `Device` → UDP 停 → 设备 10 s 无控制后深空闲。关窗口必须走到这条路径，不能只卸 TSX 树而留下 supervisor。

### 6.2 `Session` class（TSX）

```ts
import { Session, type Health, type Pose } from "stackchan-native";

const session = new Session();
await session.connect("stackchan.local"); // 默认；可 IP
session.onHealth((h: Health | null) => { /* null = 过期/无会话 */ });
await session.look(0, 45, 500);
await session.drive(400, 45);   // yaw PWM; absolute pitch
await session.drive(400, 70);   // keep turning, pitch 70°
await session.stop();
await session.home();
await session.rgb(255, 0, 128);
await session.ptt(true);
await session.still(); // VGA JPEG 留在 nshm；失败抛短码
session.disconnect();
```

命令失败：`Error` 的 `code` 为 hop 短码（`device` / `cmd` / `servo` / `rgb` / `camera` / `audio`），与 HTTP `"error"` 同一套，禁止 `anyhow` 字符串出边界。

`Health` / `Pose` 字段与 `DESIGN.md` §6.2 JSON 设备段同名（`yaw_deg` 一位小数在 **映射层** 做，link 内部保持 `f32`）。

设置：上次 host 写入 NSH `Storage`。Android 12+ 的 resolver 支持 `getaddrinfo()` 解析 `.local`（one-shot mDNS），前提是 AP 转发组播且默认网络不是 VPN/移动数据；旧版 Android 和模拟器仍可能失败。UI 必须能填 IP（v1 Linux 也要有这个输入，避免 Avahi 缺失时卡死）。

### 6.3 `LiveJpeg` 组件

Rust `#[component]`，不是 TSX `<Image src={blob}>`。

1. 订阅 `Device::subscribe_jpeg`。
2. 后台解码 JPEG → 8-bit 直通 RGBA（`image` crate，host 已用）。QVGA：320×240×4 ≈ 300 KiB；只保留最新一帧 `Arc<[u8]>`。
3. 两层稳定 `image(ImageSrc::rgba)`：新帧写到下层，`on_load` 后再抬升。`object-fit: contain`，槽位与帧比例不一致时留边，不裁切。Linux 每次 rgba 都是新 URI，换 `src` 会先清纹理；`dynamic()` 换图会拆装 widget。不用 GPU view（Linux 兼容差），不用 canvas（`draw_image` 只有 URI，带不走 RGBA）。
4. 无帧：两层都清空，占位底，不留上一张过期图（`set_jpeg_live(false)` 时清空）。

快照不进 `LiveJpeg`：`session.still()` 把 VGA JPEG 留在 nshm（`StillJpeg` 用 `ImageSrc::rgba` 预览）。直播 DMA 在 `still` 期间会停，组件应显示「拍照中」。

禁止：JPEG/`Uint8Array` 进 QuickJS；禁止 data URL 进 JS。Copy 在 nshm 组 `data:image/jpeg` 再 `set_clipboard_image`（Linux `writeImage` 只认这条，`blob:` 会静默丢掉）。

Android 注意（推迟）：`ImageSrc::rgba` 在 Android 上会先做成未压缩 PNG。到时再评估是否改平台 `Bitmap` native component。v1 Linux 不受影响。

### 6.4 `PcmIo`

NSH `Sound` / `AudioPlayer` 面向文件与 GTK 媒体，不吃 20 ms PCM 环。

Linux v1 与 Android：

| 方向 | 实现 |
|---|---|
| 上行播放 | cpal 输出，16 kHz mono，从 `subscribe_pcm` 取帧；欠载插静音，**不准**排队超过 ~80 ms |
| 下行采集 | cpal 输入，重采样到 16 kHz mono，切 640 字节；`send_pcm_down` 满则丢 |

PTT：TSX 按住 → `session.ptt(true)` 且 `PcmIo` 开采集；松开两条都关。设备 PTT 期间本就静音上行，客户端不必 AEC。

Android：cpal 的 Oboe 后端（`cfg(target_os = "android")`）。NSH 0.9.0 在首个 `NshView` 创建时已把 VM 与 `Application` 写进 `ndk_context`，nshm 不再自建；`android_audio.rs` 只负责 `RECORD_AUDIO`——PTT 时用 `NshView` 的 Activity 弹 `requestPermissions`。未授权时采集返回固定错误、只记一次日志；授权后 200 ms media watchdog 自动开流。

麦克风权限：Linux 走 PipeWire/Pulse；Android 的 `RECORD_AUDIO` 由 `nsh.json` `capabilities.webview.media: ["microphone"]` 让 `nsh package` 写进 manifest，首次 PTT 在 UI 线程 `requestPermissions`。授权前采集启动失败只记一次日志；授权后下一次 watchdog 自动开流。

---

## 7. 消费者与 `media`

nsh 进程是 **唯一** hop 对端，没有 WebRTC peer 计数。nshm 维护与 `DESIGN.md` §19 同语义的开关：

| 条件 | `media` |
|---|---|
| `LiveJpeg` 挂在树上且窗口可见 | `camera=true` |
| 正在 `still` | `camera=true`（固件暂停直播切 VGA） |
| 正在听现场（默认：已连接且未静音）或 PTT / 本机 play | `audio=true` |
| 上表消失超过 **10 s** | 对应轨 `false` |
| `still` 结束且没有其它相机消费者 | **立刻** `camera=false`，不走 10 s |
| 仅 health / look / drive / rgb | 不点亮相机或麦 |

`look`/`drive` 的 2 s 中继看门狗：nshm 在非零 `drive` 期间自己按 ≤2 s 续期；松手或窗口失焦发 `stop`。固件 10 s 仍是底线。

后台：Linux v1 不考虑最小化保活。窗口关闭 = `disconnect`。

---

## 8. UI（Linux v1）

窗口是相机 App 的骨架，不是调试面板的移植：

- 顶栏：设备名、连接点（`Online` / `Connecting` / `Offline`）、host/IP/RSSI 摘要、设置弹层（host 输入与连接/断开）。
- 预览是主内容，和操作条共用一张卡片：`LiveJpeg` 占满卡片上半。直播操作条：Mute / Snapshot（主按钮）/ 按住 PTT，不盖住画面。状态角标仍浮在画面上。拍照中在画面上显示「Capturing…」，直播 DMA 停。
- 宽屏（≥ 860 pt）：左预览卡片、右 380 pt 控制栏。窄屏：画面在卡片上半（高度不超过屏高 46%），操作条贴在画面下沿，控制栏在卡片下方并自行滚动。控制栏与预览互不覆盖。直播和快照都 `contain`：比例不一致时留黑边，不裁画面。
- 控制栏分段：`Pose`（偏航/俯仰滑条、Look/Home/Stop、按住 ◀▶ 驱动偏航速度、▲▼ 步进绝对俯仰）、`Light`（RGB 滑条、色块预设、Apply）、`Info`（Wi-Fi、信号、电量、姿态、相机/音频、UDP、uptime）。
- 快照 VGA 结果替换卡片上半的画面（`StillJpeg`，同样 `contain`，角标 `Still`）。下方操作条：Copy / Save / Close，不再盖一层。Copy 走 nshm `Still.copy`（系统剪贴板图像，GDK texture）。Save 走 nshm `Still.save`：系统保存对话框，用户选路径后 Rust 写原始 JPEG；取消为 `null`，不写盘。建议文件名 `stackchan-YYYYMMDD-HHMMSS.jpg`。不显示文件大小。

必须有：

- 连接状态：`link up/down`、设备 IP、RSSI、电量、姿态、`udp_rx` / drops（`Info`）
- host 输入（默认 `stackchan.local`）+ 连接/断开
- 俯仰滑条 5–85°；偏航滑条 −128–128°（**不是** 360° 圆周，见 `DESIGN.md` §17）。滑条是草稿，点 Look 才发 `look`；连接成功后把俯仰滑条与 Drive 指示器按设备当前俯仰同步一次，之后 health 姿态只读显示，不再写回滑条
- 按住偏航/俯仰连续转（可同时），松开对应轴即停该轴，双轴都松则 `stop`
- `home`
- RGB
- PTT 按钮（按住）
- 静音听筒
- 快照按钮、VGA 回看、复制到剪贴板、原生对话框保存 JPEG

不移植 `viewer.html` 的 WebRTC 信令。不在 v1 做虚拟摇杆美化以外的动画。

---

## 9. `host/` 调试角色

抽出后行为不变：

```
stackchan-host serve [--device] [--bind]
stackchan-host health|look|…   # 仍只打 HTTP，禁止自己 hello
```

用途：无 NSH 时的浏览器查看器、CLI、PCM 诊断（`capture`/`play`）、WebRTC 回归。

冲突：nsh app 与 `serve` 对同一设备 = 第二次 `hello` 踢第一次。文档与 UI 写明「先停掉另一端」。

CLI 不改成直连 hop。

---

## 10. Android

同一 `app/` + 同一 nshm；`nsh package --target android` 出 `.apk`（debug key，arm64-v8a + armeabi-v7a）。

```sh
# SDK: platforms;android-35、build-tools;35.0.1、platform-tools、ndk;27.2.12479018
# cpal 的 Oboe 后端用 cc-rs 编 C++；cc-rs 找不到 NDK 的带版本 clang，需显式给 CC/CXX。
NDK=$ANDROID_HOME/ndk/27.2.12479018
BIN=$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin
env "CC_armv7-linux-androideabi=$BIN/armv7a-linux-androideabi26-clang" \
    "CXX_armv7-linux-androideabi=$BIN/armv7a-linux-androideabi26-clang++" \
    "CC_aarch64-linux-android=$BIN/aarch64-linux-android26-clang" \
    "CXX_aarch64-linux-android=$BIN/aarch64-linux-android26-clang++" \
    nsh package --target android
```

- hop/Session/`LiveJpeg`/`PcmIo` 全部编进 `libnsh.so`；PCM 用 cpal/Oboe，不是 `AudioTrack` 手写 JNI。
- Oboe 的 C++ 运行库（`libc++_static` + `libc++abi`）由 nshm 的 `build.rs` 静态并入 `libnsh.so`；APK 不带 `libc++_shared.so`（NSH 的链接行不加 C++ 运行库，漏了会在 `System.loadLibrary` 报 `__cxa_pure_virtual`）。
- 发现：不要假设 mDNS；设置里的 IP 是主路径。
- 权限：`INTERNET`、`ACCESS_NETWORK_STATE`（runtime 自带）、`RECORD_AUDIO`（nsh.json `capabilities.webview.media`）；首次 PTT 弹系统授权。
- `nsh package` 不收 `[package.metadata.nsh.android.permissions]`；`RECORD_AUDIO` 只能借 `webview.media` 声明。
- 生命周期：Activity 停 → 先 `media` 关再考虑是否 `disconnect`（以后拍板；默认倾向拆会话以免占 hop）。
- `ImageSrc::rgba` 的 PNG 绕路若掉帧，再加 Android `Bitmap` native view。

不做：前台服务、通知栏、锁屏控制。

---

## 11. 安全

与 hop 相同：明文 UDP，能进该 Wi-Fi 即有画面和麦。nsh 包不声明多余 capability。不打印 Wi-Fi 密码（配网仍是设备串口）。

---

## 12. 实现顺序（一步一提交）

1. **本文 + `DESIGN.md` 拓扑指针**（已提交）。
2. **抽出 `crates/stackchan-link`**（已提交）。
3. **`app/` mixed 骨架**（已提交）。
4. **`Session`**（已提交）：connect / 命令 / health。无画面也能 `look`。
5. **`LiveJpeg` + `media` 消费者**（已提交）。
6. **`PcmIo` + PTT**（已提交，Linux cpal）。
7. **TSX 控制面**（本步）：滑条、drive、RGB、快照、host 设置。
8. Android（另开）：权限、PcmIo、rgba 评估。

每步可运行：2 之后 debug `serve` 不能坏；4 之后无预览也能转头。

验证（叠加 `DESIGN.md` §16，nsh 侧）：

| 步 | 检查 |
|---|---|
| link 抽出 | `cargo test --manifest-path crates/stackchan-link/Cargo.toml`；`host` 原 loopback 行为仍过 |
| serve 回归 | 抽出后 `stackchan-host serve` 仍能 WebRTC + CLI |
| 连接 | nsh 连 `stackchan.local`，health 1 Hz 更新 |
| 互踢 | nsh 与 `serve` 先后启动，后者占会话，前者 `health` 变空 |
| 画面 | `LiveJpeg` 动；限速时控制仍通 |
| 快照 | VGA JPEG，拍完直播恢复 |
| 姿态 | 同 §16 夹角与 drive 停 |
| 关窗 | 进程退出后设备停头、深空闲 |
| PTT | 喇叭有声；松手静音；上行在 PTT 时静 |

开发命令（落地后写入 `AGENTS.md`）：

```bash
cargo test --manifest-path crates/stackchan-link/Cargo.toml
cargo test --manifest-path host/Cargo.toml
nsh check app
nsh run app --target linux
```

---

## 13. 风险

- **tokio × NSH**：engine 线程 `block_on` 会卡 UI。所有 hop I/O 只在 link runtime。
- **cpal 设备选择**：默认输出可能不是扬声器。v1 用系统默认；失败在 UI 显示 `audio`。
- **GTK + cpal**：已知可共存；若 GL 上下文线程冲突，把播放放到 cpal 回调内拷贝环形缓冲，解码仍在 tokio。
- **JPEG 解码 CPU**：QVGA ~6 fps 远小于一核；VGA 快照一次性。
- **`.local` on Android / 无 Avahi 的 Linux**：Android 12+ 走系统 resolver 的 one-shot mDNS；旧版、VPN 默认网络或 AP 过滤组播时失败。必须允许 IP。
- **第二 `hello`**：用户同时开查看器与 nsh 会「画面突然没了」。UI 提示，不在协议层加锁。

---

## 14. 文档对照

| 路径 | 角色 |
|---|---|
| `docs/DESIGN.md` | 设备 hop、固件、省电、debug HTTP/WebRTC |
| `docs/NSH-APP.md` | 本文：NSH 客户端 |
| `DEBUG.md` | 烧录与工具链 |
| `crates/stackchan-link` | hop 客户端 |
| `app/` | NSH mixed app（`Session`；画面下一步） |
| `host/` | 调试中继 |
