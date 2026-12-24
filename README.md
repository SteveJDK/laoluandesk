<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="res/logo_dark.png">
    <source media="(prefers-color-scheme: light)" srcset="res/logo_light.png">
    <img src="res/logo_light.png" alt="laoluandesk" width="180">
  </picture><br>
  <b>laoluandesk</b><br>
  无中心节点的纯局域网与 Tailscale 点对点（P2P）远程桌面软件<br>
  <a href="docs/ARCHITECTURE.md">架构文档</a> •
  <a href="#核心特性">核心特性</a> •
  <a href="#网络与连接方式">连接方式</a> •
  <a href="#构建指南">构建指南</a> •
  <a href="docs/README-EN.md">English</a> •
  <a href="docs/SECURITY.md">安全说明</a>
</p>

## 简介

`laoluandesk` 是一款基于 Rust 核心与 Flutter 界面构建的跨平台远程桌面软件，专为**纯局域网（LAN）**与 **Tailscale 私有组网**环境设计：

- **零中心节点**：不依赖任何公网中继服务器、ID 注册服务器或外部 API，无版本更新轮询与外部遥测。
- **四端全覆盖**：原生支持 **macOS（Apple Silicon / Intel）**、**Windows（x86_64）**、**Arch Linux（x86_64 `.pkg.tar.zst`）** 与 **Android（arm64-v8a / armeabi-v7a）**。
- **原生体验**：桌面端与移动端提供完整的远程控制、文件传输、剪贴板同步、音视频硬件编解码、多显示器切换与终端会话能力。

## 核心特性

- **开箱即用 P2P 直连**：默认启用直连监听服务，默认端口 **TCP `28118`**（可在「设置 -> 安全 -> 直接 IP 访问」自定义）。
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
| 远程桌面点对点直连 | **TCP `28118`** | 默认启用，支持端到端加密（libsodium）与一次性/固定密码校验 |
| 局域网与 Tailscale 节点发现 | **UDP `28119`** | 局域网广播 + Tailscale 单播节点发现与在线状态探测 |

> 在开启系统防火墙的设备上，请放行局域网或 `tailscale0` 网卡上的 `TCP 28118` 与 `UDP 28119`。

## 目录结构

- `src/`：Rust 服务端、客户端会话、编解码、输入/剪贴板、局域网与 Tailscale 发现、跨平台系统服务
- `flutter/`：跨平台 Flutter UI（桌面端 `lib/desktop/`、移动端 `lib/mobile/`、共享状态与组件 `lib/common/`、`lib/models/`）及各平台原生 Runner（`linux/`、`macos/`、`windows/`、`android/`）
- `libs/hbb_common/`：共享网络协议、套接字封装、加密传输与配置存储
- `libs/base/`：客户端配置键、文件传输与跨平台基础工具
- `libs/scrap/`：跨平台屏幕采集（Wayland/PipeWire、DRM/KMS、X11、DXGI、ScreenCaptureKit、Android MediaProjection）与编解码
- `libs/enigo/`：跨平台键盘鼠标输入注入
- `libs/clipboard/`：文本与文件剪贴板同步
- `libs/portable/`：Windows 单文件便携/安装打包器
- `res/`：Arch `PKGBUILD`、systemd 服务、桌面入口文件、图标与打包配置
- `scripts/`：本机 Arch Linux 与 Android 构建脚本
- `.github/workflows/build-all.yml`：四端（macOS / Windows / Arch / Android）自动化构建工作流

更详细的分层架构与通信流程请阅读 [架构文档 (docs/ARCHITECTURE.md)](docs/ARCHITECTURE.md)。

## 构建指南

### 1. GitHub Actions 四端一键云端编译（推荐）

将仓库推送至你的私有 GitHub 仓库后：

1. 进入仓库 **Actions -> `Build laoluandesk (macOS, Windows, Arch, Android)`**；
2. 点击 **Run workflow**（或推送 `v*` 标签自动创建 Release）；
3. 流水线无需配置额外外部签名密钥，将并行构建并产出：
   - **macOS**：`laoluandesk-<version>-macos-aarch64.dmg`、`laoluandesk-<version>-macos-x86_64.dmg`
   - **Windows**：`laoluandesk-<version>-windows-x86_64.exe`、`laoluandesk-<version>-windows-x86_64-bundle.zip`
   - **Arch Linux**：`laoluandesk-<version>-0-x86_64.pkg.tar.zst`
   - **Android**：`laoluandesk-<version>-android-arm64-v8a.apk`、`laoluandesk-<version>-android-armeabi-v7a.apk`

### 2. 本机构建 Arch Linux 安装包

```bash
# 使用系统 pkg-config 依赖（opus / libvpx / aom / libyuv / libsodium）
./scripts/build-arch.sh
sudo pacman -U res/laoluandesk-*-x86_64.pkg.tar.zst
```

### 3. 本机构建 Android APK

```bash
export VCPKG_ROOT=/path/to/vcpkg
export ANDROID_NDK_HOME=$HOME/Android/Sdk/ndk/<ndk-version>
./scripts/build-android.sh arm64-v8a
```

## 许可证

遵循 [MIT + NO CLAUDE License (MITNC-1.0)](LICENSE) 协议（`LicenseRef-MITNC-1.0`）。
