# laoluandesk 架构文档

本文档描述 `laoluandesk` 的整体软件架构、纯无中心点对点（P2P）网络通信模型、跨平台采集与输入子系统，以及五端（macOS / Windows / Arch Linux / Android / iOS）的构建与打包设计。

## 1. 总体分层架构

```mermaid
flowchart TD
    UI["Flutter UI 层 (flutter/lib/)<br/>桌面端 desktop/ · 移动端 mobile/ · 公共模型 models/"]
    Bridge["FFI 桥接层 (flutter_rust_bridge)<br/>LaoluandeskImpl ↔ src/flutter_ffi.rs"]
    Core["Rust 核心引擎 (liblaoluandesk / src/)<br/>会话管理 · 直连服务端 · 节点发现 · 文件传输 · 加密认证"]
    Net["无中心 P2P 网络层 (libs/hbb_common/)<br/>直连 TCP 28118 · 局域网/Tailscale 发现 UDP 28119 · libsodium E2E"]
    Platform["平台适配与硬件抽象层<br/>scrap 屏幕采集 · enigo 输入注入 · clipboard 剪贴板 · 系统守护进程"]

    UI <--> Bridge
    Bridge <--> Core
    Core <--> Net
    Core <--> Platform
```

- **UI 与状态层（`flutter/`）**：
  - 使用 Flutter 统一渲染桌面与移动端界面，通过 `flutter_rust_bridge` 生成的 `LaoluandeskImpl` 调用原生核心库。
  - 各平台通过独立原生入口加载核心动态库：
    - Linux：`flutter/linux/main.cc` -> `dlopen("liblaoluandesk.so")` -> `laoluandesk_core_main`
    - Windows：`flutter/windows/runner/main.cpp` -> `LoadLibraryA("liblaoluandesk.dll")` -> `laoluandesk_core_main_args`
    - macOS：`flutter/macos/Runner/MainFlutterWindow.swift` -> `laoluandesk_core_main()`（链接 `libliblaoluandesk.dylib`）
    - Android：`flutter/android/app/src/main/kotlin/ffi.kt` -> `System.loadLibrary("laoluandesk")` -> `Java_ffi_FFI_*`
    - iOS：`flutter/ios/Runner/AppDelegate.swift` -> `dummy_method_to_enforce_bundling()`（静态链接 `target/aarch64-apple-ios/release/libliblaoluandesk.a`）
- **Rust 核心层（`src/`、`libs/base/`、`libs/hbb_common/`）**：
  - 负责所有网络协议、音视频流编解码、端到端密钥协商、密码校验、文件传输、终端 PTY 及后台常驻服务。

## 2. 无中心节点 P2P 网络架构

`laoluandesk` 移除了所有公网中心注册服务器（Rendezvous）、中继服务器（Relay）、外网 NAT 探测及外部更新服务，所有流量严格限制在局域网或 Tailscale 私有隧道内。

### 2.1 端口分配

| 端口 | 协议 | 职责 |
| --- | --- | --- |
| `28117` | TCP | `web_admin_server` 被控端内置离线网页管理 / 网页终端 / Web VNC 服务端（**默认关闭**，支持 `allow-web-admin` 开关与 `web-admin-port` 自定义端口） |
| `28118` | TCP | `direct_server` 点对点直连服务端监听端口（默认启用，支持设置项 `direct-access-port` 覆盖） |
| `28119` | UDP | 局域网广播 + Tailscale 单播节点发现（`PeerDiscovery` ping/pong）与实时在线状态探测 |

### 2.2 被控端启动流程（`src/rendezvous_mediator.rs`）

1. `RendezvousMediator::start_all()` 启动本地 `Server` 实例；
2. 启动 `direct_server` 异步任务，在 `0.0.0.0:28118` / `[::]:28118` 监听入站直连 TCP 连接；监听成功后调用 `Config::set_direct_online(true)`，UI 状态栏显示绿色「就绪」；
3. 桌面被控端同步启动 `web_admin::web_admin_server` 响应式任务：默认处于休眠未监听状态（`allow-web-admin` 默认为关闭），当用户在设置中开启后即时绑定 `28117`（或自定义端口，自动校验避免与 `28118` 冲突），关闭时立即释放监听套接字并吊销全部 Web/WebSocket 会话；
4. 启动 `lan::start_listening()`（IPv4 `0.0.0.0:28119` 及可选 IPv6 `[::]:28119`），响应来自局域网与 Tailscale 网段（`100.64.0.0/10`、`fc00::/7`、`fe80::/10`）的发现探测；
5. 启动 1.5 秒后自动执行一次异步 `lan::discover_async()` 刷新本地发现列表。

### 2.3 局域网与 Tailscale 双通道节点发现（`src/lan.rs`）

