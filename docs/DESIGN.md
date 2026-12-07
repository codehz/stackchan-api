# Stack-chan 远程摄像头设计

状态：v1 设计已拍板，尚未实现。本文是实现合同，不是工作日志。

仓库现状：`firmware/stackchan` 是 ESP32-S3 `esp-hal` `no_std` 心跳，没有网络、摄像头、舵机。本设计从该工程长出来，替换掉心跳行为。

---

## 1. 目标

把官方 **M5Stack CoreS3 + StackChan 底座（SKU K151）** 做成局域网内可远程看、可远程转头、可对讲的设备。控制面是固件上的 HTTP/WebSocket；浏览器打开固件内置页即可操作。以后若做机内脚本，只复用同一套 handler，不另搞一套命令。

成功标准（v1 在受信局域网、一个人操作时）：

- 串口配好 Wi-Fi 后，手机/电脑能打开查看器，看到约 320×240 的持续画面，并能拉一张 JPEG。
- 能绝对转头（偏航约 ±128°、俯仰 5°–85°），能按住让偏航连续转，松手或断线后头停。
- 能听到现场声；按住说话能从喇叭出声；松手后不再下行。
- 本机屏显示 IP / 姿态 / 电量，串口也能看到同一信息。
- 第二路浏览器能看画面，也能转头或对讲；并发后写覆盖。

---

## 2. 非目标（v1）

| 不做 | 原因 |
|---|---|
| 外网 / NAT / 云中继 / TLS | 拓扑已定为受信局域网 |
| 鉴权、配网 AP、captive portal | 串口写 NVS；能进该 Wi-Fi 即有权限 |
| 远程/完善的 home 标定 UI | 用官方默认零点；标定推迟 |
| microSD 录像、OTA | 未选入 v1 |
| 表情脸、工厂固件兼容、M5 Stackchan App | 替换工厂固件，不是插件 |
| 机内脚本 VM / 语言 | 只锁 ABI |
| 全双工对讲、WebRTC、H.264 | S3 无好用硬件视频编码；WebRTC 与当前 `no_std` 栈不合 |

