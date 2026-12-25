# Local build and release checklist

1. Verify the canonical Rust workspace version. For an intentional, approved version bump use `./scripts/set-ethra-version.ps1 -Version x.y.z`; review Cargo.toml and Cargo.lock together.
2. Run locked workspace check, Clippy, tests and release build on Windows.
3. Prepare a local unsigned installer using `./scripts/build-slint-installer.ps1`. Verify its version, checksum and embedded executables. Preserve the previous installer and back up current installed files and preferences before an in-place upgrade.
4. On a disposable Windows runner, exercise clean install, same-version reinstall, uninstall, and a distinct previous-version upgrade. Confirm taskbar recovery, startup, Dock/Notch/Overlay, settings and retained pins. The guarded `scripts/test-slint-installer.ps1` must only run on a disposable GitHub-hosted Windows runner.
5. Notification listener capability needs a signed, trusted Windows sparse identity. The optional maintainer scripts use a matching code-signing certificate in the current user's certificate store. Never commit signing material. Local unsigned builds omit that identity.
6. A signed OTA channel requires independent maintainer review, keys and verification. `ETHRA_UPDATE_BASE_URL` and `ETHRA_UPDATE_PUBLIC_KEY` configure the compiled client. The updater CLI can sign and verify candidate metadata using authorized signing material. Do not publish any installer or update metadata until explicitly authorized.
7. A normal local build, manual workflow artifact, or same-version reinstall is not a production/automatic-update release.