```mermaid
sequenceDiagram
    participant D as 桌面端 (macOS/Win/Arch)
    participant T as 本机 Tailscale CLI
    participant L as 局域网节点 (UDP 28119)
    participant M as Tailscale 远端/Android (UDP 28119)

    D->>T: tailscale status --json
    T-->>D: 返回在线节点 TailscaleIPs
    D->>L: 广播 PeerDiscovery(ping, 含主机名/平台)
    L-->>D: 回复 PeerDiscovery(pong)
    D->>M: 单播 PeerDiscovery(ping, 含主机名/平台)
    Note over M: 被动缓存桌面端 Tailscale IP 到 LanPeers
    M-->>D: 回复 PeerDiscovery(pong)
```

- **局域网发现**：向各网卡发送 `255.255.255.255:28119` UDP 广播（被按网段拉黑的网络不会回复发现响应）。
- **Tailscale 发现**：
  - 桌面端（Arch / macOS / Windows）自动检测并调用本机 `tailscale status --json`（Windows 下使用 `CREATE_NO_WINDOW` 避免弹窗），提取所有在线节点 IP 发起单播 UDP `ping`；
  - 任何端同时对 `LanPeers` 缓存与最近访问直连 IP 列表发起单播 `ping`；
  - 收到合法 Tailscale `ping` 的被控端（包括受沙盒限制无法直接调用 CLI 的 Android 端）会自动记录对端元数据到 `LanPeers`，并在 UI 的「发现」卡片中直接展示优选直连 IP 与主机名（无随机数字 ID）。

### 2.4 主控端直连解析顺序（`src/client.rs`）

`laoluandesk` 已彻底移除随机 9 位数字 ID 体系（纯数字输入会直接提示使用 IP 或主机名）。当用户输入目标地址或点击节点卡片发起连接时，`Client::_start()` 按以下顺序纯点对点解析：

1. **直接 IP（IPv4 / IPv6，可带 `:port`）**：直连 `check_port(peer, direct_port)`；
2. **显式 `主机:端口`**：直连该地址；
3. **已发现节点 IP 或主机名匹配 `LanPeers`**：提取该节点缓存的同网段局域网 IP / Tailscale IP 列表按可达优先级依次直连；
4. **裸主机名 / MagicDNS / mDNS（如 `cachyos-t3`、`mac.tailxxxx.ts.net`、`host.local`）**：拼接默认直连端口 `28118` 通过系统 DNS/MagicDNS 直连；
5. 不再向任何公网服务器回退。

### 2.5 卡片在线状态探测（`src/client.rs::peer_online`）

主界面刷新「最近访问」「收藏」「发现」卡片在线绿点时，通过单播 UDP `PeerDiscovery(ping)` 并发探测目标节点 `28119` 端口，不产生 TCP 会话日志或连接弹窗。

### 2.6 内置离线网页管理、网页终端与 Web VNC 子系统（`src/server/web_admin.rs`）

- **单端口 HTTP/1.1 + WebSocket 复用与默认主机管理页**：`web_admin.rs` 将完整离线单页前端（`src/server/web_admin_ui.html`，支持浏览器语言自动识别）与品牌图标直接编译进二进制，无需任何外网或 CDN。同一端口（默认 `28117`）同时承载 REST 管理与实时监控接口（`/api/host/info`、`/api/host/metrics`、带 `enable-remote-restart` 权限门禁与二次确认校验的 `/api/host/reboot`）、`/api/ws/terminal`（PTY 终端）与 `/api/ws/desktop`（Web VNC 桌面）。认证成功后默认进入「主机管理」页面展示 CPU / 内存 / 磁盘 I/O 与分区容量 / 网络吞吐四面板实时图表，仅在用户切入「远程桌面」标签页时按需订阅视频流。
- **零冲突屏幕采集分流**：Web VNC 会话作为标准 `ConnInner` 订阅 `Server` 的 `video_service`（复用 Wayland DRM/PipeWire、X11 SHM、Windows DXGI/GDI、macOS ScreenCaptureKit 单线程采集器，避免多实例指针竞争），在无 Web 桌面订阅者时仅做一次 `AtomicUsize` 检查（零开销），有订阅者时按需异步编码 JPEG 帧推送至浏览器 `<canvas>`。
- **输入注入与权限对齐**：通过独立输入工作线程调用 `input_service::handle_mouse` 与 `handle_key`（完整兼容 Wayland `uinput` 坐标重映射、X11、Windows、macOS），并在服务端逐帧校验主机 `access-mode`（`view` / `full` / `custom`）、`enable-keyboard`、`enable-clipboard`、`enable-terminal`、`enable-file-transfer` 以及前端会话级「只读观看 / 交互控制」状态。

