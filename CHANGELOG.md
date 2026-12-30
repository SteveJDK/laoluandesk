# 更新日志 (Changelog)

本文档记录 `laoluandesk` 各公开版本的详细功能新增、问题修复与体验优化。GitHub Releases 发布页由 [`scripts/generate-release-notes.py`](scripts/generate-release-notes.py) 自动从本文档提取**当前版本详细更新**与**最近 3 个历史版本更新简要**。

---

## v1.5.21 (2026-12-30)

> **版本摘要**：修复 Arch Linux（KDE Plasma Wayland + 多显示器 + 启用 DRM 采集）开启隐私遮挡壁纸模式后，远端画面冻结无法刷新、副屏/主屏索引错位与远程键鼠控制失效的问题。

### 🐛 问题修复
- **修复 Linux Wayland（DRM → PipeWire 切换）开启隐私屏后画面卡死**：
  - 修复 `drm_capturer::is_available_cached()` / `cached_display_count()` / `display_count_and_any_demoted()` 在隐私模式临时抑制 DRM 采集期间仍返回旧缓存 `true` 的问题，消除 `wayland::ensure_inited()` 跳过 PipeWire 初始化与 `display_service` 抢占 `SYNC_DISPLAYS` 的冲突；
  - 修复 `video_service::run()` 响应隐私模式 `SWITCH` 退出 DRM 采集时，`_wayland_call_on_ret` 误触发 `wayland::clear()` 将刚刚初始化好的 PipeWire 采集信息清空导致无限报 `Failed to get capturer display info for display 1` 画面冻结的竞态问题；并将隐私切换代数快照提前至采集器构建前以彻底消除切换竞态窗口。
- **支持 KDE Plasma Wayland 多显示器合并 PipeWire 流自动按屏切片**：
  - 将 `src/server/wayland.rs` 中裸指针 `*mut Capturer` 全面重构为线程安全的 `Arc<Mutex<SharedCapturerInner>>` + `WaylandCapturerHandle`，彻底消除跨线程切换与并发销毁隐患；
  - 当 KDE ScreenCast Portal 返回整桌面合并流（例如双 2K 屏合并为 `5120×1440`）时，自动依据 Wayland 输出拓扑与既有显示器顺序（如 `HDMI-A-1` / `DP-1`）实时切片为各独立物理屏采集器，保持各屏索引、分辨率与绝对鼠标坐标映射完全一致，开启/关闭隐私遮挡壁纸期间远端画面持续流畅刷新且键鼠操作精准生效。

---

## v1.5.20 (2026-12-26)

> **版本摘要**：优化远程连接输入密码弹窗的提示文案，将原先机械拼接应用名的描述统一精简为更自然清晰的「输入安全密码」（同步覆盖简中 / 繁中 / 英文界面）。

### 🎨 界面与文案优化
- **连接密码弹窗提示文案优化**：将远程连接验证弹窗（`verify_rustdesk_password_tip`）上方的说明行由「验证 laoluandesk 密码」修改为更自然的**「输入安全密码」**（繁中同步改为「輸入安全密碼」，英文同步改为 `Enter security password`）。

---

## v1.5.19 (2026-12-26)

> **版本摘要**：新增远程桌面「自定义遮挡壁纸模式」（被控主机物理显示器全屏拉伸展示自定义壁纸并禁用本地物理键鼠，主控端正常穿透显示与操控真实桌面；支持从主控端上传壁纸并持久化保存至被控端数据目录），同时新增「实体主机快捷键一键退出远控并锁屏」（默认 `Ctrl+Alt+Shift+L`，遮挡禁键鼠期间在实体键盘按下依然即时生效）。

### ✨ 新增功能
- **自定义遮挡壁纸模式（防路人窥屏 + 禁用本地键鼠，主控端正常穿透操控）**：
  - 在远程桌面会话顶栏「显示」菜单（桌面端与移动端）新增**「开启遮挡壁纸（禁本地键鼠）」**开关与**「上传自定义遮挡壁纸…」**功能；
  - 主控端任选本地图片（`PNG / JPG / JPEG / WebP / BMP`）即可复用现有 `28118/tcp` 加密会话通道分片上传（零新增端口），原子持久化保存至被控端程序数据目录 `privacy_wallpaper.png`；所有物理屏幕均采用 **100% 拉伸模式（Stretch）** 覆盖显示，开启遮挡期间上传新图支持即时热更新，首次上传前内置深灰金默认遮挡封面；
  - 跨三大桌面被控平台实现合成器级防采集穿透与本地物理键鼠阻断：**Windows 10 2004+ / 11**（`SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` + `StretchDIBits` 置顶遮罩 + 低级键鼠钩子）、**macOS 12.3+**（`CGShieldingWindowLevel` 全屏无边框 `NSWindow` + `NSImageScaleAxesIndependently` 拉伸 + `ScreenCaptureKit` `excludingWindows` / `BelowWindow` 采集排除 + `CGEventTap` 物理输入拦截）、**Linux Wayland**（`zwlr_layer_shell_v1` `Overlay` 层 + `wp_viewporter` 硬件拉伸 + KDE Plasma KWin 6.6+ `excludeFromCapture` 自动切换 PipeWire 穿透 / Hyprland `no_screen_share`，其余合成器自动回退屏幕置黑 + `/dev/input/event*` `EVIOCGRAB` 物理输入独占）。
