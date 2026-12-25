# Security Overview

## Network Boundary

- `laoluandesk` operates strictly in **serverless peer-to-peer mode** for LAN and Tailscale private networks, using direct IP / hostname addressing with no central numeric ID registry.
- No public rendezvous server, relay server, or third-party telemetry endpoint is ever contacted. Optional auto-update checks query only official `SteveJDK/laoluandesk` GitHub Releases over HTTPS with SHA-256 verification and can be disabled in Settings.
- **Per-Network Access Selection & Blacklisting (`blocked-networks`)**: Incoming remote control is allowed on all connected networks by default, and individual interfaces/subnets (e.g., Wired LAN 1, Wired LAN 2, Wi-Fi, Tailscale `100.64.0.0/10` + `fd7a:115c:a1e0::/48`, VPN) can be blacklisted in Settings — checking both peer source IP and receiving local interface IP across `TCP 28118`, `TCP 28117`, and `UDP 28119`, and immediately disconnecting active sessions on newly blacklisted networks.
- Discovery UDP (`28119`) only accepts and responds to pings from local/private/link-local/loopback subnets and Tailscale address ranges (`100.64.0.0/10`, `fc00::/7`, `fe80::/10`) that are not blacklisted.

## Session Encryption & Authentication

- All direct TCP sessions on port `28118` perform end-to-end key exchange and authenticated encryption via `libsodium`.
- Incoming connections require either explicit interactive user approval or a valid one-time / permanent password configured on the host.
- **Embedded Web Management (`TCP 28117`, disabled by default)**:
  - Does not listen on any port unless explicitly enabled by the host user (`allow-web-admin = Y`). Disabling it immediately closes the listening socket and revokes all active HTTP/WebSocket sessions.
  - Uses one-time cryptographic challenges (`SHA256(SHA256(password || salt) || challenge)`) with constant-time verification so plaintext passwords are never transmitted over HTTP, even on non-HTTPS LAN/Tailscale links.
  - Shares the **exact in-memory anti-brute-force state** (`LOGIN_FAILURES` per-IP >6/min and >30 total lockouts, IPv6 `/64`/`/56`/`/48` netblock caps, and 10-failure automatic temporary password rotation) as well as IP blacklist/whitelist (`ip-blacklist`, `whitelist`) and TOTP 2FA (`auth_2fa`) with native P2P port `28118`, preventing attackers from bypassing lockouts across ports.
  - Protects authenticated sessions with 256-bit `HttpOnly; SameSite=Strict` cookies, IP binding, 256-bit `X-CSRF-Token` validation, strict `Origin == Host` checks on all state-changing POST and WebSocket upgrade requests (blocking CSRF and CSWSH), and server-side dynamic enforcement of `access-mode` (`view` read-only vs `full` vs `custom` `enable-keyboard` / `enable-clipboard` / `enable-terminal` / `enable-file-transfer`).
- Android screen capture and remote touch require explicit Android system permission grants (`MediaProjection` and `AccessibilityService`).
- iOS / iPadOS operates strictly as an outgoing P2P controller (`NSLocalNetworkUsageDescription` for LAN/Tailscale discovery & direct control) and ships as an unsigned `.ipa` with zero paid-only entitlements so users control their own signing identity during sideloading.

## Operational Recommendations

- Restrict `TCP 28118`, `UDP 28119`, and (when enabled) `TCP 28117` in host firewalls to trusted LAN interfaces and the `tailscale0` / Tailscale WireGuard interface. For remote browser access across untrusted networks, access the Web console over your encrypted Tailscale WireGuard IP (`100.x.y.z:28117`).
- Rotate permanent passwords periodically and store your Android release signing keystore (`flutter/android/app/laoluandesk-release.jks`) securely in private repositories.