### 2.7 面向 AI Agent 的零新端口无头 CLI 与直封音视频子系统（`src/cli_agent.rs`、`src/server/terminal_exec.rs`）

- **连接与安全 100% 复用**：`laoluandesk cli` 在 `core_main()` 初始化任何 GUI 或控制台日志之前拦截退出，完全复用 `28119/udp`（`discover`）与 `28118/tcp`（`status`、`exec`、`shell`、`screenshot`、`record`）以及现有的密码挑战响应、2FA、IP 黑白名单、防暴力破解与 `enable-terminal` 权限模型；当被控端开启 `28117/tcp` 网页管理时，还同步暴露 `POST /api/terminal/exec` 与 `GET /api/desktop/screenshot` 供无客户端容器调用。
- **AI 友好的非交互执行（`ExecTerminal`）**：默认不分配交互式 PTY，注入非交互环境变量（`TERM=dumb`、`PAGER=cat`、`GIT_TERMINAL_PROMPT=0`），并发排空有界 `stdout`/`stderr` 管道防止死锁，超时通过进程组（Unix `process_group(0)` + `killpg` / Windows `taskkill /F /T`）完整回收子进程树。
- **极致省流截屏与直封录屏**：`screenshot` 在被控端采集帧上直接完成等比降采样与 JPEG/PNG 编码再回传；`record` 通过 `DirectStreamRecorder`（`libs/scrap/src/common/record.rs`）直接将网络收到的 `VP9` / `AV1` / `H.265` / `H.264` 帧间差分 `EncodedVideoFrame` 裸包零解码、零重编码写入 `.webm` / `.mp4` 容器并重定基准 PTS 与精确时长。

### 2.8 按网络网段精细访问控制子系统（`src/network_access.rs`）

- **多网卡自动分类与 Tailscale 规范化**：基于 `default_net::get_interfaces()`（结合 Linux `/sys/class/net/<iface>/wireless` 识别）自动枚举活动的非回环网络接口，过滤容器内部虚桥（`docker*` / `br-*` / `veth*`），归类为有线网络（多网卡自动编号 `LAN 1` / `LAN 2`）、无线 Wi-Fi、Tailscale（将 `/32` TUN 掩码规范化为 `100.64.0.0/10` 并原子关联 `fd7a:115c:a1e0::/48` 双栈网段）与 VPN 网络，同时保留当前离线但已保存的拉黑规则供随时解除。
- **全入口双端地址（`peer_ip` + `local_ip`）一致性拦截**：默认 `blocked-networks` 为空（全网络允许被远控）。当某条网络被拉黑（支持 `<iface>@<cidr>` 网卡级规则与 `<cidr>` 纯网段规则，兼容有线与 Wi-Fi 同处一个大网段时仅拉黑单一网卡的场景）时，在 `28118/tcp` P2P 接入与每秒存活巡检（`src/server/connection.rs`）、`28117/tcp` Web 控制台 HTTP 与 WebSocket 巡检（`src/server/web_admin.rs`）以及 `28119/udp` 局域网/Tailscale 发现响应与主动通告（`src/lan.rs`）三处统一同时校验对端源地址与本机接收网卡地址，即时阻断新连接并断开已拉黑网络上的存量被控会话。

## 3. 平台适配架构

### 3.1 Arch Linux（x86_64）
- **显示采集**：支持 X11（XCB/SHM）、Wayland（xdg-desktop-portal + PipeWire）与锁屏/无人值守 DRM/KMS 采集（`libdrmtap.so.0` 安装于 `/usr/lib/laoluandesk/`）。
- **输入控制**：X11 下使用 `xdotool`/XTest，Wayland 下通过 root systemd 服务（`laoluandesk.service`）创建 `uinput` 虚拟输入设备。
- **桌面集成**：应用 ID `com.laoluandesk.app`，会话 D-Bus 名 `com.laoluandesk.app`，打包格式为标准 Arch `PKGBUILD`（`.pkg.tar.zst`）。

### 3.2 macOS（Apple Silicon & Intel）
- **Bundle 与权限**：Bundle ID `com.laoluandesk.app`，主程序 `laoluandesk.app`，支持 ScreenCaptureKit（arm64）与 CoreGraphics 采集、Accessibility 输入注入。
- **系统服务**：`LaunchDaemon`（`com.laoluandesk.laoluandesk_service`）与 `LaunchAgent`（`com.laoluandesk.laoluandesk_server`）。

### 3.3 Windows（x86_64）
- **显示与服务**：支持 DXGI Desktop Duplication、Windows Service 后台托管、剪贴板虚拟通道与单文件自解压便携包（`libs/portable/`）。
- **产物**：可执行文件 `laoluandesk.exe` 与核心库 `liblaoluandesk.dll`。

