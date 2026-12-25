# Ethra work log

## 2026-12-25 — #001: Native source baseline

This independent repository starts from the verified Ethra 0.1.1 native source, with the complete Rust/Slint feature set and compatible profile/storage identifiers. Old application stacks, generated build artifacts and historical work notes are excluded from this repository. Upstream provenance and asset licenses remain in NOTICE.md.

Record new tasks sequentially with scope, verification and remaining manual checks. Local installer and release verification are separate from public publication.

Verification: release workspace check and Clippy completed; workspace tests passed (295 passed, 2 ignored). The unsigned 0.1.1 x64 NSIS installer built successfully; static extraction matched both executables, all four license/notice files and the application icon. No live install or interactive desktop test was performed for this source-only cleanup.
