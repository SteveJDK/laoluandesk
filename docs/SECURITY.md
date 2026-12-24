# Security Overview

## Network Boundary

- `laoluandesk` operates strictly in **serverless peer-to-peer mode** for LAN and Tailscale private networks.
- No public rendezvous server, relay server, API endpoint, or auto-update server is contacted.
- Discovery UDP (`28119`) only accepts and responds to pings from local/private/link-local/loopback subnets and Tailscale address ranges (`100.64.0.0/10`, `fc00::/7`, `fe80::/10`).

## Session Encryption & Authentication

- All direct TCP sessions on port `28118` perform end-to-end key exchange and authenticated encryption via `libsodium`.
- Incoming connections require either explicit interactive user approval or a valid one-time / permanent password configured on the host.
- Android screen capture and remote touch require explicit Android system permission grants (`MediaProjection` and `AccessibilityService`).
- iOS / iPadOS operates strictly as an outgoing P2P controller (`NSLocalNetworkUsageDescription` for LAN/Tailscale discovery & direct control) and ships as an unsigned `.ipa` with zero paid-only entitlements so users control their own signing identity during sideloading.

## Operational Recommendations

- Restrict `TCP 28118` and `UDP 28119` in host firewalls to trusted LAN interfaces and the `tailscale0` / Tailscale WireGuard interface.
- Rotate permanent passwords periodically and store your Android release signing keystore (`flutter/android/app/laoluandesk-release.jks`) securely in private repositories.
