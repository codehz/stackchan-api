# Stack-chan 远程摄像头设计

状态：v2 hop 已落地。专用客户端见 [`NSH-APP.md`](NSH-APP.md)（设计已拍板，未实现）。

设备 hop 是 `link`（单个 UDP 3232：`SCN1` 二进制控制 + 媒体）。产品壳是 NSH app（直连 hop）。`host/` 仍提供浏览器 WebRTC 与 CLI，仅调试。v1 设备 HTTP/MJPEG/WebSocket 已删除，不双栈。

---

## 1. 目标

把官方 **M5Stack CoreS3 + StackChan 底座（SKU K151）** 做成局域网内可远程看、可远程转头、可对讲的设备。

设备同时只跟 **一个 hop 对端** 说话：NSH 客户端或调试中继 `host serve`（后 `hello` 踢先到者）。同一个 UDP 3232 上跑二进制控制与媒体（过期即丢）。浏览器、curl 只打调试中继，不直连设备。

成功标准（v2，受信局域网、一个人操作时）：

- 串口配好 Wi-Fi 后，hop 对端能解析 `stackchan.local`（或 host/`--device`）并维持一个会话。
- 产品路径：Linux NSH 窗口看到约 320×240 持续画面，并能拉一张 **VGA 640×480 q95** JPEG 快照（拍照时暂停直播，拍完恢复 QVGA 直播）。调试路径：电脑打开中继页，走 WebRTC VP8。
- 能绝对转头（偏航约 ±128°、俯仰 5°–85°），摇杆水平方向控制偏航速度、垂直方向控制绝对俯仰角；松手后偏航停转、俯仰保持，断线后头停。俯仰到限位即停，不 PWM 连转。
- 产品路径：NSH 里能听现场 PCM，按住 PTT 从喇叭出声。调试路径：在 **localhost 或 HTTPS** 下浏览器对讲；纯 HTTP 局域网页可以看/转头，对讲会被浏览器拒绝（见 §13）。
- 本机屏显示 IP / 姿态 / 电量，串口也能看到同一信息。相机热路径开启时背光常亮；无 DHCP IP 时 5 min 后关背光，拿到 IP 后改为 30 s 无本机串口/远程运动/RGB/PTT 则关背光。
- hop 对端无相机/音频消费者时，设备停 JPEG 采集与 PCM 上行；hop 会话结束时再关 RGB、舵机 VM EN，并允许 Wi‑Fi modem sleep。
- 调试中继上第二路浏览器能看画面，也能转头或对讲；并发后写覆盖。NSH 与 `serve` 不能同时占 hop。
- 设备↔对端的 JPEG/PCM 在 UDP 不可写或分片不齐时丢帧，不排队重发。

---

## 2. 非目标（v2）

| 不做 | 原因 |
|---|---|
| 设备上的 HTTP / MJPEG / WebSocket | 无法打断在途 TCP，丢帧不可控；WebRTC 不适合 `no_std` |
| 外网 / NAT / 云中继 / STUN / TURN | 拓扑仍是受信局域网；ICE 只用 host candidate |
| 默认 TLS | Web 是调试入口；mkcert/caddy 写 README。NSH 客户端绕开 HTTPS |
| 鉴权、配网 AP、captive portal | 串口写 NVS；能进该 Wi-Fi 即有权限 |
| 多 hop 对端同时连设备 | 设备只伺候当前一个会话；浏览器扇出只存在于调试中继 |
| 远程/完善的 home 标定 UI | 用官方默认零点；标定推迟 |
| microSD 录像、OTA | 未选入 |
| 表情脸、工厂固件兼容、M5 Stackchan App | 替换工厂固件，不是插件 |
| 机内脚本 VM / 语言 | 只锁 handler |
| 设备侧 H.264/Opus/WebRTC | 设备只出 JPEG + PCM16 |
| 触摸手势 / 点亮 | 灭屏后不靠 FT6336U；串口或远程 look/drive/rgb/ptt 才亮 |
| 有 hop 会话时开 Wi‑Fi PS | 控制 `look` 会拖到约 1 s 并丢大帧 |
| 机内 INA226 电流 | 未接线；省电效果靠桌面电流计/电池时间验证 |

