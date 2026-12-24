# NetMonitor

Real-time per-application network traffic monitor and bandwidth limiter for Windows 10/11, written in 100% native Rust (no Electron, no WebView2).

## Features

- **Live per-application speeds:** Real-time download/upload throughput and cumulative session totals grouped by executable path, with native `.exe` icons, pinned ruled/blocked apps at the top, search/filter, and per-app live graphs.
- **Per-app & global bandwidth shaping:** Set independent download and upload caps (KB/s or MB/s) per application or machine-wide, block apps completely, or pause all limits in one click. Rules persist by executable path across restarts.
- **Zero-overhead passive monitoring:** Uses WinDivert's read-only sniff/flow layers while idle; the intercepting packet shaper only opens when at least one active rule or global limit is enabled, and closes cleanly when cleared or paused.
- **Windows taskbar live speed meter:** TrafficMonitor-style ClearType speed readout embedded directly into the Windows 10/11 taskbar next to the system tray chevron (Download-only or Download & Upload modes, right-click quick actions). Hover it to see today's usage.
- **RustyFiles dock support:** When the [RustyFiles](https://github.com/gelenmedya/rustyfiles) dock replaces the taskbar, the speed meter moves to a matching pill beside the dock's tray and clock, hides with the dock, and returns to the taskbar when the dock is off. (Bottom dock on the primary monitor.)
- **Historical usage analytics:** Batched SQLite persistence (WAL mode) with real-time per-minute, per-hour, and per-day rollups, interactive stacked bar charts (`1 Hour`, `24 Hours`, `7 Days`, `30 Days`), top-consumer breakdown, click-to-filter per app, and configurable retention (default: 7 days minute, 90 days hourly, daily kept forever).
- **Usage alerts & native notifications:** Configure Daily, Weekly (Mon–Sun UTC), or Monthly byte thresholds globally or per app. Alerts are evaluated by the background service, deduplicated once per period, and delivered as native Windows 10/11 toast notifications.
- **System tray, autostart & CLI:** Lightweight Slint Fluent UI with Dark/Light/System theme, Bytes/s or Bits/s display, minimize-to-tray, single-instance focus, `--minimized` sign-in autostart, and a non-admin `nmctl` CLI.

## Architecture

NetMonitor splits privileged packet capture from the desktop UI:

- **`netmonitor-service.exe`** (`LocalSystem` Windows Service) — runs WinDivert capture/shaping, SQLite persistence (`C:\ProgramData\NetMonitor\netmonitor.db`), daily rotating logs (`C:\ProgramData\NetMonitor\logs`), and a length-prefixed JSON named-pipe IPC server (`\\.\pipe\netmonitor`).
- **`netmonitor.exe`** (non-admin desktop UI) — native Rust/Slint Fluent desktop app with `tiny-skia` charts, Win32 system tray, Win32 embedded taskbar speed meter, and WinRT toast notifications.
- **`nmctl.exe`** (non-admin CLI) — command-line client for scripting and quick inspection/rules over the same named pipe.

### Workspace Crates

| Crate | Purpose |
| --- | --- |
| `crates/protocol` | Shared domain types (`AppKey`, `Rule`, `Snapshot`, `Settings`, `UsageReport`, `AlertRule`) and IPC message schema |
| `crates/engine` | Platform-independent flow table, 1 Hz rate aggregator, policy evaluation, and GCRA token-bucket shaper |
| `crates/platform-windows` | WinDivert FFI wrapper, flow listener, packet counter, on-demand shaper controller, IP Helper & Win32 process resolver, pipe SDDL |
| `crates/storage` | Bundled SQLite repository (`rusqlite` + migrations), atomic minute/hour/day rollups, retention pruning, and alert evaluation |
| `crates/service` | Elevated Windows Service (`install`/`uninstall`/`service`/`console`) and async IPC server |
| `crates/nmctl` | Command-line control client (`status`, `limit`, `block`, `global`, `pause`, `watch`, etc.) |
| `crates/ui` | Native Slint Fluent desktop UI, `tiny-skia` charts, Win32 tray, embedded ClearType taskbar speed widget, and WinRT toasts |

## Installation

### Windows Installer (Recommended)

Run `NetMonitor-Setup-0.2.0-x64.exe` from the release artifacts (built into `dist/`):

1. Installs `netmonitor.exe`, `netmonitor-service.exe`, `nmctl.exe`, and unmodified WinDivert 2.2.2-A binaries to `C:\Program Files\NetMonitor`.
2. Installs and starts the `NetMonitor` Windows Service (`LocalSystem`, auto-start on boot).
3. Creates Start Menu shortcuts (and optional Desktop shortcut / Windows sign-in autostart).
4. Uninstalling cleanly stops the UI, stops and removes the `NetMonitor` service (releasing `WinDivert64.sys`), and removes the installed files.

> **Note:** Because the installer is unsigned, Windows SmartScreen may show a "Windows protected your PC" prompt. Click **More info → Run anyway** if you built or verified the installer yourself.

### Portable / Manual Service Install

In an **Administrator** PowerShell inside the release folder:

```powershell
.\netmonitor-service.exe install
.\netmonitor.exe
```

To remove the service later:

```powershell
.\netmonitor-service.exe uninstall
```

## CLI (`nmctl`) Examples

Once `netmonitor-service` is running, any non-admin terminal can run `nmctl.exe`:

```powershell
nmctl status
nmctl limit "C:\Windows\System32\curl.exe" --down 1MB --up 256KB
nmctl block "C:\Path\To\App.exe"
nmctl unblock "C:\Path\To\App.exe"
nmctl remove "C:\Path\To\App.exe"
nmctl global --down 10MB --up 2MB
nmctl global --clear
nmctl pause
nmctl resume
nmctl watch
```

## Building from Source

### Prerequisites

- Windows 10/11 (x64)
- Rust toolchain (Edition 2024, `stable-x86_64-pc-windows-msvc`)
- Visual Studio 2022 Build Tools (`Desktop development with C++`)
- WinDivert 2.2.2-A x64 binaries in `third_party/windivert/` (`WinDivert.dll`, `WinDivert.lib`, `WinDivert64.sys`, `LICENSE`)
- *(Optional, for building the `.exe` installer)* Inno Setup 6 (`winget install --scope user JRSoftware.InnoSetup`)

### Development Checks & Build

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --workspace
```

### Release Build & Installer Packaging

```powershell
.\scripts\build-release.ps1
```

Outputs into `dist/`:
- `NetMonitor-Setup-0.2.0-x64.exe` — Windows x64 installer
- `NetMonitor-0.2.0-x64-portable.zip` — portable archive with all binaries and licenses

## Known Limitations

- **Antivirus / WinDivert driver:** Some antivirus products flag `WinDivert64.sys` or packet-filtering tools generically because WinDivert operates at the Windows Filtering Platform (WFP) layer. WinDivert is digitally signed and shipped unmodified from its official release.
- **TCP download ramp-up:** Download rate limiting works by pacing/dropping inbound packets so TCP congestion control backs off; large downloads typically settle cleanly to the configured cap within 1–2 seconds.
- **VPN / virtual adapters:** Traffic routed through a user-space VPN client (e.g. WireGuard, OpenVPN) may be counted on both the inner application flow and the outer encrypted tunnel process.
- **`svchost.exe` grouping:** Windows services hosted inside shared `svchost.exe` instances share the same executable path and are grouped together under `svchost`.

## License

MIT — see [LICENSE](LICENSE).

WinDivert binaries in `third_party/windivert/` are distributed unmodified under their original dual license (LGPL-3.0 / GPL-2.0); see [third_party/windivert/LICENSE](third_party/windivert/LICENSE).
