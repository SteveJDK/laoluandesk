<p align="center">
  <img src="../res/logo_light.png" alt="laoluandesk" width="180">
</p>

# laoluandesk

A serverless, peer-to-peer remote desktop application built with Rust and Flutter for pure **LAN** and **Tailscale** private networks.

- [中文说明 (README.md)](../README.md)
- [Architecture Guide (ARCHITECTURE.md)](ARCHITECTURE.md)
- [Security Overview (SECURITY.md)](SECURITY.md)
- [Contributing & PR Auto-Review (../.github/CONTRIBUTING.md)](../.github/CONTRIBUTING.md)

## Highlights

- **Zero Central Servers & Pure Direct Addressing (No Random Numeric IDs)**: No public rendezvous servers, relay servers, random 9-digit numeric IDs, ID whitelists, account login, chat popups, or telemetry — every platform connects directly by **LAN IP, Tailscale IP, MagicDNS / mDNS hostname, or discovered peer card**.
- **GitHub Release Auto-Update**: Monitors [SteveJDK/laoluandesk Releases](https://github.com/SteveJDK/laoluandesk/releases) (`Auto update` toggle in Settings, **ON by default**) with SHA-256 verification — silent idle background updates & one-click GUI updates on Windows, macOS, and Arch Linux, plus background APK pre-download & one-tap native installation on Android.
- **Direct P2P Out of the Box**: Direct IP listener (`direct-server`) is enabled by default on **TCP `28118`**.
- **Per-Network Remote Control Access Selection (`blocked-networks`)**: **Settings → Security → Allowed Networks for Remote Control** automatically detects and lists all connected networks on the device (e.g., **Wired LAN 1 / LAN 2** subnets, **Wi-Fi** subnet, **Tailscale** `100.64.0.0/10`, and **VPN / Virtual** subnets). Incoming remote control is **allowed on all networks by default**; toggling any network off blacklists that interface/subnet across `28118/tcp` P2P sessions, `28117/tcp` Web management, and `28119/udp` discovery (immediately disconnecting active sessions on that network while keeping other allowed networks open).
- **AI-Agent-Ready Headless P2P CLI (Zero Extra Ports — Reuses `28118/tcp` & `28119/udp`)**: Desktop binaries ship `laoluandesk cli` (`discover`, `status`, `exec`, `shell`, `screenshot`, `record`) with `--json` output and `LAOLUANDESK_PASSWORD` env auth — providing clean non-interactive `stdout`/`stderr`/`exit_code` command execution with process-group timeout cleanup, ~90%-smaller server-resized JPEG/PNG single-frame screenshots, and zero-re-encode VP9/AV1/H.265/H.264 delta-frame `.webm`/`.mp4` screen recordings.
- **Clientless Embedded Web Management, Terminal & Web VNC Desktop**: Desktop controlled hosts embed a zero-CDN offline Web console on **TCP `28117`** (**OFF by default**, configurable in **Settings → Security → Enable Web management interface** with automatic multilingual localization). Opening `http://<lan-or-tailscale-ip>:28117` lands on the **Host Management dashboard by default** with real-time CPU, Memory/Swap, Disk I/O & partition usage, and Network RX/TX throughput charts, active session management, two-step confirmed host reboot, and file manager, plus on-demand interactive PTY Web Terminal and live Web VNC Desktop — enforcing the exact same SHA-256 challenge-response authentication, 2FA, IP whitelist/blacklist, anti-brute-force lockouts, and View-Only vs Full-Control permission model as the native client.
- **LAN + Tailscale Auto-Discovery**: Uses **UDP `28119`** for LAN broadcast discovery and automatic Tailscale peer unicast announcements/discovery (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`), plus P2P online status probing.
- **Direct Addressing**: Connect by LAN IP, Tailscale IPv4/IPv6, Tailscale MagicDNS hostname, `host:port`, or discovered/recent/favorite peer cards.
- **5-Platform Coverage**: Supports **macOS** (Apple Silicon & Intel), **Windows** (`x86_64`), **Arch Linux** (`x86_64` `.pkg.tar.zst`), **Android** (`arm64-v8a` & `armeabi-v7a`, release-signed APK), and **iOS / iPadOS** (`arm64` unsigned `.ipa` outgoing P2P controller).

## Build & Installation

### 1. GitHub Actions (All 5 Platforms — 3-Hour Cooldown + Manual Dispatch)

`.github/workflows/build-all.yml` builds and publishes all 5 platforms without requiring any external Apple or Android developer credentials:

- **Scheduled 3-Hour Cooldown**: Checks `main` every 3 hours and batches multiple merged commits into a single multi-platform release build.
- **Manual On-Demand Packaging**: Trigger **Actions → `Build laoluandesk (macOS, Windows, Arch, Android, iOS)` → `Run workflow`** anytime to publish directly to [GitHub Releases](https://github.com/SteveJDK/laoluandesk/releases).

> [!WARNING]
> **Unsigned iOS Package (`laoluandesk-<version>-ios-arm64-unsigned.ipa`) Notice**:
> - The iOS `.ipa` published on GitHub Releases is **unsigned** (built with `--no-codesign` and zero bundled Apple Developer certificates or provisioning profiles). **It cannot be installed directly via Safari/AirDrop on stock devices and requires technical iOS sideloading / self-signing familiarity.**
> - All paid-only Apple entitlements have been stripped for maximum compatibility: sign and sideload it yourself using **Sideloadly / AltStore / SideStore** (works with a free or paid personal Apple ID; free IDs require 7-day refresh), **Feather / ESign** (with your own certificate), or install directly via **TrollStore** on supported iOS versions.
> - Due to iOS OS sandbox constraints, iOS / iPadOS acts strictly as an **outgoing P2P controller** (discovering via UDP `28119` and controlling macOS, Windows, Arch Linux, and Android hosts over TCP `28118`).

### 2. Fast Local Builds (Arch Linux / Android)

```bash
# Incremental local Arch Linux package (.pkg.tar.zst)
./scripts/build-arch-local.sh

# Incremental cached containerized Android arm64-v8a APK
./scripts/build-android-local.sh
```

## License

Licensed under the [MIT + NO CLAUDE License (MITNC-1.0)](../LICENSE) (`LicenseRef-MITNC-1.0`).