相关但不同的工程：[stackchan-kai](https://github.com/andymai/stackchan-kai) 同硬件、同 embassy 路线，产品是桌宠/表情 + 可选语音 sidecar。可参考 BSP 与驱动，不 vendoring 其产品层。

---

## 3. 已拍板决策

| 项 | 选择 |
|---|---|
| 拓扑 | 设备 STA；**hop 对端主动连设备**（NSH app 或 `host serve`）；设备不对外提供浏览器协议 |
| 设备媒体 | UDP JPEG 分片 + UDP PCM16；发送阻塞或缺片 → 丢 |
| 设备控制 | UDP 3232，`SCN1` kind 4，单包二进制控制；协议只有版本 2，不协商、不回退 |
| 设备媒体口 | 同一个 UDP 3232 套接字（控制与媒体共口） |
| 对端 | 同时只一个会话（= 最近 `hello` 的源地址）；新 `hello` 踢旧；10 s 无控制或断开则 `stop` + 关 PTT + 深空闲（§19） |
| 产品壳 | NSH mixed app（Linux v1，Android 后做）：TSX + nshm，直连 hop。见 [`NSH-APP.md`](NSH-APP.md) |
| 调试中继 | `host/` Rust：webrtc-rs + VP8(oxideav-vp8) + Opus(opus-pure) + axum；抽出后依赖 `stackchan-link` |
| 中继 HTTP | `0.0.0.0:8080`，`/v1/...` 形状沿用 v1 JSON |
| 画面（NSH） | JPEG → RGBA，不经 VP8 |
| 画面（浏览器） | WebRTC VP8；快照仍是 JPEG |
| 音频（NSH） | 16 kHz PCM16 直出/直入 |
| 音频（浏览器） | WebRTC Opus 双向；PTT 才把下行 PCM 送给设备 |
| ICE | host only，一次 SDP，不 trickle，无 STUN/TURN（仅调试 WebRTC） |
| 发现 | 默认 `stackchan.local`；NSH 设置与 `--device` 可改；走 OS 解析器 |
| CLI | `stackchan-host` 子命令打中继 HTTP，不直连设备 |
| 运动 | `look` 为姿态权威；`drive` 为偏航目标 PWM 速度 + 绝对俯仰目标；位置/速度变化由固件加减速插补，俯仰夹紧 5°–85° |
| 配网 | USB 串口 → NVS，无 AP |
| 鉴权 | 无。威胁模型 = 受信局域网 |
| 并发 | 调试中继侧多路可看可转；后写覆盖，无控制锁。NSH 一进程一台设备 |
| 本机屏 | 状态 HUD，不预览、不画脸；相机热路径常亮；无 IP 时 5 min、有 IP 后 30 s 关背光 |
| 脚本 | 不跑 VM；固件 handler 不变；主机脚本 = 中继 HTTP 客户端或 NSH |
| 运行时 | 固件 embassy + esp-hal + esp-radio；`stackchan-link` / 中继 tokio；NSH engine + 独立 tokio Runtime |
| 省电 | hop 对端按消费者开关 `media`；无会话 = 深空闲 |

实现时自行敲定、不另开设计讨论的默认：

- 中继资源前缀 `/v1/`。
- mDNS：`stackchan.local`，`_stackchan._udp` SRV 端口 **3232**；TXT `udp=3232`。源端口非 5353 的 one-shot 查询按 RFC 6762 §6.7 回 legacy 单播（Android `getaddrinfo()` 解析 `.local` 依赖这点）。
- 角度 API 用浮点度，固件内部再换成官方 0.1° 单位。
- RGB、运动、PTT 互不互斥；并发后写覆盖。
- 协议 crate：`crates/stackchan-proto`，`no_std`，固件与 `stackchan-link` 共用。hop 会话不进 proto。
- 固件 `rust-toolchain.toml` 仍只在 `firmware/stackchan/`；host / link / nshm 用稳定/本机工具链，不进 esp workspace。

---

## 4. 硬件事实（实现必须遵守）

来源：[M5Stack StackChan 文档](https://docs.m5stack.com/en/StackChan)、Arduino Servo 例程、StackChan-BSP。

| 部件 | 事实 |
|---|---|
| SoC | ESP32-S3 240 MHz，16 MB Flash，8 MB PSRAM |
| 摄像头 | GC0308，最大 640×480；官方常用 QVGA 320×240，帧缓冲在 PSRAM |
| 显示 | 2.0" 320×240 ILI9342，触摸 FT6336U |
| 舵机总线 | SCSCL，UART1 1 Mbps，TX=G6，RX=G7 |
| 偏航 | SCS0009 id=1；位置约 −128°…+128°（相对零点）；可切 PWM 连续转 `rotateX`，速度 −1000…1000 |
| 俯仰 | SCS0009 id=2；建议 **5°…85°**，极端角会堵转损坏；无连续转 |
| 零点 | 官方默认 raw：yaw 460，pitch 620；官方固件写自己的 NVS 键，本固件用自己的命名空间，不读取工厂标定 |
| 舵机供电 | PY32 扩展芯片 IO1 `VM_EN`，I2C 默认 0x6F |
| RGB | WS2812C ×12，经 PY32 |
| 麦/喇叭 | ES7210 双麦 + AW88298 I2S 1W |
| 电源 | AXP2101 + 底座 550 mAh，INA226 @ 0x41 可看底座电流 |
| USB | 底座 USB-C 优先（避免调试时头突然转）；下载模式按 RST 3 秒 |

官方安全说明：不确定电机是否受控时不要用手扳；Y 轴不要顶死。

位置换算（BSP）：`raw = zero + angle_0_1deg * 16 / 5 / 10`（一步 0.3125°），raw 夹在 0…1000。

---

## 5. 系统结构

```mermaid
flowchart LR
  subgraph clients [LAN 客户端]
    Nsh[NSH app Linux]
    Browser[浏览器 WebRTC 调试]
    Cli[stackchan-host CLI]
  end

  subgraph nshNative [app/ext/stackchan-native]
    Session[Session]
    Jpeg[LiveJpeg]
  end

  subgraph linkCrate [stackchan-link]
    Device[Device]
  end

  subgraph host [调试 host/]
    Http[axum /v1]
    Rtc[webrtc-rs VP8/Opus]
  end

  subgraph fw [固件 embassy]
    Hop[UDP :3232 控制 + 媒体]
    Handlers[命令 handler]
    Cam[JPEG]
    Motion[舵机 SCS]
    Audio[I2S PCM]
    Hud[LCD HUD]
    Serial[串口 CLI]
    Net[esp-radio STA]
  end

  Nsh --> Session
  Session --> Jpeg
  Session --> Device
  Browser -->|SDP 与 /v1 控制| Http
  Browser -->|RTP| Rtc
  Cli --> Http
  Http --> Device
  Rtc --> Device
  Device -->|UDP SCN1| Hop
  Hop --> Handlers
  Hop --> Audio
  Cam --> Hop
  Handlers --> Motion
  Handlers --> Audio
  Serial --> Net
  Net --> Hop
  Motion --> Hud
  Net --> Hud
```

模块边界：

| 模块 | 职责 | 不做什么 |
|---|---|---|
| `bsp` | CoreS3 电源、PY32、LCD、GC0308、SCS、I2S、INA226 | 协议 |
| `motion` | 零点、夹角、位置/PWM 模式切换、`look`/`drive`/`stop`/`home` | 网络 |
| `camera` | 采集 + JPEG；发布最新完整帧 | 套接字 |
| `audio` | 16 kHz PCM 环；PTT 门 | 编解码 |
| `link` | UDP 3232 二进制控制 + 媒体；把帧打成 `stackchan-proto` | 驱动、HTTP |
| `provision` | 串口行协议、NVS Wi-Fi | 配网 UI |
| `hud` | 只读渲染上述状态 | 输入 |
| `stackchan-proto` | 帧头、控制体编解码（`control`）、端口常量 | I/O、会话 |
| `stackchan-link` | hop 客户端：hello/重试/拼 JPEG/PCM | HTTP、WebRTC、NSH |
| `host` | 调试：转码、WebRTC、HTTP、CLI | 固件 HAL；抽出后不内嵌会话状态机 |
| NSH `app/` | 产品壳：预览、运动、PTT | hop 字节 |

未来机内脚本：新模块调用 `motion`/`camera`/`audio` 的 **同一函数**，禁止经 UDP 自环。

双核：核 0 跑 embassy 网络 + link；核 1 跑摄像头 DMA/JPEG 与舵机时序。I2S 与 Wi-Fi 共存是已知风险，见 §16。

调试中继进程：一个 `stackchan-host serve` 对一台设备。多浏览器 = 多条 PeerConnection，**只编码一次** VP8/Opus，扇出 RTP。NSH app 自己占 hop，不经该进程。

---

## 6. 设备协议（私有 hop）

仅中继说这套协议。无 TLS、无 token。端口：UDP **3232**（控制与媒体同口）。

### 6.1 会话

1. 中继解析 `stackchan.local`（或 `--device`）后，把 `hello` 发到设备 `<ip>:3232`。**会话 = 这条数据报的源地址**（`ip:port`）；源端口 0 直接丢。
2. 已有会话时收到别处的 `hello`：固件关掉旧的（`stop` + 关 PTT + 媒体关），**不**走深空闲（VM EN / RGB / Wi‑Fi PS 保持），再登记新源地址，避免抢连时舵机掉电。
3. 固件把媒体发到 **该源地址**（中继发 `hello` 的那个源端口）；只认这个目的地。`hello` 无额外字段。
4. 10 s 收不到会话的控制数据报、或 Wi-Fi 掉线：`stop`、关 PTT、停媒体、进入深空闲（§19）。
5. 未 `hello` 成功前不发媒体。`hello` 本身**不**打开相机/音频；由中继随后发 `media`。

控制帧：一个 `SCN1` 数据报（kind 4），负载是**二进制**控制体，**没有**长度前缀。协议只有一个版本：包头 byte 5 = `3`（`CONTROL_VERSION`），`0` 是已删除的 JSON 旧版，永不接受；不协商、不回退。单包负载 ≤ **65** 字节（tag + `id` + 字段），整包 ≤ 77 字节。请求必须有 tag 和 `id`（u32 LE）；回复回同一 `id`。整数小端，`f32` 为 IEEE‑754 小端且必须有限，`bool` 只允许 0/1，保留位必须 0，整包必须正好用完。字段编码以 `crates/stackchan-proto/src/control.rs` 为准。

版本不匹配只认两种固定握手信封（body 恰好 `tag + id`，5 字节）：`0x01` hello 与 `0xFE` 版本不匹配。收到异版本 hello 回一个 17 字节 `0xFE`（包头 byte 5 是设备自己的版本），不唤醒、不抢占会话、不改任何会话状态；中继收到 `0xFE` 本轮握手立即失败，日志记 `control version mismatch: relay=<local>, device=<remote>`。任何不兼容改动都抬 `CONTROL_VERSION`，不存在两个版本并存。

重试：中继每 **400 ms** 原样重发未回复的同一条包（字节与 `id` 都不变）；`hello` 同样重发，直到收到同 `id` 的 health 回复或 3 s 超时。固件对会话内**重复 `id`** 直接重发缓存的响应，不重复执行硬件动作（`look` 在途时尤其重要）。坏包、异版本包、尾字节直接丢，会话保持；非会话地址来的非 `hello` 命令一律丢弃、不回复。已知请求 tag 但参数被截断（`id` 已完整）→ 只向会话回 `0x83 cmd`，不 dispatch、不续期、不进重试缓存。

### 6.2 命令

| tag | 命令 | `id` 之后的字段 | 语义 |
|---|---|---|---|
| `01` | hello | （无） | 建立/替换会话（源地址即媒体回程）；回复 health 体 |
| `02` | health | （无） | 回复 health 体 |
| `03` | look | `yaw_deg:f32`, `pitch_deg:f32`, `speed:u16` | 绝对姿态 |
| `05` | stop | （无） | 停转 |
| `06` | home | （无） | `look(0, 45)` |
| `07` | rgb | `r:u8`, `g:u8`, `b:u8` | 12 灯同色；通道为 sRGB 8-bit，固件 EOTF 成线性后再写入 PY32 RGB565 |
| `08` | ptt | `on:bool` | 开/关下行喇叭；开时静音上行 |
| `09` | media | 位图 `u8`：bit0 camera、bit1 audio | 打开或关闭对应热路径 |
| `0A` | still | （无） | 暂停直播 DMA，临时切到 VGA，编一张 640×480 q95 JPEG，再恢复直播分辨率；回复 ack |
| `0B` | drive | `yaw_vel:i16`, `pitch_deg:f32` | 偏航目标 PWM 速度 + 绝对俯仰目标（固件做加速/减速插补） |

回复：

| tag | 回复 | 字段 |
|---|---|---|
| `80` | ack | （无） |
| `81` | pose | `yaw_deg:f32`, `pitch_deg:f32`, `spinning:bool` |
| `82` | health | 见下 |
| `83` | error | `code:u8`：1 cmd、2 servo、3 rgb、4 camera、5 audio、6 rate_limited（保留值，固件不再发送） |
| `90` | health 事件 | 同 health，无 `id` |

`look` 的 `speed` 在线上必填：中继缺省补 500（`DEFAULT_LOOK_SPEED`），固件不猜。`yaw_deg` 夹到 [−128, 128]，`pitch_deg` 夹到 [5, 85]。超出仍成功，响应带夹紧后的 pose。

`drive` 的 `yaw_vel` 是偏航的**目标** PWM 速度（−1000…1000），固件以 4000/s 的斜率把当前 PWM 命令推向目标（0→1000 约 250 ms）；连续到来的 `drive` 只改目标，斜率从当前值继续，不会跳变。`pitch_deg` 是绝对俯仰目标，固件夹到 [5, 85]，用位置模式轨迹跟随：最大 400 步/s（约 125°/s），先加速、中间匀速、再减速，新目标从中途的当前位置/速度续接。`yaw_vel = 0` 让偏航平滑减速到 0（保持 wheel 模式滑行），俯仰目标保持不变；显式 `stop` 才立即把偏航 PWM 置 0 并把俯仰停在当前位置。`spinning` 在偏航 PWM 命令或目标非零时为 true。非零 `yaw_vel` 须在 10 s 内再次 `drive` 续期，否则固件看门狗 `stop`。`look` / `home` / `stop` 取消偏航驱动。`look` 的 `speed` 是位置轨迹的最大步/s（0 表示满速 1000）；`look`/`drive` 都不做命令限流。

偏航符号与 M5Stack 官方 StackChan 约定一致：`yaw_deg` 与 `yaw_vel` 正值都是机器人**左侧**（俯视逆时针），负值是**右侧**（顺时针）。`yaw_deg` 是相对出厂零点 raw 460 的绝对舵机角（`raw = 460 + 3.2·deg`），不是累计航向；PWM 连续转后读回的只是当前位置（raw 0…1000），不能当连续角度积分。PWM 方向位在 `GOAL_TIME` 的 bit 10，不是 bit 15。

`rgb` 的 r/g/b 与 HTML color picker 同空间（sRGB 编码）。WS2812 PWM 是线性光；固件按 IEC 61966-2-1 EOTF 转线性，再量化到 RGB565。中继原样转发，不改字节。

health 体：`uptime_ms:u64`、`present:u8`、`state:u8`，再按 `present` 从低位紧排存在的字段——bit0 SSID（`u8` 长度 1..32 + 原始字节）、bit1 IPv4（网络序四字节）、bit2 RSSI（`i16`）、bit3 battery_mv（`u16`）、bit4 pose（同 `81` 的三字段）。缺失项不占位：无任何字段时 body 15 字节，全满且 32 字节 SSID 时 65 字节。`state`：bit0 camera_ok、bit1 uplink、bit2 ptt、bit3 camera_power、bit4 audio_power、bit5 screen_on、bit6 servos。

固件在会话存活期间 **1 Hz** 推一条 `0x90` 事件（无 `id`）。中继用它刷新 `/v1/health`，不必轮询设备；收到 `0x82` 回复时同样刷新。

中继把上述二进制映射成 HTTP JSON，形状与以前一致（角度一位小数，空值为 `null`，非 UTF-8 SSID 为 `"<non-UTF-8>"`）：

成功：

```json
{ "id": 1, "ok": true, "pose": { "yaw_deg": 0.0, "pitch_deg": 45.0, "spinning": false } }
```

失败：`{ "id": 1, "ok": false, "error": "servo" }`（error 即上面 `0x83` 的短码）。

`health` 示例（`hello`/`health` 的成功体也带 `id`/`ok`）：

```json
{
  "uptime_ms": 120000,
  "wifi": { "ssid": "home", "ip": "192.168.1.40", "rssi": -50 },
  "battery_mv": 3900,
  "pose": { "yaw_deg": 2.5, "pitch_deg": 44.0, "spinning": false },
  "camera": "ok",
  "audio": { "uplink": true, "ptt": false },
  "power": { "camera": true, "audio": true, "screen": true, "servos": true }
}
```

### 6.3 UDP 媒体

每个 UDP 数据报：

| 偏移 | 类型 | 含义 |
|---|---|---|
| 0 | 4 bytes | ASCII `SCN1` |
| 4 | u8 | `1` JPEG，`2` PCM 上行（麦→中继），`3` PCM 下行（中继→喇叭），`4` 二进制控制 |
| 5 | u8 | 控制协议版本（kind 4 为 `1`）；媒体恒为 0，非 0 直接丢 |
| 6 | u16 LE | 该类型的序号 |
| 8 | u16 LE | 分片下标，从 0 |
| 10 | u16 LE | 分片总数，≥1 |
| 12 | bytes | 负载，≤1200 |

PCM：16 kHz mono PCM16 LE，**恰好 640 字节 / 20 ms**，`frag_idx=0`，`frag_cnt=1`，禁止分片。

控制（kind 4）：单包，`seq=0`、`frag_idx=0`、`frag_cnt=1`，负载 5–65 字节二进制控制体（§6.1）。

JPEG：一帧一个 `seq`，按 1200 字节切开。中继按 `seq` 拼；缺任意片或乱序超时（建议 100 ms）→ **丢整帧**。新 `seq` 到达则丢弃未完成的旧帧。

发送规则：

- 固件：UDP 发送不可立即完成 → 丢这一帧（JPEG 整帧或这一包 PCM），不准排队。
- 中继→设备的 PCM 下行同样：不可写就丢。
- JPEG `seq` 与 PCM `seq` 独立，都允许回绕。

### 6.4 无控制锁

不做持有者 / TTL / 心跳锁。运动与 PTT **后写覆盖**。中继崩溃靠 10 s 无控制停头；非零 `drive` 另有固件 10 s / 中继 2 s 看门狗。

---

## 7. 中继 HTTP、WebRTC、CLI

基址：`http://<中继>:8080/`。无 TLS、无 token。绑定 `0.0.0.0:8080`。这是调试入口。产品 UI 是 NSH app（[`NSH-APP.md`](NSH-APP.md)），直连 hop，不走本节 HTTP。

### 7.1 查看器

`GET /` → `text/html` 单页。页内：

- `<video>` 走 WebRTC（见 §7.3）
- 虚拟摇杆 / 滑条：滑条 `look`；摇杆水平 = 偏航速度、垂直 = 绝对俯仰角，松开后偏航停、俯仰保持；连接成功后俯仰滑条与摇杆指示器按设备当前俯仰同步一次，之后不再跟随
- PTT：`getUserMedia` 接到 PeerConnection 音频发送；非 secure context 时按钮禁用并提示
- RGB 色块
- 显示 health：姿态、电量、设备 IP、中继统计
- 拍照：`GET /v1/camera/snapshot`，页内显示 640×480 q95 JPEG（拍摄期间直播暂停）

Web 与 CLI 是调试入口。专用客户端是 NSH，打 hop，不经浏览器、不经 `/v1`。

### 7.2 HTTP 资源

角度单位：度，浮点。速度：整数 −1000…1000。

| 方法 | 路径 | 语义 |
|---|---|---|
| GET | `/v1/health` | 新鲜（≤3 s）的设备 health + 中继字段；过期或无会话 → 503 |
| GET | `/v1/camera/snapshot` | `image/jpeg` **640×480 q95**。中继发 hop `still`：固件暂停直播、切 VGA 拍一张、恢复 QVGA 直播。无相机消费者时先 `media camera=true`。等待上限 **8 s**（命令）+ **10 s**（拼帧）；失败 503 `"camera"`。直播缓存不再当作快照 |
| POST | `/v1/motion/look` | 原样转发 `look` |
| POST | `/v1/motion/drive` | `{ "yaw_vel": i16, "pitch_deg": f32 }`；原样转发，不合并、不限频 |
| POST | `/v1/motion/stop` | 原样转发 `stop` |
| POST | `/v1/motion/home` | 原样转发 `home` |
| PUT | `/v1/rgb` | 原样转发 `rgb` |
| POST | `/v1/audio/ptt` | `{ "on": true }` → 设备 `ptt`；关时丢弃下行音频 |
| GET | `/v1/audio/capture` | hop 上 PCM 的 `audio/wav`（16 kHz mono）。`?seconds=` 默认 2，范围 0.2–8 |
| POST | `/v1/audio/play` | 合成 PCM 下行（不经 Opus/麦）。`{ "kind": "sine"|"chirp"|"click", "hz", "end_hz?", "seconds", "amplitude" }`；开 PTT、20 ms 帧、结束关 PTT。`seconds` 0.2–8 |
| POST | `/v1/webrtc/offer` | 见 §7.3 |

不再提供 `/v1/camera/stream` MJPEG 和 `/v1/audio/ws`。

`POST /v1/motion/look`

```json
{ "yaw_deg": 0.0, "pitch_deg": 45.0, "speed": 500 }
```

`GET /v1/health` 在设备字段之外增加：

```json
{
  "relay": {
    "device": "192.168.1.40:3232",
    "connected": true,
    "udp_rx_fps": 8.0,
    "webrtc_peers": 1
  }
}
```

设备不可达，或最近一次设备 health（1 Hz 推送或 `hello`/`health` 回复）超过 **3 s**：`503`，body `{ "error": "device" }`，`Cache-Control: no-store`。查看器按 HTTP 状态显示 `link up/down`，失败不保留上次字段。

中继 **5 s** 收不到控制 UDP（媒体不算）拆会话（设备重启/掉电常见半开连接）；解析与 `hello` 各超时 3 s（`hello` 每 400 ms 重发），随后每 2 s 重连。写接口 `Content-Type: application/json`。

中继对 `drive`：每个请求原样转发，不做 50 ms 合并或限频；平滑由设备固件的加减速插补完成。`yaw_vel` 非零且 2 s 内不再续期，中继先发 `stop`（设备 10 s 看门狗仍是底线）。浏览器页关闭应 `stop` + `ptt off`。

### 7.3 WebRTC

- 库：[`webrtc`](https://github.com/webrtc-rs/webrtc)（纯 Rust）。
- 视频：JPEG → VP8（oxideav-vp8），QVGA，设备出帧节奏（约 5–12 fps），不插帧。快照 JPEG 为 VGA，不进 VP8。
- 音频：PCM16 16 kHz ↔ Opus（opus-pure），20 ms。
- ICE：只放 host 候选。一次 offer/answer，不 trickle。
- 编码：全局一条视频轨、一条上行音频轨；每个浏览器一个 `PeerConnection`，共享同一 `TrackLocal`。
- 下行（浏览器→喇叭）：仅当该连接（或 CLI）处于 `ptt on` 时解码 Opus 并 UDP 发给设备。多个 PTT：后写覆盖。
- 回授：设备在 PTT 期间静音上行（已有行为）；中继不必再做 AEC。

`POST /v1/webrtc/offer`

```json
{ "sdp": "v=0...", "type": "offer" }
```

响应 `{ "sdp": "...", "type": "answer" }`。失败 503/400。

浏览器 PTT：`POST /v1/audio/ptt` 与开关发送轨一起做。松手两条都关。

### 7.4 CLI

同一二进制：

```
stackchan-host serve [--device stackchan.local] [--bind 0.0.0.0:8080]
stackchan-host health [--url http://127.0.0.1:8080]
stackchan-host look <yaw> <pitch> [speed]
stackchan-host drive <yaw_vel> <pitch>
stackchan-host stop
stackchan-host home
stackchan-host rgb <r> <g> <b>
stackchan-host snapshot [-o file.jpg]
stackchan-host capture [-o file.wav] [--seconds 2]
stackchan-host play [--kind sine] [--hz 1000] [--end-hz 4000] [--seconds 2] [--amplitude 0.2]
stackchan-host wifi show|set <ssid> <password>|clear [--port /dev/ttyACM0]
```

`serve` 必须在跑，CLI 子命令只打 `--url`，禁止再开一个 hop 会话（`hello` 会把 daemon 踢掉）。`wifi` 例外：它直接打开设备串口控制台，与 hop 无关，`serve` 可以继续运行。

发现：`--device` 默认 `stackchan.local`，用 OS 解析器（Linux 需 Avahi/`nss-mdns`；macOS 自带；Windows 无 Bonjour 时用 IP）。

### 7.5 原生依赖

host 编解码走纯 Rust（`oxideav-vp8`、`opus-pure`），`cargo build` 即可。不引入 libvpx / libopus / GStreamer。

---

## 8. 串口配网

USB-Serial-JTAG 行协议，回车结束，无密码。与 `esp-println` 日志可以共用口：命令以非日志前缀解析，建议提示符 `>`。

```
wifi show
wifi set <ssid> <password>
wifi clear
reboot
```

- `wifi set` 写入 NVS 后 **不自动连**，打印 `saved; reboot to apply`（避免半配置状态）。
- 固件私有记录格式（magic、长度、CRC-32）占用 `nvs` 分区首个扇区；不兼容 ESP-IDF NVS 格式，不读写工厂键。
- 启动：有凭据则 STA；失败则每 10 s 重试，HUD 显示 `wifi: retry`，UDP 3232 要等有 IP 才听。
- SSID/密码长度按 IEEE：SSID ≤ 32，密码 8–63。
- 无 `wifi set` 时设备不发 AP。

串口同时周期性打印 `ip=... yaw=... pitch=...`（1 Hz 足够），与 HUD 同源。本地 `look`/`drive`/`stop`/`home`/`pose` 仍走串口，不经中继。

host 提供上述命令的串口封装，不必进入 `espflash monitor`：

```bash
cargo run --release --manifest-path host/Cargo.toml -- wifi show
cargo run --release --manifest-path host/Cargo.toml -- wifi set <ssid> <password> [--wait-ip 20]
cargo run --release --manifest-path host/Cargo.toml -- wifi clear
```

- 不带 `--port` 时从 `/dev/ttyACM*`、`/dev/ttyUSB*` 自动选口。
- `set`/`clear` 默认在写入成功后发 `reboot`；`set` 默认等 HUD 的 `ip=` 行再退出（`--wait-ip 0` 只重启，`--no-reboot` 只写不重启）。
- 密码按行协议原样发送，可含内部空格，但不能有首尾空白；SSID 不能含空白（固件在第一个空格处切分）。
- 串口独占：`espflash monitor` 开着时先退出。

---

## 9. 运动状态机

```mermaid
stateDiagram-v2
  [*] --> Position
  Position --> Position: look / home
  Position --> Drive: drive yaw_vel≠0 或 pitch 变化
  Drive --> Drive: drive 续期（10 s 内）
  Drive --> WheelIdle: yaw_vel=0 / stop / 续期超时（偏航 PWM=0，保持轮式）
  Drive --> Position: look / home / 会话结束 / Wi-Fi 断开
  WheelIdle --> Drive: drive yaw_vel≠0
  WheelIdle --> Position: look / home / 会话结束 / Wi-Fi 断开
```

不变量：

- 俯仰永远位置模式，永远夹在 5°–85°，禁止 PWM 连转。
- `drive` 的偏航是目标 PWM 速度，俯仰是绝对目标；`yaw_vel = 0` 让偏航减速到 0，俯仰继续到目标。
- 所有位置/速度变化都由固件 20 ms 运动任务做加速限幅插补：位置轨迹限速（`look` 用 `speed`，`drive` 俯仰固定 400 步/s）、限加速度 1600 步/s²；偏航 PWM 限斜率 4000/s。中间命令只改目标，从当前设定点/速度续接。
- 舵机本身没有可写加速度寄存器（SCSCL 41 无定义，83 出厂加速度只读），所以阶梯式目标只可能靠软件插补消除。
- 非零 `yaw_vel` 10 s 无续期：看门狗 `stop`。
- Wi-Fi 断开或 hop 会话结束：走 `stop`。
- `stop` 立即生效：偏航 PWM=0，**保持轮式模式**（不切回位置环）。位置模式下的 `look` 轨迹被取消并读回当前角作为保持目标；俯仰读回并停在当前位置。切回位置并用「当前读数」当目标会把滞后角当 goal、time/speed=0 即全速追过去，表现为松手反向回弹。`look` / `home` 才把偏航 EEPROM 限位写回并进入位置模式。
- 舵机总线 Uart/Timeout：重新断言 PY32 VM EN；若舵机确实掉电，先轮询到 SCS0009 真正应答（上电后约 680 ms，不能只看 PY32 锁存），再重建 response level、位置模式与扭矩，然后重试原命令一次。
- 每次 `look`/`drive`/`stop` 都读回一次确认总线存活；总线已死则 `ok: false`，而不是假成功。
- 堵转：不做官方那套电流检测；靠俯仰夹紧。文档警告手扳电机。

`home`：`look(0, 45)`，不是重写零点。

**不做舵机命令限流**：`look`、`drive`、`home` 都立即接受并只更新轨迹目标；固件内部 20 ms tick 才写总线，命令本身不读/写总线之外的额外操作（`drive` 保留一次存活读）。`stop` 永远立即执行。`ErrorCode::RateLimited`（6）保留在线上枚举里兼容旧中继，但新固件不再返回。

---

## 10. 摄像头

- 直播分辨率 **320×240**（QVGA subsample）。快照临时切 **640×480**（GC0308 1:1 subsample）q95 4:2:0，拍完恢复。
- 传感器输出 **YUV422（YUYV）**；JPEG 直接吃 Y/Cb/Cr，省掉 RGB565→RGB888（VGA 约 166 ms）和编码器的 RGB→YCbCr。编码输入大小从 921 KB 降到 614 KB。
- 分辨率切换只写窗口/子采样寄存器（不软复位、不改 PCLK），约 5 ms；完整 `init` 的复位+settle 约 300 ms。PCLK 固定 1/2（0x28 bits6:4 = 1）：运行时改分频会让 GC0308 的 SCCB 从机挂死。
- 帧缓冲在 PSRAM，双缓冲。核 1 采集 + JPEG。
- 发布最新完整 JPEG 到共享槽；`link` 只取 latest，自己分片。慢网络不得在固件里排队多帧。
- 目标 **5–12 fps**，JPEG 跟不上就降帧。
- LCD **不**接摄像头预览。

JPEG 来源（实现：GC0308 YUV422 → 软件 baseline JPEG，快照 4:2:0）对外不变。

---

## 11. HUD

320×240 文本/色块，约 2 Hz 刷新：

- 第 1 行：`stackchan` + IP 或 `no-ip`
- 第 2 行：SSID / RSSI 或 `wifi: retry`
- 第 3 行：`yaw / pitch` + `SPIN` 标记
- 第 4 行：电量 mV 或 `%`（AXP 能读则读）
- 第 5 行：`cam ok|fail` `mic ok|fail`；有 hop 会话时加 `link`

相机热路径开启时背光强制常亮。仅当相机已关（省电）才允许灭屏：无 DHCP IP 时超时 **5 min**（避免启动竞态在地址出现前灭屏）；拿到 IP 后距上次**本机串口命令**或远程 `look`/`drive`/`stop`/`home`/`rgb`/`ptt` **30 s** 关掉 AXP BLDO1 与 DLDO1，并停止 HUD SPI。逻辑轨 BLDO2 保持。不接触摸唤醒。串口 1 Hz 行在灭屏后仍打印。

---

## 12. 脚本 ABI

不解释任何脚本。稳定命令名：

`health` `snapshot` `look` `drive` `stop` `home` `rgb` `ptt` `media` `still`

- 机内（若做）：调用与 `link` 相同的 Rust 函数，禁止再发明角度单位。
- 主机：调试中继 HTTP 客户端，或 NSH `Session`；都不是给第三方的 hop 说明书。
- 设备控制帧是私有二进制 hop，不承诺给第三方。

---

## 13. 安全与隐私

- 威胁模型：攻击者已在同一 Wi-Fi。无认证、无加密。画面和麦克风对中继所在网明文（设备 hop 亦然）。
- 不在文档或日志里打印 Wi-Fi 密码。
- 不提供公网绑定、STUN、TURN。
- 默认 HTTP。浏览器 `getUserMedia` 仅 HTTPS 或 localhost。README 写 mkcert/caddy；没证书时手机能看不能说。接受。
- 麦克风在中继有 WebRTC 音频消费者且非 PTT 时上行——产品行为；HUD 在有 link 时应能看出连接。

---

## 14. 失败与容量

| 事件 | 行为 |
|---|---|
| STA 掉线 | 会话结束；`stop`；关 PTT；深空闲；重连后再听 |
| 10 s 无控制 UDP（会话结束） | `stop`；关 PTT；停媒体；深空闲（关相机轨、编解码器睡眠、RGB 灭、VM EN 关、Wi‑Fi PS 开） |
| 中继进程死 | 同 10 s 无控制 UDP |
| 摄像头 init 失败 | health `camera=fail`；不发 JPEG；运动/音频仍可用 |
| I2S 失败 | health 标记；不发 PCM |
| 舵机总线无应答 | 先重新使能 PY32 VM EN 并重建舵机状态；仍无应答则 `look`/`drive`/`stop` 失败。启动时回读 VM EN，写未锁存即报错 |
| UDP 不可写 / JPEG 缺片 | 丢该帧；不重传 |
| 中继 VP8 编码失败 | 记日志，跳过该帧 |
| 内存（设备） | 禁止为慢对端堆积 JPEG |

容量假设（单设备、2.4 GHz）：1 条设备 hop + 中继侧 2 路 WebRTC。不承诺 ≥3 路高帧率。JPEG 典型 8–20 KB @ QVGA q60，UDP 约 8–17 个分片/帧；VGA q95 快照约 50–120 KB，约 40–100 个分片。

---

## 15. 实现顺序

在现有树上演进，一次切掉设备 HTTP：

1. `crates/stackchan-proto`：UDP 头、控制体编解码、端口常量；host 侧单测分片拼装/缺片丢帧。
2. 固件 `link` 替换 `http::spawn`：单个 UDP 3232 套接字（二进制控制 + 媒体）；接上现有 handler / `camera::latest` / `audio` 环。
3. 删 `picoserve`、`http.rs`、查看器 HTML；mDNS SRV=3232。
4. `host/`：`serve` 连设备、转发 `/v1` 运动/health/snapshot。
5. host：JPEG→VP8、PCM↔Opus、`/v1/webrtc/offer`、查看器页。
6. CLI 子命令。
7. 串口 CLI 与 HUD 的 `link` 标记。
8. 省电：`media` 命令、中继消费者/宽限、ALDO3 与背光、深空闲 VM EN / Wi‑Fi PS。

依赖方向：`link` → handler traits ← `motion`/`camera`/`audio`。禁止 `bsp` 引用协议。host 只依赖 `stackchan-proto`，不依赖固件 crate。

---

## 16. 验证

不写设备上的自动套件也能合入，但每步要有可重复检查：

| 步 | 检查 |
|---|---|
| 配网 | `wifi set` → reboot → HUD/串口出现 DHCP IP；`wifi clear` 后不再连 |
| 发现 | 同网 `ping stackchan.local`；`stackchan-host serve` 能连上 |
| 设备 HTTP 已死 | `curl http://DEVICE/` 失败（连接拒绝或非 HTTP） |
| 快照 | `stackchan-host snapshot -o x.jpg` 能被看图软件打开 |
| 流 | 浏览器打开中继 `/` 画面动；第二标签也能看；故意限速中继时画面卡顿但不把控制 POST 打爆 |
| 丢帧 | 中继侧统计可见缺片/丢帧；设备核 0 不因媒体阻塞 `look` |
| 姿态 | `look` yaw ±90、pitch 5 与 85；请求 pitch 0 或 90 时实际停在 5/85 |
| 连续转 | `drive` 偏航持续转、`pitch_deg` 跟随摇杆；速度指令跳变时偏航平滑加/减速、无电流锁死声；松手 `yaw_vel=0` 后头平滑停、俯仰保持；杀中继后 2 s `stop`；`drive` 后不再续期，10 s 内自动停；俯仰顶到 5°/85° 后不再堵转 |
| 抢连 | 第二个 `serve` 踢掉第一个；设备只向新对端发 UDP |
| 设备重启 | 运行中复位设备：查看器 3 s 内变 `link down`，health 变 503；设备重新入网后中继自动重连，不需重启 `serve` |
| 掉电恢复 | 运行中重新上电舵机（或 PY32 复位）后，下一次 `look`/`stop` 自动恢复，不需要重启固件 |
| 音频 | localhost 打开页能听现场；PTT 喇叭有声；松手静音 |
| 非 HTTPS 手机 | 能看能转头；PTT 禁用 |
| RGB | `PUT /v1/rgb` 灯变，不破坏运动 |
| 回归 | `DEBUG.md` 的 USB 烧录路径仍可用 |
| 省电 | `serve` 无浏览器时 health `power.camera=false`；打开查看器后出画；关标签约 10 s 后相机再睡 |
| 快照唤醒 | park 后 `snapshot` 约 1 s 返回 **640×480 q95 4:2:0** JPEG。enable 先重写 AXP `LDO_ONOFF` 恢复相机三路轨；失败才 503。中继 `media` 单飞，不在 200 ms watchdog 里叠命令 |
| 灭屏 | 无相机：无 IP 时 5 min / 有 IP 后 30 s 不遥控则背光灭；`look` 或串口 `pose` 背光亮；打开 WebRTC 背光保持 |
| 深空闲 | 停 `serve` 后 RGB 灭、舵机 VM EN 关；再 `serve` 后头回到断开前姿态（允许机械偏移） |

主机侧：`stackchan-proto` 分片；handler 用假 HAL 测夹角、PTT 门。

---

## 17. 风险

- **Wi-Fi + I2S + LCD_CAM DMA**：S3 上容易偶发毛刺或欠帧。缓解：音频 16 kHz 单声道、降 JPEG fps、核 1 专喂 DMA。UDP 丢帧优于 TCP 重传堆积。
- **UDP 分片丢一片即整帧没**：2.4 GHz 突发丢包会让有效 fps 低于编码 fps。接受；不要在设备上做 FEC。
- **embassy-net UDP 缓冲**：socket 元数据/payload 必须 ≥ 1280 字节，否则大分片发不出。
- **host 编解码**：纯 Cargo；跨平台不再依赖系统 libvpx/libopus。Windows 无 Bonjour 时仍以 `--device IP` 为主。
- **GC0308 JPEG 质量/驱动成熟度**：对外仍是 JPEG，驱动可换。
- **官方 yaw 位置不是真 360°**：超过 ±128° 必须 `drive`，查看器不能把水平速度当成绝对角。
- **无标定**：若机械零点偏了，`home` 不正对。接受。
- **明文麦克风**：局域网内能打到中继的人可听。接受。
- **GC0308 park 后 SCCB**：停 DMA 1–2 min 后从机 NACK，直到 AXP `LDO_ONOFF` 被重写（相机三路轨）。enable 自己做这次写入；hello **不开**相机。失败仍只脉冲一次 ALDO3。
- **编解码器睡眠**：对仍在跑的 I2S TX 写 ES7210 reset / AW88298 PWDN 会欠载循环。`audio=false` 先停 TX/RX DMA，再 AW88298 `0x04=0x4003`（PWDN=1，I²C 仍可读）+ ES7210 reset。`audio=true` 先恢复时钟再 init。
- **舵机 VM EN**：机械上断电不垂头；重上电后 goal 丢失，hello 后 `look` 上次姿态，角度允许和断电前有偏移。
- **Wi-Fi 省电 / AMPDU**：STA 必须在 `esp_wifi_start` 后再关 Power Save；与 GL-MT3000 组合时关闭 AMPDU RX/TX，否则大帧/突发仍会丢。这与传输层无关，link 替换后仍要保持。

---

## 18. 文档与代码对照

| 路径 | 角色 |
|---|---|
| `docs/DESIGN.md` | 本设计（hop / 固件 / 调试中继权威） |
| `docs/NSH-APP.md` | NSH 产品客户端 |
| `DEBUG.md` | 工具链与烧录，不写产品行为 |
| `crates/stackchan-proto` | 设备 hop 编解码 |
| `crates/stackchan-link` | hop 客户端（`Device`） |
| `firmware/stackchan` | 固件 |
| `host/` | 调试中继 + CLI |
| `app/` | NSH mixed app（骨架） |

## 19. 省电

目的：hop 对端按需出现（NSH app 打开时、调试 `stackchan-host serve` 运行时），设备常态是**无会话深空闲**；会话内也不要一直 JPEG + I2S + 背光，桌上无人看时关屏。

### 19.1 谁判定空闲

设备不知道浏览器。中继维持 hop 会话 ≠ 有人在看。会话是短时活动态，不是常驻连接：

- NSH app：打开时 `hello`，关窗/退出即断；设备 10 s 后入睡。
- `stackchan-host serve`：仅调试。它每 **4 s** 发一个 `Health` 控制包续会话，所以开着 `serve` 设备不会进深空闲；调试完要停掉。

| 层 | 条件 | 行为 |
|---|---|---|
| 热 | WebRTC peer &gt; 0，或 snapshot/capture/ptt/play 进行中 | `media` 打开对应轨 |
| 媒体空闲 | 会话仍在，消费者消失超过 **10 s**（短会话通常直接结束，不经此态） | `media camera=false audio=false` |
| 深空闲（默认） | hop 会话结束 / Wi‑Fi 掉 / 10 s 无控制 UDP | 固件本地：媒体关 + RGB 0 + PY32 VM EN 关 + Wi‑Fi modem sleep |

**消费者（中继）**

- 相机：`webrtc_peers > 0`，或正在处理 `GET /v1/camera/snapshot`。
- 音频：`webrtc_peers > 0`，或 `GET /v1/audio/capture` / `POST /v1/audio/ptt` on / `POST /v1/audio/play` 进行中。
- `GET /`、`GET /v1/health`、`look`/`drive`/`stop`/`home`/`rgb` **不**点亮相机或麦。

宽限期 **10 s**：WebRTC 从 1→0、capture/ptt/play 结束后，对应轨保持开 10 s，抗重连抖动。

**snapshot 例外**：`still`（VGA 640×480 q95）→ 等 JPEG → 若没有其他相机消费者则**立刻** `camera=false`，不走 10 s。命令上限 **8 s**、拼帧 **10 s**；超时 503 `"camera"`。直播期间拍照会暂停 DMA，并在 VGA 与 QVGA 之间重新初始化 GC0308。

`media_pump` 在两轨都关时不应空转解码：无 JPEG/PCM 可订阅即可。

### 19.2 hop `media`

```json
{ "id": 7, "cmd": "media", "camera": true, "audio": false }
```

`camera` 与 `audio` 都必填。成功回 `{id,ok}`。上电失败：`"camera"` / `"audio"`。后写覆盖，无锁。

| 字段 | true | false |
|---|---|---|
| `camera` | 核 1 DMA+JPEG、UDP JPEG（轨保持） | 停 DMA/JPEG（轨保持，深空闲才断三路） |
| `audio` | PCM UDP 上行；I2S 时钟 + 编解码器 | 停上行与 I2S DMA；ES7210 reset、AW88298 PWDN=1 |

默认（`hello` 之后、尚未 `media`）：两轨都关。旧中继不发 `media` 则永远无画面——hop 私有，固件与 `host/` 必须一起更新。

PTT 在 `audio=false` 时失败 `"audio"`。中继先 `media audio=true` 再 `ptt`。

会话里 1 Hz `health` 照发（kind 4 数据报），不算消费者，不点亮屏。

### 19.3 深空闲（固件，无会话，默认态）

设备多数时间停在这里：开机后等 `hello`、NSH 关窗后、`serve` 停止 10 s 后。策略以这一段为优化目标，而不是会话内长期驻留。

在媒体空闲之上额外（仅当**没有** hop 会话，含等 `hello` 的空窗；peer replace 除外）：

1. `stop` + `ptt` 关（已有）。
2. 记住当前姿态（读失败则跳过恢复）。
3. RGB 全 0。
4. PY32 VM EN 关。机械不垂头；下次 `hello` 后 `enable_servo_power`，等 SCS0009 应答（约 680 ms）后重建扭矩/位置模式并保持当前姿态，再 `look(上次 yaw, pitch)`。偏移与冷启动同类，接受。会话按需出现，这段唤醒延迟换常驻功耗。
5. 相机三路供电断：ALDO3 `VDDCAM_3V3`（I/O + 20 MHz 晶振）、BLDO1 `AVDD`（模拟）、BLDO2 `DVDD`（数字核 + SCCB I/O）。GC0308 的 PWDN 在板上 10 k 下拉、未接 GPIO，只能靠断电进入 10 µA 级待机。`leave_deep_idle` 第一件事恢复三路，且早于任何别的 I²C；实测唤醒后相机能重新 init 并出帧。
6. `WifiController::set_power_saving` 打开 modem sleep。`hello` 成功立刻再走现有 `disable_power_save`。有会话期间禁止 PS。

媒体空闲（会话还在）以及第二路 `serve` 踢第一路：**不**关 VM EN、**不**关 RGB、**不**开 Wi‑Fi PS。新会话仍须再发 `media`。

深空闲保留关联（modem sleep），不是 deep sleep：ESP32‑S3 station 无法被 Wi‑Fi 从 deep sleep 唤醒，断关联就没有“随时 `hello`”能力。

### 19.4 屏幕

独立于 Wi‑Fi PS，绑在相机热路径上：

```mermaid
stateDiagram-v2
  [*] --> ScreenOn
  ScreenOn --> ScreenOn: camera=true（强制亮，无超时）
  ScreenOn --> ScreenOn: camera=false 且（无 IP 5min / 有 IP 30s）内串口或 look/drive/stop/home/rgb/ptt
  ScreenOn --> ScreenOff: camera=false 且上述超时
  ScreenOff --> ScreenOn: camera=true
  ScreenOff --> ScreenOn: 串口命令或 look/drive/stop/home/rgb/ptt
```

关屏：DLDO1（`VCC_BL`）+ AW9523 P1_7 boost 掉电，HUD 任务跳过 SPI。相机 AVDD/DVDD 与面板逻辑不随屏幕关；不 `ili9342` 全 sleep 重 init。关屏后 HUD 不再 2 Hz 轮询：等 `activity`/相机唤醒，每 30 s 读一次电池。

唤醒不接 FT6336U。

### 19.5 实现落点

| 层 | 改动 |
|---|---|
| `stackchan-proto` | `Command::Media { camera, audio }` |
| 固件 `camera` | 核 1 可暂停；enable 先 `reassert_power_rails`；SCCB 在独立任务；失败脉冲一次 ALDO3 |
| 固件 `audio` | 停 TX/RX DMA 后 PWDN/reset；enable 先恢复时钟再 init |
| 固件 `bsp` | 背光 DLDO1（缓存 0x90）、深空闲断相机三路 ALDO3/BLDO1/BLDO2、VM EN 关、RGB 0 |
| 固件 `link` | `media` dispatch；session 结束走深空闲；`hello` 后恢复舵机姿态 |
| 固件 `net` | 仅深空闲开 PS；`hello` 后必须再 `disable_power_save` |
| 固件 `hud` | 背光状态；health `power.*` |
| `host` `rtc`/`http` + `stackchan-link` | 消费者计数、10 s 宽限、snapshot 一次性唤醒、`Device::media` |

核 1 停车分支 200 ms 轮询 `camera wanted`（深度空闲常态），接相机最多晚 200 ms；后续可换信号等待。

### 19.6 不变量

- 角度仍只在 API 用度；省电不改夹角。
- 有会话时 Wi‑Fi PS 必须关（与现网 AMPDU/PS 教训相同）。
- 无消费者不得发 JPEG/PCM UDP。
- `home` 仍是 `look(0,45)`，不是断电恢复的目标；断电恢复用断开前姿态。
- 后写覆盖：两路 WebRTC 时 `media` 保持开，直到计数为 0 并过宽限。
