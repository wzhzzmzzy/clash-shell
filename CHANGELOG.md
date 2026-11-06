# Changelog

## 0.3.3 — 2026-11-06

### Fixed

- Large Proxy Provider catalogs no longer block latency tests with “Proxy sources unavailable”. HTTP response bodies now allow up to 16 MiB instead of 1 MiB, while keeping streamed size checks and the 1 MiB WebSocket limit.
- Added regression coverage for loading and testing large catalogs, and for rejecting oversized chunked responses.

## 0.3.2 — 2026-11-06

### Changed

- Space now selects the highlighted Proxy member directly, including nested groups, while keeping the current group expanded and the member highlighted.
- Removed subgroup drill-down. Press Esc to return to the group cards, then expand a group there to edit its own members. The existing `s` subgroup-selection shortcut remains available; Enter still does not change proxy selection.
- Updated the Proxy shortcut hint to `␣ select` and aligned Help and README with the new behavior.

Existing selection verification, duplicate-write protection and related-connection handling remain in place.

## 0.3.1 — 2026-11-05

### Added

- Linux login startup through a systemd user service and Windows login startup through a current-user Task Scheduler task, using the existing Backend → Managed → Start at login switch.
- Native service/task verification in Linux and Windows CI, including enabled-state readback, configuration ownership checks and confirmation that toggling startup preserves the running controller.

### Fixed

- Managed mode now starts on the main dashboard without opening Backend settings, whether restored from saved configuration or selected with `--managed`. Automatic connection and manual settings access still work.
- Windows managed controllers, cores and configuration validators start without extra console windows.
- Windows startup ownership is checked by SID, including Task Scheduler short-name readback. Managed readiness uses a separate lightweight request, so slow Windows system queries cannot block startup. Login startup is inspected when Backend settings are opened.
- Enabling login startup requires an absolute core executable path, avoiding dependence on an interactive shell's PATH.

Login startup changes do not start or stop the current core. Quitting the TUI leaves the managed core running; an explicit Stop remains respected. Linux requires a systemd user session. Windows uses the current user's interactive login token without storing a password or requesting elevation. Existing startup registrations for another configuration are preserved.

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
