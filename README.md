<p align="center">
  <img src="res/logo_light.png" alt="laoluandesk" width="180"><br>
  <b>laoluandesk</b><br>
  无中心节点的纯局域网与 Tailscale 点对点（P2P）远程桌面软件<br>
  <a href="docs/ARCHITECTURE.md">架构文档</a> •
  <a href="#核心特性">核心特性</a> •
  <a href="#网络与连接方式">连接方式</a> •
  <a href="#构建与安装指南">构建指南</a> •
  <a href="CHANGELOG.md">更新日志</a> •
  <a href="docs/README-EN.md">English</a> •
  <a href="docs/SECURITY.md">安全说明</a>
</p>

## 简介

`laoluandesk` 是一款基于 Rust 核心与 Flutter 界面构建的跨平台远程桌面软件，专为**纯局域网（LAN）**与 **Tailscale 私有组网**环境设计：

- **零中心节点与纯直连寻址（无随机数字 ID）**：不依赖任何公网中继服务器、ID 注册服务器、账号登录或外部商业 API，无任何外部遥测；彻底去除无中心场景下冗余的 9 位随机数字 ID、更改 ID 与 ID 白名单，全平台统一采用 **局域网 IP / Tailscale IP / 主机名（MagicDNS / mDNS）** 与一次性/固定密码直接互联。
- **五端全覆盖**：原生支持 **macOS（Apple Silicon / Intel）**、**Windows（x86_64）**、**Arch Linux（x86_64 `.pkg.tar.zst`）**、**Android（arm64-v8a / armeabi-v7a）** 与 **iOS / iPadOS（arm64 无签名 `unsigned.ipa` 主控端）**。
- **GitHub Release 自动更新**：内置直连本仓库 [GitHub Releases](https://github.com/SteveJDK/laoluandesk/releases) 的自动更新机制（可在「设置 -> 自动更新」开关，**默认开启**）：桌面端（Windows / macOS / Arch Linux）在空闲无连接时后台静默校验 SHA-256 并自动升级（亦可点一键「更新」立即升级）；Android 端后台自动预下载并校验对应架构 APK，点一下「立即安装」即可调起系统安装器完成升级。
- **原生体验**：桌面端与移动端提供完整的远程控制、文件传输、剪贴板同步、音视频硬件编解码、多显示器切换与终端会话能力。

## 核心特性

- **开箱即用 P2P 直连**：默认启用直连监听服务，默认端口 **TCP `28118`**（可在「设置 -> 安全 -> 允许 IP 直接访问」自定义）。
- **自定义遮挡壁纸防窥与实体主机快捷键退出锁屏**：
  - **自定义遮挡壁纸模式（禁本地键鼠）**：远程连接后可在「显示」菜单随时开启遮挡壁纸，也可直接从主控端「上传自定义遮挡壁纸…」经 `28118/tcp` 加密通道持久化落盘至被控端程序数据目录（`privacy_wallpaper.png`）；被控主机所有物理显示器以**拉伸模式**全屏展示遮挡壁纸并屏蔽本地物理键鼠（防止路人窥屏或误碰），而主控端透过系统合成器排除机制（Windows `WDA_EXCLUDEFROMCAPTURE`、macOS `ScreenCaptureKit excludingWindows`、Linux KDE Wayland KWin 6.6+ `excludeFromCapture` / Hyprland `no_screen_share`）继续流畅查看和操控真实桌面；
  - **实体主机快捷键一键退出远控并锁屏**：在「设置 -> 安全」可开启并自定义物理主机紧急退出锁屏快捷键（默认开启，默认组合键 **`Ctrl+Alt+Shift+L`**）；仅响应被控机物理硬件键盘（忽略远端注入按键），即使在遮挡壁纸禁键鼠状态下按下也可瞬间解除遮挡、踢出所有远控连接并立即进入系统锁屏界面。
- **按连接网络精细开放 / 拉黑被控访问（`blocked-networks`）**：
  - 在「设置 -> 安全 -> 允许被远控的网络」中自动识别并列出当前设备已连接的各条网络（如 **有线网络 LAN 1 / LAN 2** 的网段、**无线网络 Wi-Fi** 的网段、**Tailscale 组网 `100.64.0.0/10`**、**VPN / 虚拟网络**等，多语言自动识别）；
  - **默认全允许**在所有已连接网络中被远控；一键关闭任意网络即可将该网卡/网段拉黑，同时阻断来自该网络的 `28118/tcp` 原生远控连接、`28117/tcp` 网页管理访问与 `28119/udp` 在线发现响应（并实时断开该网络上的存量被控会话，其他允许的网络与本机回环不受影响）。
- **面向 AI Agent 与自动化运维的无头 CLI（零新端口，100% 复用 `28118/tcp` 与 `28119/udp`）**：
  - 桌面端二进制原生内置纯命令行子系统 `laoluandesk cli`（不依赖任何 X11/Wayland 图形环境，不污染标准输出，支持 `LAOLUANDESK_PASSWORD` / `LAOLUANDESK_2FA` 环境变量与 `--json` 结构化输出），可直接给 Claude Code、Codex、Cindy、Cursor 等 AI Agent 当作免 SSH 的跨平台远程运维与视觉感知工具调用：
    - `laoluandesk cli discover --json`：复用 `28119/udp` 自动发现局域网与 Tailscale 在线主机；
    - `laoluandesk cli status <目标> --json`：毫秒级探测远端系统、版本、在线显示器分辨率与终端权限；
    - `laoluandesk cli exec <目标> [--cwd ...] [--timeout ...] [--json] -- <命令>`：非交互式管道执行（无 PTY 提示符与 ANSI 噪音，`stdout` / `stderr` 严格分离，超时自动清理整个远端子进程组并精准返回 `exit_code`）；
    - `laoluandesk cli shell <目标>`：复用 `28118/tcp` 打开交互式或管道式远程 PTY 终端；
    - `laoluandesk cli screenshot <目标> -o screen.jpg --quality 80 --max-width 1920`：按需抓单帧即断，被控端完成等比降采样与 JPEG/PNG 编码后再回传（相比原图无损 PNG **节省约 90% 流量**）；
    - `laoluandesk cli record <目标> --duration 15 -o capture.webm --fps 15`：直接订阅 `28118/tcp` 原生 **VP9 / AV1 / H.265 / H.264 帧间差分编码流**，主控端**零解码、零二次转码直封** `.webm` / `.mp4`（静止画面零冗余帧，比连续截图/MJPEG **省流 10~30 倍**）。
- **免客户端内置网页管理控制台（Web 管理 / 网页终端 / Web VNC 桌面）**：
  - 桌面被控主机内置完全离线的 Web 管理服务（零外部 CDN 依赖），默认端口 **TCP `28117`**，**默认关闭**，可在「设置 -> 安全 -> 启用网页管理界面」随时开启/关闭或修改端口（支持全语种自动识别），即时生效无需重启服务；
  - 浏览器打开 `http://<局域网或Tailscale IP>:28117` 认证后**默认进入「主机管理」基础页**（按需点击再开启终端或远程桌面，避免无谓唤醒屏幕采集），免装客户端提供三大能力：**主机基础管理与文件管理**（CPU / 内存与 Swap / 磁盘读写速率与分区占用 / 网络上下行吞吐四面板实时曲线图、运行时长与负载展示、当前连接查看与踢出、临时密码刷新、锁屏、**需权限校验与二次确认的主机重启**、目录浏览与文件上传下载）、**交互式网页终端**（真实 PTY 终端，支持 256 色/真彩色、中文输入与自适应窗口缩放）、**Web VNC 远程桌面**（多显示器切换、画质/帧率调节、全屏、剪贴板同步）；
  - **与客户端完全一致的安全认证与只读/控制权限**：采用 SHA-256 挑战-响应认证（明文密码不上网），共享客户端同一套临时/固定密码规则、2FA 双重验证、IP 黑白名单及防暴力猜密码锁定/自动轮换机制；Web 桌面的「只读观看 / 交互控制」切换与主机端「仅查看（只读）/ 完全控制 / 自定义权限」服务端双重强制校验与原生客户端保持一致。
- **局域网 + Tailscale 自动发现**：使用独立非标端口 **UDP `28119`**，同时支持：
  - 同网段局域网 UDP 广播发现；
  - 桌面端自动查询本机 Tailscale 在线节点（`100.64.0.0/10`、`fd7a:115c:a1e0::/48`）并发起单播发现；
  - 移动端被动学习并缓存对端 Tailscale 节点，跨网段刷新时直接单播探测在线状态。
- **多方式直接互联**：
  - 局域网 IP（如 `192.168.1.20`）
  - Tailscale IPv4 / IPv6（如 `100.88.1.10` 或 `[fd7a:115c:a1e0::1]`）
  - Tailscale MagicDNS / mDNS 主机名（如 `cachyos-t3`、`macbook.tailxxxx.ts.net`、`host.local`）
  - 自定义端口（如 `100.88.1.10:29000`）
  - 直接点击「发现」「最近访问」「收藏」卡片中的设备直连
- **全平台独立标识与签名**：
  - 应用名、二进制名、动态库（`liblaoluandesk.so` / `liblaoluandesk.dylib` / `liblaoluandesk.dll`）、URL Scheme（`laoluandesk://`）、D-Bus / MethodChannel（`com.laoluandesk.app/*`）全部独立；
  - Android 端使用独立包名 `com.laoluandesk.app`、独立无障碍/通知渠道标签及正式发布签名证书 `laoluandesk-release.jks`；
  - 全平台图标与托盘素材均为独立原创几何 P2P 图标。

## 网络与连接方式

| 用途 | 协议与默认端口 | 说明 |
| --- | --- | --- |
| 网页管理 / 终端 / Web VNC | **TCP `28117`** | **默认关闭**，可在「设置 -> 安全」开启并自定义端口；免装客户端浏览器直连 |
| 远程桌面点对点直连 | **TCP `28118`** | 默认启用，支持端到端加密（libsodium）与一次性/固定密码校验 |
| 局域网与 Tailscale 节点发现 | **UDP `28119`** | 局域网广播 + Tailscale 单播节点发现与在线状态探测 |

> 在开启系统防火墙的设备上，请放行局域网或 `tailscale0` 网卡上的 `TCP 28118` 与 `UDP 28119`（若启用了网页管理界面，请一并按需放行 `TCP 28117` 或自定义端口）。

## 目录结构

- `src/`：Rust 服务端、客户端会话、编解码、输入/剪贴板、局域网与 Tailscale 发现、跨平台系统服务
- `flutter/`：跨平台 Flutter UI（桌面端 `lib/desktop/`、移动端 `lib/mobile/`、共享状态与组件 `lib/common/`、`lib/models/`）及各平台原生 Runner（`linux/`、`macos/`、`windows/`、`android/`、`ios/`）
- `libs/hbb_common/`：共享网络协议、套接字封装、加密传输与配置存储
- `libs/base/`：客户端配置键、文件传输与跨平台基础工具
- `libs/scrap/`：跨平台屏幕采集（Wayland/PipeWire、DRM/KMS、X11、DXGI、ScreenCaptureKit、Android MediaProjection）与编解码
- `libs/enigo/`：跨平台键盘鼠标输入注入
- `libs/clipboard/`：文本与文件剪贴板同步
- `libs/portable/`：Windows 单文件便携/安装打包器
- `res/`：Arch `PKGBUILD`、systemd 服务、桌面入口文件、图标与打包配置
- `scripts/`：本机 Arch Linux 与 Android 构建脚本
- `.github/workflows/build-all.yml`：五端（macOS / Windows / Arch / Android / iOS）自动化构建工作流

更详细的分层架构与通信流程请阅读 [架构文档 (docs/ARCHITECTURE.md)](docs/ARCHITECTURE.md)。

## 构建与安装指南

### 1. GitHub Actions 五端自动化编译（3 小时冷静期合并打包 + 手动触发）

仓库内置五端自动化打包与 Release 发布流水线（`.github/workflows/build-all.yml`）：

1. **定时冷静期合并构建**：每 **3 小时**自动检查 `main` 分支是否有新提交，多次连续提交会自动合并为一次五端打包发布，避免频繁触发队列；
2. **随时手动打包**：进入仓库 **Actions -> `Build laoluandesk (macOS, Windows, Arch, Android, iOS)` -> `Run workflow`** 可立即触发全平台打包并更新 [GitHub Releases](https://github.com/SteveJDK/laoluandesk/releases)；
3. 流水线无需配置任何外部 Apple / Android 开发者凭据，并行产出：
   - **macOS**：`laoluandesk-<version>-macos-aarch64.dmg`、`laoluandesk-<version>-macos-x86_64.dmg`（首次从 Release 下载安装后若遇 macOS 隔离拦截，执行 `xattr -cr /Applications/laoluandesk.app` 即可）
   - **Windows**：`laoluandesk-<version>-windows-x86_64.exe`、`laoluandesk-<version>-windows-x86_64-bundle.zip`
   - **Arch Linux**：`laoluandesk-<version>-<pkgrel>-x86_64.pkg.tar.zst`
   - **Android**：`laoluandesk-<version>-android-arm64-v8a.apk`、`laoluandesk-<version>-android-armeabi-v7a.apk`
   - **iOS / iPadOS（无签名自签包）**：`laoluandesk-<version>-ios-arm64-unsigned.ipa`

> [!WARNING]
> **iOS 无签名安装包（`unsigned.ipa`）安装须知**：
> - Releases 中发布的 `laoluandesk-<version>-ios-arm64-unsigned.ipa` 为**未签名（Unsigned）真机安装包**，未内置任何 Apple 开发者证书或描述文件（Provisioning Profile），**无法在普通未越狱设备上直接点击安装，需要使用者具备一定的 iOS 自签名 / 侧载技术能力**。
> - 已裁剪所有付费开发者专属 Entitlements，兼容主流自签/侧载方案：可使用 **Sideloadly / AltStore / SideStore**（配合个人免费或付费 Apple ID 自签，免费 ID 需按工具机制 7 天续签）、**Feather / ESign（轻松签）**（配合个人证书重签）或 **TrollStore（巨魔商店）** 安装。
> - 受 iOS 系统沙盒限制，iOS / iPadOS 端仅作为**主控端**使用（完整支持局域网 `28119/udp` 自动发现及局域网 / Tailscale `28118/tcp` 点对点远控其他桌面与 Android 设备），不支持被远程控制。

### 2. 本机快速构建 Arch Linux 与 Android 安装包

```bash
# 本机增量打包 Arch Linux 并可使用 sudo pacman -U 安装
./scripts/build-arch-local.sh

# 本机容器缓存增量打包 Android arm64-v8a APK
./scripts/build-android-local.sh
```

## 团队协作与 PR 自动评级 / 自动审批

仓库已启用 **100 分制五维 PR 自动评级、自动 Approve 与自动 Squash 合并**（详见 [`.github/CONTRIBUTING.md`](.github/CONTRIBUTING.md)）：

- **受信任同事授权**：在 GitHub **Settings -> Collaborators** 邀请同事账号（Write 及以上权限），或将同事 GitHub 用户名加入 [`.github/pr-policy.json`](.github/pr-policy.json) 的 `trusted_authors`（支持 Fork PR）；
- **自动评级与合并**：受信任成员提交的 PR 达到 **S / A / B 级（≥70 分）** 且未触碰高危路径或去中心化红线时，机器人将自动打上 `grade/*`、`risk/*`、`size/*` 标签，出具评分报告并自动 **Approve + Squash Merge** 合入 `main`；
- **安全护栏**：外部陌生人 PR 仅自动评级不自动放行；涉及 CI 工作流、密钥红线、中心化域名或超大改动（>1200 行）的 PR 自动拦截转人工确认。

## 许可证

遵循 [MIT + NO CLAUDE License (MITNC-1.0)](LICENSE) 协议（`LicenseRef-MITNC-1.0`）。
