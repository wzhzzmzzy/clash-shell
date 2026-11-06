# clash-shell

An English terminal dashboard for local or remote mihomo, with optional management of a separate local core.

The current build displays live upload/download speed, core totals, memory, active connections and logs. It includes named backend profiles, temporary CLI connections, authentication, TLS, independent stream recovery and a 120-second history with gaps for missing data. Chart positions hold the most recent sample for less than two seconds, preserving explicit missing samples and stale intervals; scheduler jitter no longer creates empty buckets. The terminal redraws at most ten times per second. The dashboard has three optional panels with actions in their bottom borders, a two-line footer with global keys on the left and backend status on the right, and Braille graphs. Settings → Palette offers Catppuccin Mocha (default) and Monokai, with bold orange shortcut keys, mauve (Catppuccin) or green (Monokai) focus and contrasting selections; adjacent panel hints are separated by border strokes. Known zero/very low graph samples keep a one-dot baseline; missing samples stay blank.

Connections supports stable selection, speeds, details and confirmed closure. Logs supports independent pause/follow controls and a persisted subscription level. Proxy supports nested groups, selection, manual pins and per-member latency tests. Rules uses separate Provider and global-rule columns with refresh and runtime enable/disable. Proxy Providers supports updates and health checks from Settings. Settings uses eight top tabs: Core, TUN, Tests, Logs, Providers, Backend, Actions and Palette. Backend switches between External connection profiles and Managed core controls. Runtime settings and confirmed backend maintenance are connected. Filter is shared across the data and Settings tabs; `?` opens help.

## Download

