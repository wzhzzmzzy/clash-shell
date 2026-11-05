# Changelog

## 0.2.0 — 2026-11-05

### Added

- Vim range selection in both Rules columns: press `v`, move to extend or shrink the range, then Space to refresh selected Providers or disable selected rules. Esc exits selection. Filtered-out rows are never included.
- Current active connection count beside `Traffic · last 120s`, independent of paused or filtered connection views.
- A unified Backend settings tab for External connections and Managed core controls, including a macOS login startup switch.

### Improved

- Removed Live badges. Failed and unknown latency states have separate labels; zero counts are hidden and untested members stay blank.
- Indexed proxy member sources for responsive rendering of large groups.
- Batch connection closure shares one client and verifies the batch with three connection snapshots, while preserving the original connection ID set and unknown-outcome handling.
- Settings navigation uses the same visible rows and boundary behavior with or without a filter.

### Fixed

- Managed settings can no longer silently fall back to temporary runtime changes when the controller is unavailable.
- Same-named groups, Proxy Providers and Rule Providers retain independent action results.
- Stopping or detaching a managed core marks retained data stale, cancels pending routing work and rejects old session results.
- Managed core and controller logs now have bounded retention, with two files of up to 4 MiB each per log.
- Active configuration refresh validates once; inactive refresh validates and saves only its own profile, without rewriting the active configuration. Failed updates preserve the previous configuration.

External mode remains the default. Managed features control only the core started by clash-shell; quitting the TUI leaves that core running. Login startup is currently available on macOS.
