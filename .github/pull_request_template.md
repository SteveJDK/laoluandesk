## Summary

<!-- Describe what this change does and why. -->

## Verification

- Platforms tested (macOS / Windows / Arch Linux / Android / iOS):
- Direct P2P (TCP 28118) & Discovery (UDP 28119) verified over LAN / Tailscale:
- Build / unit test results:

## Checklist

- [ ] No central server, relay, or external telemetry endpoints introduced.
- [ ] All platform identifiers remain consistent with `laoluandesk` / `com.laoluandesk.app`.
- [ ] Android JNI natives remain exclusively in `ffi.FFI` (`Java_ffi_FFI_*`).
