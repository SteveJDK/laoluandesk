<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="../res/logo_dark.png">
    <source media="(prefers-color-scheme: light)" srcset="../res/logo_light.png">
    <img src="../res/logo_light.png" alt="laoluandesk" width="180">
  </picture>
</p>

# laoluandesk

A serverless, peer-to-peer remote desktop application built with Rust and Flutter for pure **LAN** and **Tailscale** private networks.

- [中文说明 (README.md)](../README.md)
- [Architecture Guide (ARCHITECTURE.md)](ARCHITECTURE.md)
- [Security Overview (SECURITY.md)](SECURITY.md)

## Highlights

- **Zero Central Servers**: No public rendezvous servers, relay servers, telemetry, or external update checks.
- **Direct P2P Out of the Box**: Direct IP listener (`direct-server`) is enabled by default on **TCP `28118`**.
- **LAN + Tailscale Auto-Discovery**: Uses **UDP `28119`** for LAN broadcast discovery and automatic Tailscale peer unicast discovery (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`), plus P2P online status probing.
- **Direct Addressing**: Connect by LAN IP, Tailscale IPv4/IPv6, Tailscale MagicDNS hostname, `host:port`, or discovered/recent/favorite peer cards.
- **Cross-Platform**: Supports **macOS** (Apple Silicon & Intel), **Windows** (x86_64), **Arch Linux** (`.pkg.tar.zst`), and **Android** (`com.laoluandesk.app`, release-signed APK).

## Build

### GitHub Actions (All 4 Platforms)

Push the repository to your private GitHub repo and run **Actions -> `Build laoluandesk (macOS, Windows, Arch, Android)`** (`.github/workflows/build-all.yml`), or push a `v*` tag to publish release artifacts for macOS, Windows, Arch Linux, and Android.

### Local Build (Arch Linux / Android)

```bash
# Arch Linux (.pkg.tar.zst)
./scripts/build-arch.sh

# Android Release APK
export VCPKG_ROOT=/path/to/vcpkg
export ANDROID_NDK_HOME=$HOME/Android/Sdk/ndk/<ndk-version>
./scripts/build-android.sh arm64-v8a
```

## License

Licensed under the [MIT + NO CLAUDE License (MITNC-1.0)](../LICENSE) (`LicenseRef-MITNC-1.0`).
