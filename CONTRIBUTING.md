# Contributing to Ethra

Ethra is a Windows-native Rust/Slint application. Discuss larger behavior changes first and keep patches focused. The desktop program can hide the native taskbar, so changes to lifecycle, startup and taskbar ownership need recovery tests.

Use Rust stable with the MSVC toolchain and Windows Build Tools. Run:

```powershell
cargo check --workspace --locked
cargo clippy --workspace --all-targets --locked
cargo test --workspace --release --locked -- --test-threads=1
cargo build --release --locked -p ethra-app -p ethra-overlay
```

Do not run installer/uninstaller smoke scripts on a personal machine. Test actual shell startup or takeover only with a safe rollback and explicit approval. Do not publish generated binaries, profiles, pin data, backups, certificates or private keys. Use focused commit messages and describe remaining manual QA. By contributing, you agree to the GPL-3.0 licensing terms and retain third-party notices.