Get a standalone executable from [GitHub Releases](https://github.com/wzhzzmzzy/clash-shell/releases/latest). Download the archive for your system, extract it, and run `clash-shell` (`clash-shell.exe` on Windows). Rust is only needed to build from source. Release assets have the same access permissions as this repository.

| System | Architecture | Archive suffix |
| --- | --- | --- |
| Linux (glibc 2.35+) | x86-64 | `x86_64-unknown-linux-gnu.tar.gz` |
| Linux (glibc 2.35+) | ARM64 | `aarch64-unknown-linux-gnu.tar.gz` |
| macOS 11+ | Intel | `x86_64-apple-darwin.tar.gz` |
| macOS 11+ | Apple Silicon | `aarch64-apple-darwin.tar.gz` |
| Windows | x86-64 | `x86_64-pc-windows-msvc.zip` |
| Windows | ARM64 | `aarch64-pc-windows-msvc.zip` |

Every archive includes the executable, README and GPL-3.0 license. `SHA256SUMS` verifies the archives (`sha256sum --check SHA256SUMS` on Linux; `shasum -a 256` on macOS; `Get-FileHash -Algorithm SHA256` in PowerShell). Binaries are not code-signed or notarized.

## Run

Run the executable directly. From this repository, build it once and start it:

```sh
cargo build --release --locked
./target/release/clash-shell
```

The binary needs neither `run.sh` nor Rust/Cargo at runtime and can be copied elsewhere on a compatible system. The macOS build uses macOS system libraries. For source development, `bash run.sh` is an optional wrapper that runs an incremental debug build before launching `target/debug/clash-shell`, so it cannot silently launch an older build after edits.

Tested with Rust/Cargo 1.96.1 on macOS 26.2 arm64. The manifest declares Rust 1.89, but that minimum toolchain and native Linux/Windows operation have not been tested.

The first launch opens the connection form. Tab / Shift+Tab selects a field; Enter edits it; Enter accepts the edit and Esc discards it. Ctrl+U clears the field. Select **Connect** and press Enter or Space. A successful connection saves the named profile and connects; a failed connection or save keeps the draft available. Subsequent launches reconnect to the last profile.

For a temporary connection:

```sh
./target/release/clash-shell --host 127.0.0.1 --port 9090 --scheme http
./target/release/clash-shell --help
```

`--host`, `--port`, `--scheme` and `--secret` override the last profile for this run only. A changed address never inherits its Secret: without an explicit `--secret`, it opens the form for confirmation. The form masks secrets; using it also avoids putting a secret in shell history or process arguments. `--config PATH` selects a separate local configuration file.

## Optional managed core

External mode is the default: connect to a core you already manage. Opening Settings → Backend in External mode does not start anything. External shows saved connection addresses: choose one to connect, `e` to edit its address/secret, or Add connection / `n` to add one. Choose **Mode → Managed** to opt in, set **Core executable** to an installed Mihomo binary (default: `mihomo` on PATH), then **Import configuration file** or **Subscribe configuration URL**. Enter a name and path/URL using Tab; Enter imports it. Select an imported configuration and press Enter to activate it. `u` updates the selected source; `d` removes an inactive configuration after confirmation. Subscriptions accept complete Mihomo YAML over HTTP(S), up to 8 MiB; node-only/base64 subscriptions require conversion elsewhere. Downloads use a direct connection and updates are manual.

The dedicated directory is `$XDG_CONFIG_HOME/clash-shell/managed` when XDG_CONFIG_HOME is absolute, otherwise `~/.config/clash-shell/managed`. Choose another empty directory with:

```sh
./target/release/clash-shell --managed --managed-dir /absolute/dedicated/directory --core-binary /absolute/path/to/mihomo
```

Imported source files are copied, with subscription URLs, the current configuration and persistent Core/TUN overrides saved separately. A selected configuration is validated with Mihomo before application. Failed downloads or validation retain the previous configuration; apply/save failures attempt recovery and report whether it succeeded. Unix directories use `0700` and configuration files `0600`; URLs and secrets are plaintext in that private directory. File Providers must use paths relative to `managed/core`; referenced local files must already be present there. HTTP Provider caches are scoped to each managed configuration.

The managed API binds to loopback with a generated secret. A separate free mixed proxy port is selected on first use; view/change it in Settings → Core. HTTP/SOCKS/redir/tproxy ports start disabled, LAN access is off and TUN starts disabled. The application does not change system proxy settings. In managed mode, Core/TUN edits are marked **Persistent** and survive core restart, configuration switches and subscription updates. Rule toggles remain runtime only; proxy selection retention follows the core's own `store-selected` setting.

Quitting the TUI leaves the managed core and its controller running. Subsequent launches reconnect using the saved mode. **Stop managed core** stops only the owned child; **Mode → External** changes the saved mode and leaves a running managed core alone. Returning to a saved backend also selects External mode. CLI host/port overrides use External for that run. Reload/Restart in Actions use the managed controller; upgrading its binary means stopping it, replacing/choosing the executable, then starting again. No automatic binary download or scheduled subscription update is installed.

Managed mode opens on the main dashboard and connects automatically. Press `,` to open Settings when needed.

**Backend → Managed → Start at login** enables or disables login startup for this managed directory on macOS, Linux and Windows. Enable it after selecting an absolute Mihomo executable path and starting the managed core. It restores the saved core running/stopped state after login, without opening the TUI. Enabling/disabling it never starts or stops the current core, and quitting the TUI keeps it running.

- macOS uses a user LaunchAgent (`local.clash-shell.managed`).
- Linux uses a systemd user service (`clash-shell-managed.service`) under `$XDG_CONFIG_HOME/systemd/user` (default `~/.config/systemd/user`). It requires a working systemd user session; systems without one show Unavailable. No root access or lingering is enabled by the app.
- Windows uses a Task Scheduler logon task for the current user (`ClashShell.Managed.<user SID>`), with no password or elevation. Windows PowerShell and Task Scheduler must be available. The task has no time limit or battery shutdown, and the background processes do not retain a console window.

The setting reads actual OS state. Existing matching entries are reused; a different managed directory or an incompatible edited definition is preserved and reported as unavailable. One managed directory per OS user can own login startup. Moving the executable or managed directory requires updating its registration.

## Keys

| Key | Action |
| --- | --- |
| `c` / `o` / `p` / `r` | Show and focus Connections / Logs / Proxy / Rules |
| `[` / `]`, Tab | Switch between visible interactive panels |
| `1` / `2` / `3` | Toggle Overview / Connections-Logs / Proxy-Rules; keys appear in panel titles |
| `,` | Open Settings outside text editing |
| `h/l` / Left/Right in Settings | Switch top tabs; opening Settings selects Core |
| `j/k` / Up/Down in Settings | Select a setting; Enter edits, Enter saves, Esc cancels |
| `j` / `k`, arrows | Move a row or field; scroll details/help |
| `gg` / `G`, Ctrl+u / Ctrl+d | First / last row or page; Logs `G` resumes following |
| `i` / Space / Enter in Connections | Open the shared details and close dialog; Yes / No defaults to No |
| `h` / `l`, left / right in connection details | Select Yes / No; Space or Enter activates it |
| `i` / Space in Logs | Open full details; Enter does nothing |
| `u` in Connections / Logs | Toggle pause for this tab |
| Space in Proxy | Expand a group; select the highlighted member, including subgroups |
| `s` / `a` in Proxy | Select the highlighted subgroup for its parent / restore automatic selection |
| `e` / `i` in Proxy | Test direct members / show complete details; Enter never changes selection |
| `h` / `l` in Rules | Switch between Rule Providers and global Rules |
| Space / `i` in Rules | Refresh a Provider or toggle a rule / show complete details |
| `v` in Rules | Enter range selection in either column; move to extend/shrink, Space refreshes selected Providers or disables selected rules, Esc exits |
| `/` | Edit global Filter on the penultimate line; Enter selects the first visible result |
| Space or `u` / `e` in Proxy Providers | Update / health-check the selected Provider |
| `U` / `E` in Proxy Providers | Update / health-check all; inspect each result with `i` |
| Esc after a query | Close the current overlay first; on the dashboard, clear Filter before normal navigation |
| `n` / `e` in profiles | Create / edit a profile |
| Enter / Space in profiles | Connect to the selected profile |
| `?` | Open keyboard help |
| Esc | Cancel edit, return from the current overlay or expanded Proxy; otherwise quit |
| `q` | Close the current overlay or cancel confirmation first; otherwise quit; ordinary text while editing |
| Ctrl+C | Quit in any context |

Mouse clicks select panels, tabs, rows, fields and profiles, or activate buttons. The wheel moves through the pointed-at panel or the current overlay. Proxy arrows and `hjkl` follow the visible grid; `gg` / `G` move to its first / last item. At least 80×24 cells are required; smaller windows display a size hint and accept only back/exit keys; hidden text input stays suspended. Below 120×36 the dashboard uses a compact summary. Every shortcut key is bold orange; help retains the Vim bindings. Fullwidth ASCII shortcuts and Chinese punctuation (`，。 【】`) are normalized outside text editing; names, URLs and secrets retain their original Unicode. Numeric panel toggles remain active even when all panels are hidden; Settings contains runtime configuration, local preferences, Providers, Backend and confirmed maintenance actions.

Connections pause freezes its displayed snapshot while the live collection keeps updating. Closing always rechecks the same connection ID against a fresh HTTP snapshot. A disappeared target reports Already closed; timeout reports an unknown outcome and does not retry automatically. A successful close is read back before reporting completion.

Logs pause keeps existing records and drops new arrivals; the title displays **[PAUSE]**. Scrolling up stops following but continues receiving. `G` resumes following without unpausing. The ring retains up to 1000 records and 8 MiB of message text; an evicted selection moves to the earliest remaining record and stays in reading mode. An open detail retains its own snapshot until closed. Subscription defaults to Info and can be changed via `,` → Logs; this changes `/logs?level=…`, not the core's `log-level`, and does not fetch older messages.

Proxy group cards follow the configuration order exposed by the core’s Compatible `default` provider; a core without it falls back to `GLOBAL.all`, with omitted groups appended deterministically. Proxy cards show the current `now` separately from the highlighted candidate; automatic groups show Auto, Manual Pin or Pin unknown. Space selects the highlighted member for the current group, including subgroups, and keeps the group expanded. `s` also selects a subgroup. Esc returns to the group cards; expand a subgroup there to change its own members. LoadBalance cannot be selected manually. Latency tests preserve member order and use each node's actual global/Provider source; ambiguous sources are skipped. They never call a group-wide unpin endpoint, but the core may change automatic routing or a pin as health changes. The default URL is `https://www.gstatic.com/generate_204`, configured timeout 5000 ms; group tests use at most 2000 ms per member and concurrency 5, matching zashboard dashboard-controlled tests. The batch validates its source catalog once and reuses one HTTP client/connection pool; periodic refresh still cancels tests if the source structure changes.

Selection reads current state before writing and skips already-satisfied targets. A confirmed write and matching readback may close only pre-existing connection IDs whose chains contained that group. New connections are not added, and uncertain writes or failed readback never cause a later delayed close. This preference defaults On and can be changed in `,` → Tests; Enter submits a field and saves it automatically. Rule toggles hold the user's intended target and revalidate ordered rule structure; statistics changes do not invalidate the target. Rules are **Runtime only**. The core lacks a unique rule-to-connection association, so disabling a rule asks you to handle connections manually.

`i` shows full Rule/Provider details, including actual counters and per-provider action results. Missing quota/expiry data stays unknown. Inline Providers are not refreshed. Provider actions are bounded at 120 seconds and batch actions run at most five at a time. A routing mutation serializes with other routing mutations; browsing, live activity and changing Backend remain available.

Filter is a case-insensitive literal substring shared by all tabs, including Settings. In Proxy it matches **group names only**; a matching node does not keep an otherwise unmatched group. Members of retained groups remain operable. Connections matches host/metadata/chains, Logs level/message, Rules type/content/target and Provider names. Enter focuses the first visible result. Switching tabs/panels keeps the filter; Esc closes the current overlay or exits range selection before clearing Filter on the dashboard. Rendering, keyboard/mouse selection and writes use the same visible identities; filtered Provider batches affect only visible Providers. Settings navigation uses the same visible rows with or without a filter; Up/Down, j/k and Tab/Shift+Tab stop at the ends, and Ctrl+d/u page through them.

Rules range selection starts at the current row and follows the cursor, including Home/End, gg/G and Ctrl+d/u. Space keeps the range selected after acting; rules already disabled remain disabled, and hidden rules are never included. A changed list, filter, column or tab cancels the range. Rule writes verify the ordered rule identities before sending one batch and read back the actual state afterward. Unsupported Providers are reported separately from successful updates; results belong to each object type and identity.

Fresh sources have no Live badge. Stale, loading and unavailable states remain visible. Delay labels distinguish **failed** from **unknown**, omit zero counts and leave untested members blank. The Traffic · last 120s heading shows the current active connection count, independent of filtering and pausing Connections; missing or stale connection data shows a dash.

Palette previews a scheme as you select it with Up/Down, j/k or the mouse. ↵ saves it locally; Esc/q or switching tabs discards an unsaved preview. The saved choice survives restart. It covers panels, focus, selected rows, shortcuts, status colors and graphs. Existing configurations default to Catppuccin Mocha. Theme saves use the same lock, field merge and atomic replacement as other preferences, and never change a backend. A failed save preserves the original file and reports the error.

All raw theme hues and derived colors live in `ui/palette.rs`; rendering only consumes semantic Theme roles. Text, metadata, inactive tabs and separators use neutral colors. Focus and selection use mauve in Catppuccin and green in Monokai; shortcuts use peach/orange. Success, warning and error use green, yellow and red/pink; Monokai error text blends 20% theme foreground into the original pink for contrast. Downloads use cyan, uploads purple and memory green, independently of focus. Graph gradients blend their metric color with the theme background. Log levels, Rule status badges, forms and connection indicators use the same roles. General messages remain neutral, explicit errors use the error role. The palette picker includes a labeled role preview.

Visible Enter hints use `↵`; Space uses `␣`. `u` pauses the focused Connections/Logs tab (`pa[u]se`); `p` opens Proxy (`[p]roxy`). Ctrl+d / Ctrl+u page through lists and info/help; in text input Ctrl+u still clears the field. Search and n/N result navigation have been removed. Queries are not persisted.

Core includes Mode, core log level, LAN, IPv6, sniffing, TCP concurrency, process lookup, bind address and HTTP/SOCKS/mixed/redir/tproxy ports. TUN includes enable, stack, device, outbound interface, auto-route, interface detection and strict route. Missing backend fields show `Not exposed`. Values are fetched from `/configs`; edits compare the current field, submit a narrow PATCH and verify readback. TUN edits explicitly retain the current enable flag. Core enum casing is normalized for comparison. In External mode these are **Runtime only** and are never replayed by the client after reconnect/reload. Managed mode saves Core/TUN changes as persistent overrides, validates the generated YAML and reloads its own core before readback. An unavailable managed controller blocks saving until reconnected; it never falls back to a temporary PATCH.

Managed core output is drained by the controller into `core.log`, rotating continuously to `core.log.1`; each file is limited to 4 MiB and uses private permissions. Controller diagnostics use the same limits for `controller.log` and `controller.log.1`. Rotation continues after quitting the TUI. Refreshing an inactive configuration validates and saves only that profile; refreshing the active configuration validates once and applies it with recovery on failure.

Actions offers reload, FakeIP flush, GEO/web-dashboard updates, core upgrade (Auto/Release/Alpha), and restart. A Yes/No confirmation defaults to No. Maintenance waits for already-running writes/connection closures, cancels client-side tests, blocks new mutations, and refreshes afterward. A timeout or lost connection reports an unknown outcome and never retries the mutation automatically. Core privileges and deployment determine which operations succeed; updating the web dashboard does not update this TUI.

## Connection and configuration behavior

- HTTP and WebSocket connections go directly to the configured controller, ignoring proxy environment variables. HTTP redirects are rejected; HTTPS/WSS verify certificates and hostnames using native certificate roots.
- HTTP has a two-second connection limit, a ten-second complete-read limit and a fifteen-second normal-write limit. Provider updates/health checks have 120-second limits; single-node tests use the submitted core timeout plus two seconds. All limits cover response bodies as well as headers. WebSocket handshakes have a two-second limit. Traffic, memory and connections reconnect after five seconds without data; logs can remain quiet and use base health checks plus socket errors. Retry delay starts at one second, grows by 1.5 and caps at 30 seconds.
- HTTP response bodies are limited to 16 MiB, including chunked responses, to accommodate large Provider catalogs with repeated nodes and delay histories. WebSocket messages and frames remain limited to 1 MiB.
- The base connection is checked every five seconds. The four streams and four routing resources have independent availability states; routing snapshots refresh every five seconds outside a mutation; one failing stream does not erase the others. Disconnections preserve the last values as stale. Target/session and log-subscription generations prevent late data from an older connection or filter from appearing in the current view.
- Local configuration is versioned JSON under the platform user configuration directory. Secrets are stored in that file in plaintext; Unix files are restricted to mode `0600`. Windows uses the user directory's access control and still needs native verification.
- Saves use a separate file lock, reread the latest file and atomically replace it. Unrelated fields merge; conflicting changes, deleted records, invalid data or lock timeouts preserve the original file. If a concurrent edit changes credentials or address after probing, Connect rejects the save and keeps the draft. Reopen the profile list to reload before retrying.
- Cancelling or editing a pending Connect invalidates its result. External cores are not installed or managed by the program; quitting only closes the terminal client, including in Managed mode.

## Validate

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
python3 scripts/check_pty.py target/release/clash-shell
```

The HTTP/WS tests start a real loopback protocol server and drive the production Application with key/resize events and Ratatui's memory terminal. Configuration tests include concurrent changes and a separate process holding the file lock. The PTY check runs the actual executable and checks keyboard/mouse/resize handling and terminal restoration on normal quit and Ctrl+C; it requires macOS/Linux.

Optional integration with an official mihomo binary and OpenSSL:

```sh
MIHOMO_TEST_BINARY=/absolute/path/to/mihomo \
  cargo test --locked --test live_core -- --ignored --nocapture
MIHOMO_TEST_BINARY=/absolute/path/to/mihomo \
  python3 scripts/check_pty.py target/release/clash-shell
```

This starts an isolated core using temporary configuration and loopback ports, transfers a 128 KiB payload through it, checks live metrics and logs, closes a real long-lived proxied connection through the application and verifies EOF at its peer. It also checks HTTP/WS and HTTPS/WSS, rejects an untrusted certificate and wrong hostname, then stops/restarts only that test core to verify recovery. A second isolated scenario verifies selector names containing Chinese/slashes, Auto/fixed, Provider-node latency, rule disable, file Rule/Proxy Provider updates, whole-Provider health checks and restart without replaying runtime patches. The normal suite skips the two core tests and TLS helper. With `MIHOMO_TEST_BINARY`, PTY verification also opens real Proxy, Rules and Provider views. Native Linux/Windows, privileged TUN activation, actual GEO/UI/core downloads, API-triggered process restart, automatic pinned-node failure and large installations remain unverified. Runtime Mode/TUN-stack readback, FakeIP flush and reload are also exercised against the disposable core; maintenance endpoints and sequencing are covered by the protocol server.

## Source map

`app.rs` owns application state and input routing, with connection/log state and actions in `app/activity.rs`; `app/routing.rs` owns Proxy/Rules/Provider state and actions; `app/query.rs` owns visible Filter projections; `app/settings.rs` and `backend/settings.rs` own runtime settings and maintenance; `backend.rs` owns HTTP/WS sessions and `backend/routing.rs` their routing protocols; `config.rs` owns local preferences; `managed/` owns optional profile storage and the background controller, and `app/managed.rs` owns its UI flow; `ui.rs`, `ui/routing.rs`, `ui/settings.rs` and `ui/palette.rs` render state. `terminal.rs` and `main.rs` provide terminal lifecycle and startup. `Cargo.lock` fixes the resolved dependencies. Ratatui is pinned to 0.29.0; its rendered-line-info feature supplies wrapped detail line counts for bounded scrolling. Chrono supplies local receipt time and RFC 3339 start-time ordering.

Managed integration checks use temporary directories and an official core:

```sh
MIHOMO_TEST_BINARY=/absolute/path/to/mihomo \
  cargo test --locked --test managed -- --include-ignored
MIHOMO_TEST_BINARY=/absolute/path/to/mihomo \
  python3 scripts/check_managed_pty.py target/release/clash-shell
```

The first verifies subscription updates/failure retention, profile switching, persistent Mode/TUN-stack changes, restart and external isolation. The PTY check exercises import, activation, saving a setting, quitting while the core keeps running, reconnecting, explicit stop and return to External at 80×24. It requires process-list access to clean up only its own disposable background controller. Linux/Windows and privileged TUN remain unverified.

## Releases and CI

CI runs formatting, Clippy and the test suite on Linux, macOS and Windows for `main` and pull requests. Release builds run the tests natively for all six OS/architecture combinations, check the executable version, package archives, verify checksums, then publish one GitHub Release after every build succeeds. Workflow actions are pinned to commits; Rust is pinned in `rust-toolchain.toml`.

To release, update the package version in `Cargo.toml` and `Cargo.lock`, commit and push `main`, then create and push a matching tag:

```sh
git tag v0.3.3
git push origin v0.3.3
```

The Release workflow also accepts an existing tag through **Run workflow**. If all builds succeeded but publishing failed, run **Publish built release** with that tag and the Release run ID to reuse the same verified artifacts without rebuilding. Tags containing a prerelease suffix produce prereleases. Publishing uses the workflow's built-in `GITHUB_TOKEN`; no personal token needs to be saved as a repository secret.