- **实体主机物理快捷键一键退出远控并进入锁屏**：
  - 在「设置 → 安全」新增**「实体主机快捷键退出远控并锁屏」**配置卡片，支持启用开关（默认开启）、交互式按键录制与一键恢复默认组合键（默认 **`Ctrl+Alt+Shift+L`**，macOS 自动展示为 `Ctrl + Option + Shift + L`）；
  - 严格识别本地物理硬件按键并忽略远端注入输入（跳过 `uinput` 虚拟设备、`LLKHF_INJECTED` 与非硬件 HID 事件）；**即使正处于遮挡壁纸禁本地键鼠状态**，在被控实体主机键盘按下该快捷键也会立即解除遮挡与输入拦截、强制断开所有活动被控连接并锁定系统屏幕（macOS `SACLockScreenImmediate`、Linux `loginctl lock-session` / D-Bus ScreenSaver、Windows `LockWorkStation`）。

---

## v1.5.18 (2026-12-25)

> **版本摘要**：修复 macOS 后台服务无窗口唤醒主界面死循环与首页侧栏 Tailscale 直连 IP 截断问题，并为 Android 云端构建注入全局 Gradle Maven Central 镜像与依赖缓存。

### 🐛 问题修复
- **macOS 无窗口状态下唤醒主界面修复**：修复后台 `--server` / `--tray` 进程与主界面共享 `com.laoluandesk.app` Bundle ID 时，关闭窗口后点击图标触发普通 `open -a` 会被 macOS LaunchServices 路由回后台进程自身导致主窗口拉不起来的问题；改为 `open -n -a` 配合内核级 `flock` 单实例文件锁与 `20 × 200ms` IPC 唤醒重试，确保任意并发拉起场景均严格保持单个主 GUI 进程。
- **桌面端首页侧栏 Tailscale 直连地址完整显示**：修复左侧栏「直连 IP 访问」卡片因宽度受限导致较长的 `Tailscale: 100.x.y.z:28118` 被 `AutoSizeText` 截断成仅剩标签的问题，改用 `FittedBox(BoxFit.scaleDown)` 单行等比缩放完整显示并支持点击一键复制。

### 🔧 构建与工程优化
- **Android 云端构建防限流加固**：在 GitHub Actions 中通过 `~/.gradle/init.d/maven-mirror.gradle` 为所有主工程及第三方 Flutter 插件全局注入 Google Maven Central 镜像，并启用 `~/.gradle` 跨构建缓存，彻底解决插件直连 Maven Central 偶发 `HTTP 429 Too Many Requests` 限流失败的问题。

---

## v1.5.17 (2026-12-25)

> **版本摘要**：集中解决 macOS 三大核心体验问题——新增内核级 `flock` 单实例锁防止多开进程，加入录屏权限（Screen Recording）静默预检消除后台连环弹窗，并补齐 macOS `utun*` 点对点网卡识别以准确展示 Tailscale 直连地址。

### 🐛 问题修复
- **macOS 主界面严格单实例防多开**：过滤空字符串启动参数，新增 `ensure_single_macos_main_gui_instance()` 内核级 `flock(LOCK_EX | LOCK_NB)` 互斥锁与 `handle_url_scheme` 2.5 秒单飞防抖，彻底解决启动瞬间收到多次 `applicationShouldOpenUntitledFile` 回调时连开多个 `laoluandesk` 主界面进程的问题。
- **macOS 录屏权限防后台连环弹窗**：在 `video_service`（`CGDisplayStream` / `Capturer`）与 `audio_service`（`ScreenCaptureKit`）初始化前统一加入 `is_can_screen_recording(false)` 静默预检，未授权时直接节流返回而不再每秒触发 `tccd` 系统弹窗；用户主动点击「配置」授权时自动执行 `tccutil reset ScreenCapture` 清理失效的旧 ad-hoc `CDHash` 记录。
- **macOS Tailscale (`utun*`) 地址精准识别与防挂死**：通过 POSIX `libc::getifaddrs()` 补齐 Dart `NetworkInterface.list()` 在 macOS 上遗漏的 `IFF_POINTOPOINT`（`utun*`）点对点虚拟网卡及 `/32` Tailscale 网段，在首页「直连 IP 访问」与「网络访问控制」同步展示；同时优先调用 `/opt/homebrew/bin/tailscale` / `/usr/local/bin/tailscale`，自动跳过 `io.tailscale.ipn.macsys` GUI 二进制并加入 1.5 秒子进程超时保护，杜绝 `Tailscale status --json` 挂死。

