# Ethra

A native desktop companion for Windows, built with Rust, Slint and Win32. Ethra brings together a dock, a dynamic notch, system controls, and a window/application search overlay.

## What it does

- **Dock:** pinned and running apps, thumbnails, compact system tray, calendar, and an attached Start menu for known folders and custom pins. Shut down and restart require an explicit confirmation.
- **Notch:** media controls, status, notifications with readable constant-speed previews, weather, calendar and shelf.
- **Overlay:** window switching, app and file search, and system overlays.
- **Renderer modes:** Hybrid keeps Dock and Notch on the software renderer with WGPU for Overlay; full WGPU remains available.
- **Startup:** starts the Dock first, then the other workers independently. Native taskbar ownership is guarded by a recovery marker and watchdog.

Ethra targets Windows 10/11 (x64); this development baseline was verified on Windows 11. Protected taskbar replacement currently requires a single primary monitor with Dock enabled, fixed and left-aligned. Other configurations leave the native Windows taskbar available. Ethra does not replace the Explorer shell.

## Build from source

Requirements: Windows, stable Rust with the MSVC toolchain, Visual Studio C++ Build Tools and Windows SDK. NSIS is required only for packaging.

```powershell
cargo check --workspace --locked
cargo test --workspace --release --locked -- --test-threads=1
cargo build --release --locked -p ethra-app -p ethra-overlay
```

If another Ethra instance is running, quit it from the tray first and confirm the Windows taskbar returns. Launch `target\release\ethra-app.exe` with the adjacent `ethra-overlay.exe` present.

### Installer

```powershell
./scripts/build-slint-installer.ps1
```

The script validates Cargo artifacts and writes a per-user NSIS installer plus SHA-256 checksum under `artifacts/`. The default local installer is unsigned and does not include a signed notification identity. A clean installation without that identity cannot access Windows notification listener capabilities. A compatible existing identity can be retained by an in-place upgrade; quit Ethra before upgrading. Do not remove or disable Windows security checks.

A signed notification identity and signed update channel require maintainer-managed signing material. No certificates, private keys, update credentials or generated installers are included in this repository. See [Release checklist](RELEASE_CHECKLIST.md).

## Configuration

Open **Settings > General** to choose Hybrid or full WGPU and enable **Run Ethra at startup**. Quit and reopen after changing renderer mode. Windows controls when sign-in programs run.

The app intentionally retains existing configuration names: `%APPDATA%/bloom/settings.json` and `%APPDATA%/com.sehaz.bloom/pinned_apps.json`. These compatibility paths avoid losing settings on upgrade. See [Settings reference](SETTINGS.md) and [Architecture](docs/architecture.md).

## License and attribution

Ethra is distributed under [GPL-3.0](LICENSE). It is an evolved, independently maintained derivative of [Bloom](https://github.com/SehajveerSingh2005/bloom) by Sehajveer Singh and contributors, with prior customization in [Bloomy Sunday](https://github.com/it126sig-hash/bloomy-sunday). The new source baseline and repository history do not erase that provenance. Font, icon and artwork notices are in [NOTICE.md](NOTICE.md).
