# NetMonitor

Real-time per-application network traffic monitor and bandwidth limiter for Windows, written in Rust.

## Status

Phase 0 & Phase 1: Live per-app traffic monitoring in the console (`netmonitor-service console`).

## Requirements

- Windows 10/11 (x64)
- Administrator privileges (required by WinDivert to capture network flows and packets)

## Build

```powershell
cargo build --workspace
```

## Run (Administrator terminal)

```powershell
.\target\debug\netmonitor-service.exe console
```

## License

MIT — see [LICENSE](LICENSE). WinDivert binaries in `third_party/windivert/` are distributed unmodified under their own license.
