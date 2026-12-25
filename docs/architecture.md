# Native architecture

The launcher supervises separate Dock, Notch and Overlay processes and opens Settings on demand. Dock starts first; the other workers initialize independently. A visible, positioned Dock and ready Explorer taskbar are prerequisites for lease acquisition. The recovery marker captures native taskbar state and the independent watchdog restores it if the owner exits unexpectedly.

- `crates/ethra-app`: launcher, settings, Dock model/preview, notch controls and renderer selection.
- `crates/ethra-overlay`: native Alt+Tab and search providers/overlay bridge.
- `crates/ethra-core`: settings, app grouping, event contracts and platform-neutral models.
- `crates/ethra-win32`: native shell windows, taskbar/AppBar, input, icons, media, notification and system services.
- `crates/ethra-updater`: signed manifest/installer validation and updater CLI.
- `ui/`: Slint windows, components, theme and licensed visual assets.
- `installer/ethra.nsi`: per-user installer and upgrade/uninstall path.

The launcher and workers communicate via managed lifecycle signals; shared settings are persisted atomically. The old configuration prefix, AppData path, kernel object names and uninstall registry key remain intentionally compatible with previous installations. They are data/lifecycle contracts, not old frontend dependencies. See [Settings reference](../SETTINGS.md) and [NOTICE](../NOTICE.md).