相关但不同的工程：[stackchan-kai](https://github.com/andymai/stackchan-kai) 同硬件、同 embassy 路线，产品是桌宠/表情 + 可选语音 sidecar，不是本仓库的远程摄像头合同。可参考 BSP 与驱动，不 vendoring 其产品层，也不依赖其 HTTP 形态。

---

## 3. 已拍板决策

| 项 | 选择 |
|---|---|
| 拓扑 | 设备即服务器，STA 进家里 Wi-Fi |
| 硬件 | 官方 CoreS3 + StackChan 双轴底座 |
| 客户端 | 同一套 HTTP API + 固件内置一页查看器 |
| 画面 | MJPEG 流 + JPEG 快照 |
| 运动 | `look` 为姿态权威；另有偏航 `spin`；俯仰只走姿态并夹紧 |
| 配网 | USB 串口 → NVS，无 AP |
| 鉴权 | 无。威胁模型 = 受信局域网 |
| 并发 | 多路可看可转；后写覆盖，无控制锁 |
| 本机屏 | 状态 HUD，不预览摄像头、不画脸 |
| 脚本 | v1 不跑；handler 即未来 ABI |
| 额外 | `/health`、半双工对讲、底座 RGB |
| 音频 | 16 kHz mono PCM16 WebSocket；默认上行听，PTT 才下行 |
| 运行时 | embassy + esp-hal + esp-wifi，从 `firmware/stackchan` 长出 |

实现时自行敲定、不另开设计讨论的默认：

- 资源前缀 `/v1/`。
- mDNS：`stackchan.local`，服务 `_stackchan._tcp`（串口配网没有发现页，需要它）。
- 角度 API 用浮点度，固件内部再换成官方 0.1° 单位。
- HTTP 是脚本 ABI；查看器除音频外也走 HTTP。音频单独 WS。
- RGB、运动、PTT 互不互斥；并发后写覆盖。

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
  subgraph client [LAN 客户端]
    Browser[查看器或 curl]
  end

  subgraph fw [固件 embassy 任务]
    Http[HTTP /v1]
    Ws[WS 音频]
    Handlers[命令 handler]
    Cam[摄像头 JPEG]
    Motion[舵机 SCS]
    Audio[I2S 麦/喇叭]
    Hud[LCD HUD]
    Cli[串口 CLI]
    Net[esp-wifi STA]
  end

  Browser -->|MJPEG 快照 look spin health RGB 静态页| Http
  Browser -->|PCM16 + PTT 文本帧| Ws
  Http --> Handlers
  Ws --> Handlers
  Handlers --> Cam
  Handlers --> Motion
  Handlers --> Audio
  Cli --> Net
  Net --> Http
  Net --> Ws
  Motion --> Hud
  Net --> Hud
```

模块边界（建议 crate/文件切分，实现时可同 crate 分模块）：

| 模块 | 职责 | 不做什么 |
|---|---|---|
| `bsp` | CoreS3 电源、PY32、LCD、GC0308、SCS、I2S、INA226 | 协议 |
| `motion` | 零点、夹角、位置/PWM 模式切换、`look`/`spin`/`stop`/`home` | HTTP |
| `camera` | 采集 + JPEG；单帧与 MJPEG 边界 | 网络写套接字细节以外的策略 |
| `audio` | 16 kHz PCM 环；PTT 门 | 编解码（v1 无 Opus） |
| `api` | HTTP + WS + 静态查看器；把请求变成 handler 调用 | 驱动 |
| `provision` | 串口行协议、NVS Wi-Fi | 配网 UI |
| `hud` | 只读渲染上述状态 | 输入（触摸不做 v1 控制） |

未来机内脚本：新模块调用 `motion`/`camera`/`audio` 的 **同一函数**，禁止 HTTP 自环。

双核：建议核 0 跑 embassy 网络 + HTTP/WS；核 1 跑摄像头 DMA/JPEG 与舵机时序。I2S 与 Wi-Fi 共存是已知风险，见 §13。

---

## 6. 协议

基址：`http://<ip>/` 或 `http://stackchan.local/`。无 TLS、无 token。

### 6.1 查看器

`GET /` → `text/html` 单页（可内联 JS/CSS）。页内：

- `<img>` 指向 `/v1/camera/stream`
- 虚拟摇杆 / 滑条：`look` 或按住偏航 `spin`，松开 `stop`
- PTT 按钮：开音频 WS，文本帧开关 PTT，二进制帧下发 PCM（浏览器只在 HTTPS 或 localhost 页面允许麦克风；纯 HTTP 页面会提示不可用）
- 显示 health：姿态、电量、IP
- RGB 色块

### 6.2 HTTP 资源

角度单位：度，浮点。速度：整数 −1000…1000，与官方 `rotateX` 同刻度。

| 方法 | 路径 | 语义 |
|---|---|---|
| GET | `/v1/health` | 见下 |
| GET | `/v1/camera/snapshot` | `image/jpeg` 一帧 |
| GET | `/v1/camera/stream` | `multipart/x-mixed-replace` MJPEG |
| POST | `/v1/motion/look` | 绝对姿态 |
| POST | `/v1/motion/spin` | 偏航连续转；俯仰不变 |
| POST | `/v1/motion/stop` | 停转、切回位置模式并保持当前角 |
| POST | `/v1/motion/home` | `look(0, 45)` 量级的默认正面（俯仰 45°） |
| PUT | `/v1/rgb` | 12 灯同色填充 |

`POST /v1/motion/look`

```json
{ "yaw_deg": 0.0, "pitch_deg": 45.0, "speed": 500 }
```

缺省 `speed` = 500。`yaw_deg` 夹到 [−128, 128]，`pitch_deg` 夹到 [5, 85]。超出范围仍 200，响应里带实际夹紧值，不 400（手柄容易打满）。

`POST /v1/motion/spin`

```json
{ "yaw_vel": -800 }
```

`yaw_vel == 0` 等价 `stop` 的偏航部分。调用 `spin` 会把偏航切到 PWM 模式；之后任意 `look`/`home`/`stop` 必须切回位置模式。非零 `spin` 需在 10 s 内重复发送续期，否则固件看门狗自动 `stop`（客户端崩溃不再让头一直转）。

`PUT /v1/rgb`

```json
{ "r": 0, "g": 32, "b": 0 }
```

`GET /v1/health` 示例：

```json
{
  "uptime_ms": 120000,
  "wifi": { "ssid": "home", "ip": "192.168.1.40", "rssi": -50 },
  "battery_mv": 3900,
  "pose": { "yaw_deg": 2.5, "pitch_deg": 44.0, "spinning": false },
  "camera": "ok",
  "audio": { "uplink": true, "ptt": false }
}
```

错误：摄像头未就绪 → `503`。JSON 用 UTF-8。

写接口（motion/rgb）`Content-Type: application/json`。

### 6.3 无控制锁

不做持有者 / TTL / 心跳。LAN 上串流已经主导延迟，再套一层锁只会多 round-trip，挡不住同时操作，也换不来互斥。运动与 PTT **后写覆盖**。客户端崩溃后若仍在 `spin`，头会在 10 s 续期超时后由看门狗 `stop`，Wi-Fi 断开也会 `stop`。

### 6.4 音频 WebSocket

`GET /v1/audio/ws` 升级。子协议无。

- **二进制帧**：原始 PCM16 LE，mono，16000 Hz，建议 20 ms 一包（640 字节）。
- **文本帧**：JSON。

```json
{ "type": "ptt", "on": true }
```

规则：

- 连接即可收上行（现场→浏览器）。
- `ptt on`：开始把浏览器二进制帧写到喇叭；上行可继续（半双工：PTT 期间 **静音上行**，减轻回授）。
- `ptt off`、断 WS：立即停下行。
- 多条 WS：上行可扇出到所有连接（尽力）；下行接受当前 `ptt on` 连接的 PCM（并发后写覆盖）。

查看器：用 Web Audio 播放上行；PTT 时 `getUserMedia` → 重采样 16 kHz。

---

## 7. 串口配网

USB-Serial-JTAG 行协议，回车结束，无密码。与 `esp-println` 日志可以共用口：命令以非日志前缀解析，建议提示符 `>`。

```
wifi show
wifi set <ssid> <password>
wifi clear
reboot
```

- `wifi set` 写入 NVS 后 **不自动连**，打印 `saved; reboot to apply`（避免半配置状态）。
- 固件私有记录格式（magic、长度、CRC-32）占用 `nvs` 分区首个扇区；不兼容 ESP-IDF NVS 格式，不读写工厂键。
- 启动：有凭据则 STA；失败则每 10 s 重试，HUD 显示 `wifi: retry`，HTTP 要等有 IP 才听。
- SSID/密码长度按 IEEE：SSID ≤ 32，密码 8–63。
- 无 `wifi set` 时设备不发 AP。

串口同时周期性打印 `ip=... yaw=... pitch=...`（1 Hz 足够），与 HUD 同源。

---

## 8. 运动状态机

```mermaid
stateDiagram-v2
  [*] --> Position
  Position --> Position: look / home
  Position --> Spin: spin vel≠0
  Spin --> Spin: spin vel≠0（10 s 内续期）
  Spin --> Position: stop / look / home / Wi-Fi 断开 / 续期超时
```

不变量：

- 俯仰永远位置模式，永远夹在 5°–85°。
- `spin` 只改偏航。
- 非零 `spin` 10 s 无续期：看门狗 `stop`。
- Wi-Fi 断开：走 `stop`。
- `stop`：偏航 PWM=0 并切回位置，目标角 = 当前读数；读失败先重新使能 PY32 VM EN 重试一次，仍失败返回错误（不再静默保持旧角）。
- 舵机总线 Uart/Timeout：重新断言 PY32 VM EN；若舵机确实掉电，重建 response level、位置模式与扭矩，然后重试原命令一次。
- 每次 `look`/`spin`/`stop` 都读回一次确认总线存活；总线已死则 500，而不是假 200。
- 堵转：v1 不做官方那套电流检测；靠俯仰夹紧。文档警告手扳电机。

`home`：`look(0, 45)`，不是重写零点。

---

## 9. 摄像头

- 工作分辨率 **320×240**。640×480 不做 v1。
- 帧缓冲在 PSRAM，双缓冲。
- 快照：最新完整 JPEG，`Content-Length` 已知。
- MJPEG：每帧独立 JPEG，目标 **5–12 fps**，有网或 JPEG 跟不上就降帧，不排队堆内存。
- 多路 stream：共享同一编码结果（一帧多播到各连接），不要每连接各采一次。
- LCD **不**接摄像头预览，避免和 MJPEG 抢缓冲。

JPEG 来源（实现选一，对外不变）：传感器 JPEG，或 RGB565/YUV → 软件 JPEG。选能稳定出基线 JPEG、CPU 能同时撑住 WS 音频的那条。

---

## 10. HUD

320×240 文本/色块，约 2 Hz 刷新：

- 第 1 行：`stackchan` + IP 或 `no-ip`
- 第 2 行：SSID / RSSI 或 `wifi: retry`
- 第 3 行：`yaw / pitch` + `SPIN` 标记
- 第 4 行：电量 mV 或 `%`（AXP 能读则读）
- 第 5 行：`cam ok|fail` `mic ok|fail`

无触摸手势。不显示远程画面。

---

## 11. 未来脚本 ABI

v1 不解释任何脚本。允许的命令名（稳定）：

`health` `snapshot` `look` `spin` `stop` `home` `rgb` `ptt`

机内脚本（若做）：

- 调用与 `api` 相同的 Rust 函数（**禁止**再发明一套角度单位）。
- 不把 JS/Lua 运行时写进本设计。
- 主机脚本：就是 HTTP 客户端。

---

## 12. 安全与隐私

- 威胁模型：攻击者已在同一 Wi-Fi。无认证、无加密、画面和麦克风对局域网明文。
- 不在文档或日志里打印 Wi-Fi 密码。
- 不提供公网绑定。
- 麦克风默认上行给所有已连 WS 的局域网客户端——这是产品行为，HUD 在有音频连接时应能看出 `mic up`。

---

## 13. 失败与容量

| 事件 | 行为 |
|---|---|
| STA 掉线 | 停 HTTP 新连接；`stop`；关 PTT；重连 |
| 摄像头 init 失败 | health `camera=fail`；snapshot/stream 503；运动/音频仍可用 |
| I2S 失败 | health 标记；WS 立刻关 |
| 舵机总线无应答 | 先重新使能 PY32 VM EN 并重建舵机状态；仍无应答则 `look`/`spin`/`stop` 500。启动时回读 VM EN，写未锁存即报错 |
| 多路 MJPEG 把 CPU 打满 | 降 fps；`stop` 优先于编码 |
| 内存 | 禁止为慢客户端堆积 JPEG；写不进就丢帧 |

容量假设（单设备、2.4 GHz）：2 路 MJPEG + 1 路音频 WS + 偶尔 JSON。不承诺 ≥3 路高帧率。

---

## 14. 实现顺序

在 `firmware/stackchan` 上演进（仍是这棵树）：

1. embassy + PSRAM + 双核执行器；串口 CLI + NVS Wi-Fi + STA + mDNS。
2. LCD HUD + AXP/INA 电量。
3. PY32 开舵机电；SCS `look`/`spin`/`stop`/`home`；先串口测，再挂 HTTP。
4. `picoserve`（或等价）HTTP：health、motion、静态页。
5. GC0308 + snapshot + MJPEG。
6. RGB。
7. I2S + `/v1/audio/ws` + PTT。
8. 查看器把摇杆、PTT、RGB 接满。

依赖方向：`api` → handler traits ← `motion`/`camera`/`audio`。禁止 `bsp` 引用 HTTP。

---

## 15. 验证

不写设备上的自动套件也能合入，但每步要有可重复检查：

| 步 | 检查 |
|---|---|
| 配网 | `wifi set` → reboot → HUD/串口出现 DHCP IP；`wifi clear` 后不再连 |
| 发现 | 同网 `ping stackchan.local`（无 mDNS 的客户端用 IP） |
| 快照 | `curl -o x.jpg http://IP/v1/camera/snapshot` 能被看图软件打开 |
| 流 | 浏览器打开 `/` 画面动；第二标签也能看 |
| 姿态 | `look` yaw ±90、pitch 5 与 85；请求 pitch 0 或 90 时实际停在 5/85 |
| 连续转 | `spin` 2 s 后 `stop`，头停；断 Wi-Fi 后头停；`spin` 后不再续期，10 s 内自动停 |
| 掉电恢复 | 运行中重新上电舵机（或 PY32 复位）后，下一次 `look`/`stop` 自动恢复，不需要重启固件 |
| 音频 | 能听现场；PTT 喇叭有声；松手静音 |
| RGB | `PUT /v1/rgb` 灯变，不破坏运动 |
| 回归 | `DEBUG.md` 的 USB 烧录路径仍可用 |

主机侧：handler 用假 HAL 测夹角、PTT 门（实现时再加测试代码）。

---

## 16. 风险

- **Wi-Fi + I2S + LCD_CAM DMA**：S3 上容易偶发毛刺或欠帧。缓解：音频 16 kHz 单声道、MJPEG 降帧、核 1 专喂 DMA。
- **GC0308 JPEG 质量/驱动成熟度**：Rust embassy 路径不如 `esp32-camera`。对外协议已固定为 JPEG，驱动可换。
- **官方 yaw 位置不是真 360°**：超过 ±128° 必须 `spin`，查看器不能把圆周滑条当成绝对角。
- **无标定**：若机械零点偏了，`home` 不正对。接受；标定是后续。
- **明文麦克风**：局域网内任意设备可连 WS 偷听。接受。

---

## 17. 文档与代码对照

| 路径 | 角色 |
|---|---|
| `docs/DESIGN.md` | 本设计（权威） |
| `DEBUG.md` | 工具链与烧录，不写产品行为 |
| `firmware/stackchan` | 实现落点 |