### 3.4 Android（arm64-v8a / armeabi-v7a）
- **包结构与 JNI 约束**：
  - 应用包名与命名空间为 `com.laoluandesk.app`，Kotlin 业务类位于 `flutter/android/app/src/main/kotlin/com/laoluandesk/app/`；
  - 所有 JNI `external fun` 统一声明在 `package ffi` 的 `ffi.FFI`（`flutter/android/app/src/main/kotlin/ffi.kt`）中，对应 Rust 导出 `Java_ffi_FFI_*`，加载 `liblaoluandesk.so`。
- **受控与文件访问**：
  - 屏幕共享使用 `MediaProjection`（VirtualDisplay 名 `laoluandeskVD`）；
  - 远程触控使用 `AccessibilityService`（服务标签 `laoluandesk Touch`）；
  - 文件传输使用 Android SAF 虚拟根目录 `/@laoluandesk/`；
  - 发布版 APK 默认使用独立证书 `flutter/android/app/laoluandesk-release.jks` 签名。

### 3.5 iOS / iPadOS（arm64 无签名 `unsigned.ipa` 主控端）
- **静态链接与包标识**：
  - Bundle ID 为 `com.laoluandesk.app`（显示名称 `LaoluanDesk`，URL Scheme `laoluandesk://`），最低部署版本 `iOS 15.0`；
  - Rust 核心与 `vcpkg`（`arm64-ios`：`aom`、`libvpx`、`libyuv`、`opus`、`libjpeg-turbo`、`ffmpeg`、`libsodium`）统一打包进静态库 `libliblaoluandesk.a` 由 Xcode 链接。
- **局域网与 Tailscale P2P 发现**：
  - `Info.plist` 声明 `NSLocalNetworkUsageDescription`，应用启动时自动绑定 `UDP 28119` 被动接收桌面端局域网广播与 Tailscale 6 秒单播 `announce` 信标，并发起主动发现扫描；
  - 受 iOS 沙盒约束，`SERVER_ACTIVE` 在 iOS 恒为关闭（仅作为主控端发起 `TCP 28118` 直连，不对外宣告可被控服务）。
- **无凭据构建与自签兼容**：
  - `Runner.entitlements` 已清空所有付费开发者专属特权（如 `aps-environment`、`wifi-info`），CI 通过 `flutter build ios --release --no-codesign` 产出纯净 `Payload/Runner.app` 压缩为 `laoluandesk-<version>-ios-arm64-unsigned.ipa`，支持使用者使用 Sideloadly / AltStore / SideStore（含免费 Apple ID）、Feather / ESign 或 TrollStore 自行签名安装。

## 4. 模块与目录职责

| 路径 | 职责 |
| --- | --- |
| `src/rendezvous_mediator.rs` | 本地直连 TCP 服务端（`direct_server`）与生命周期管理 |
| `src/lan.rs` | 局域网广播与 Tailscale 单播节点发现引擎（优选直连 IP 映射，无随机 ID） |
| `src/network_access.rs` | 按已连接网络（有线 LAN 1/2、Wi-Fi、Tailscale、VPN）开放/拉黑访问控制引擎 |
| `src/cli_agent.rs` / `src/server/terminal_exec.rs` | 零新端口 AI Agent 无头 CLI（发现、探测、非交互执行、省流截屏、直封录屏） |
| `src/server/web_admin.rs` | 内置离线网页管理控制台（实时监控曲线、二次确认重启、网页终端、Web VNC） |
| `src/updater.rs` | 基于 GitHub Releases 的 SHA-256 校验后台自动更新子系统 |
| `src/client.rs` | 主控端会话连接、直连解析、P2P 在线探测与音视频解码循环 |
| `src/server/` | 被控端屏幕采集、编码、输入转发、音频与终端服务 |
| `src/flutter.rs` / `src/flutter_ffi.rs` | C 入口符号与 `flutter_rust_bridge` FFI 接口定义 |
| `src/platform/` | Linux / macOS / Windows / Android 平台特定实现 |
| `libs/hbb_common/` | Protobuf 协议、加密流、TCP/UDP 封装、配置与端口定义 |
| `libs/base/` | 配置键常量、文件传输与跨平台辅助逻辑 |
| `libs/scrap/` | 视频采集、硬件/软件编解码与 DRM 抓取动态加载 |
| `flutter/lib/` | 桌面端与移动端 Flutter 界面及状态管理 |
| `.github/workflows/build-all.yml` | 五端（macOS / Windows / Arch / Android / iOS）CI 构建与发布工作流 |
| `.github/workflows/pr-auto-review.yml` | 100 分制五维 PR 自动评级、自动 Approve 与自动 Squash 合并工作流 |
