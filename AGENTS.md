# Ethra development

Native Windows-only Rust/Slint workspace: `ethra-app` hosts Launcher, Dock, Notch, and Settings; `ethra-overlay` hosts overlay/search; `ethra-core` contains platform-neutral models/contracts; `ethra-win32` contains Windows integration; `ethra-updater` contains update verification.

## Commands

- `cargo check --workspace --locked`
- `cargo clippy --workspace --all-targets --locked`
- `cargo test --workspace --release --locked -- --test-threads=1`
- `cargo build --release --locked -p ethra-app -p ethra-overlay`

## Safety and workflow

Read [architecture](docs/architecture.md) and [work log](docs/work-log.md) before changing a module. Plan scoped changes, retain user modifications, and test the actual production entry point when safe. Document remaining manual verification. Do not kill a live shell, alter startup registry, install an upgrade, or publish without explicit authorization. Taskbar takeover must preserve the watchdog and restore native taskbar before exit. Existing profile and registry compatibility identifiers are intentional; do not rename them without an explicit migration and verified rollback. Do not commit generated installers, caches, OS/user configs, backup files, credentials or signing material.