---

## v1.5.16 (2026-12-25)

> **版本摘要**：在桌面端与移动端设置页正式开放「自动更新」开关（默认开启）与手动检查更新入口，修复 Windows 无头 CLI 控制台输出附着兼容性，并完善五端 CI 动态版本号与并发调度。

### ✨ 新增与界面优化
- **桌面端与移动端「自动更新」开关正式显露**：修正 `is_custom_client()` 将改名后的 `laoluandesk` 误判为企业定制包从而隐藏更新选项的问题；在桌面端「设置 → 常规」顶部与移动端「设置」页正式展示**自动更新开关（`allow-auto-update`，默认开启）**及**检查更新**按钮。

### 🐛 问题修复与构建改进
- **Windows 无头 CLI 控制台输出修复**：在 `src/cli_agent.rs` 中直接通过 `kernel32` 链接 `AttachConsole(ATTACH_PARENT_PROCESS)`，解决 GUI 子系统二进制在 PowerShell / CMD 下执行 `laoluandesk cli` 时的标准输出附着与编译兼容问题。
- **CI 动态版本号同步与 macOS 并发限流优化**：移除工作流中硬编码的旧版本号，改为在 `check-gate` 阶段直接解析 `Cargo.toml` 的 `[package].version`；拆分 `macOS (aarch64)` 与 `macOS (x86_64)` 并使 `iOS` 任务顺序复用缓存，避免超出 GitHub 免费 macOS Runner 并发上限。

---

## v1.5.12 (2026-12-25)

> **版本摘要**：重磅功能合并发布批次（涵盖源码 `v1.5.12` ~ `v1.5.15`）——新增面向 AI Agent 与运维的无头 `laoluandesk cli`（含超省流远程截屏与原生视频流直封录屏）、按连接网络精细开放/拉黑访问控制、内置离线网页管理控制台（主机实时监控图表 + 网页终端 + Web VNC，默认关闭于 `28117` 端口）及 GitHub Releases SHA-256 自动更新引擎。

### ✨ 新增功能
- **无头命令行远程运维与视觉工具（`laoluandesk cli`，零新端口，100% 复用 `28118/tcp` 与 `28119/udp`）**：
  - 支持 `discover`（局域网/Tailscale 在线设备发现）、`status`（系统/分辨率/权限探测）、`exec`（非交互式命令执行，`stdout`/`stderr` 分离与超时进程组清理）、`shell`（远程 PTY 终端）；
  - **高压缩单帧截屏（`cli screenshot`）**：按需抓单帧即断，被控端完成等比缩放与 JPEG/PNG 编码后回传，较原图无损传输节省约 90% 流量；
  - **零转码直封录屏（`cli record`）**：直接订阅 `28118/tcp` 原生 VP9 / AV1 / H.265 / H.264 帧间差分编码流并原样封装 `.webm` / `.mp4`，静止画面零冗余帧，比连续截图省流 10~30 倍。
- **按连接网络开放 / 拉黑被控访问（`blocked-networks`）**：在「设置 → 安全 → 允许被远控的网络」中自动识别并列出各条已连接网络（有线 LAN 1/2、Wi-Fi、Tailscale `100.64.0.0/10`、虚拟网段等），默认全允许，支持一键拉黑指定网段并实时阻断该网络上的 `28118/tcp`、`28117/tcp` 与 `28119/udp` 访问。
- **内置离线网页管理控制台（默认关闭，默认端口 `28117/tcp`）**：
  - 零外部 CDN 依赖，沿用客户端同款密码认证与防暴力破解限流锁定机制；
  - 登录后默认进入**主机基础管理仪表盘**（展示 CPU / 内存 / 磁盘 / 网络上下行速率实时曲线图、连接会话管理及带二次确认的远程重启操作），并可一键切换至 **Web PTY 终端**与 **Web VNC 远程桌面**（完整对齐只读浏览与键鼠控制模式）；
  - 网页管理相关设置项支持 28 种语言自动识别与本地化展示。
- **GitHub Releases SHA-256 自动更新引擎**：新增 `laoluandesk-update.json` 清单校验机制，支持桌面端空闲静默升级/一键更新与 Android 端后台预下载校验后一键调起系统安装。
- **彻底清理遗留随机数字 ID**：全面移除无中心模式下无意义的 9 位随机数字 ID、更改 ID 与 ID 白名单界面，统一使用 `LAN IP / Tailscale IP / 主机名` 直连寻址。

---

## v1.5.11 (2026-12-24)

> **版本摘要**：新增去中心化 iOS / iPadOS 主控端改造与 GitHub Actions 无凭据自动构建未签名 `unsigned.ipa`，并上线团队 PR 100 分制自动评级、自动审批与 Squash 合并流水线。

### ✨ 新增功能
- **iOS / iPadOS 去中心化主控端与 `unsigned.ipa` 自动打包**：全面移除 iOS 端账号登录、公网中继、聊天与中心化描述，换装全新「老乱」图标，声明 `NSLocalNetworkUsageDescription` 局域网发现权限；在无任何 Apple 开发者证书凭据下通过云端交叉编译产出 `laoluandesk-<version>-ios-arm64-unsigned.ipa`（支持 Sideloadly / AltStore / SideStore / Feather / ESign / TrollStore 自签侧载安装）。
- **团队 PR 自动评级与自动审批引擎**：新增零特权 `pull_request` + 受信任 `workflow_run` 双阶段 100 分制五维评分工作流，受信任成员提交的高分合规 PR 自动打标、Approve 并 Squash 合并。

---

## v1.5.10 (2026-12-24)

> **版本摘要**：移除纯内网/Tailscale 直连模式下误报的 `Insecure Connection` 弹窗，修复 KDE Plasma Wayland 被控端任务栏与连接管理窗旧图标缓存，并开启 GitHub Actions 3 小时冷静期合并打包。

### 🐛 问题修复与体验优化
- **移除无中心直连 `Insecure Connection` 弹窗**：在纯局域网与 Tailscale 点对点加密直连场景下不再弹出依赖中心服务器证书链的「不安全连接」警告框。
- **Linux KDE Wayland 被控状态栏与窗口图标修复**：统一主程序与 `--cm` 被控连接管理浮窗的 `StartupWMClass` / 应用 ID 为 `com.laoluandesk.app`，安装时自动刷新 KDE `KIconLoader` 缓存，彻底替换残留旧绿色图标。
- **GitHub Actions 3 小时冷静期合并构建**：改为每 3 小时窗口合并多次提交打包一次，并保留 `workflow_dispatch` 手动即时打包开关。

---

## v1.5.9 (2026-12-24)

> **版本摘要**：修复 Linux 与 Android 双栈套接字下 IPv4 映射地址丢失及 Tailscale 空 MAC 设备被误合并的问题，并增加 Tailscale 组网主动在线广播。

### 🐛 问题修复
- **双栈 UDP 自动发现与 Tailscale 设备识别修复**：修正 `::ffff:x.x.x.x` IPv4-mapped IPv6 地址解析与无 MAC 地址的 Tailscale 虚拟网卡去重逻辑，新增 Tailscale 对端主动发现通告与 Android 被动监听，解决手机与 Linux 主机在 Tailscale / 局域网互扫不到的问题。

---

## v1.5.8 (2026-12-24)

> **版本摘要**：完成桌面端与 Android 端纯无中心化界面重构，彻底移除登录按钮、账号体系、公网 ID/中继设置与聊天功能，新增首页本机 LAN / Tailscale 直连 IP 实时展示卡片。

### ✨ 界面与架构重构
- **全平台无中心化 UI 精简**：彻底移除桌面端与 Android 端的登录（Login）入口、账号中心、ID/中继服务器配置及会话内聊天（Chat）面板；首页直接展示本机实时 `LAN` 与 `Tailscale` 直连 IP:端口，并修复 Android 启动闪退问题。

---

## v1.5.6 (2026-12-24)

> **版本摘要**：全平台换装「老乱」透明底白玉日间高清品牌图标与 Logo，修复 Android 自适应启动图标裁切缩放与 Linux 桌面图标显示。

### 🎨 品牌与视觉更新
- **全平台统一换装全新「老乱」品牌图标**：基于高清原图重制 Windows `.ico`、macOS `.icns`、Linux 多尺寸 hicolor 图标、Android 自适应透明前景图标及应用内顶栏 Logo，消除暗色底发灰与图标缩小留白问题。

---

## v1.5.5 (2026-12-24)

> **版本摘要**：`laoluandesk` 首个公开版本（`MITNC-1.0` 协议），确立零中心服务器纯局域网（LAN）+ Tailscale P2P 直连架构（默认直连端口 `28118/tcp`，自动发现端口 `28119/udp`），首发支持 macOS、Windows、Arch Linux 与 Android 四平台。

### ✨ 初始版本特性
- **零中心化 P2P 架构首发**：移除公网中继与 ID 注册服务器依赖，默认开启 `28118/tcp` P2P 直连服务与 `28119/udp` 局域网/Tailscale 自动发现，采用 `MITNC-1.0`（MIT Non-Commercial）非商业开源许可证发布。
