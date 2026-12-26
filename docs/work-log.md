# Ethra work log

## 2026-12-25 — #001: Native source baseline

This independent repository starts from the verified Ethra 0.1.1 native source, with the complete Rust/Slint feature set and compatible profile/storage identifiers. Old application stacks, generated build artifacts and historical work notes are excluded from this repository. Upstream provenance and asset licenses remain in NOTICE.md.

Record new tasks sequentially with scope, verification and remaining manual checks. Local installer and release verification are separate from public publication.

Verification: release workspace check and Clippy completed; workspace tests passed (295 passed, 2 ignored). The unsigned 0.1.1 x64 NSIS installer built successfully; static extraction matched both executables, all four license/notice files and the application icon. No live install or interactive desktop test was performed for this source-only cleanup.

## 2026-12-26 - #002: Tray anchor, system controls, notifications, and native bottom taskbar

- Place the compact tray window alongside the actual chevron using the rail monitor and DPI; clamp to the monitor edges.
- Use one shared pointer/wheel input component for both Dock and Notch control centers. Preserve unavailable hardware states; allow DDC/CI fallback if WMI cannot be read. Open native Windows Quick Settings and projection picker without changing display mode automatically.
- Expand the Notch notification/control views for consistent Ethra cards, actionable empty/access states, clear/dismiss/open gestures, and scrollable notification content.
- While the existing watchdog-protected single-monitor, fixed left Dock lease is active, reclaim the original native taskbar edge (including bottom) and re-hide Explorer if it reappears after an AppBar layout. Skip temporary tray interactions and restore on exit. Do not loosen the supported Dock/monitor predicate.
- Verification: release workspace check (including test compilation) passed, 92 ethra-app tests passed, including tray geometry, Notch click/drag/wheel and shortcut callbacks, and notification state rendering; targeted ethra-win32 taskbar work-area test passed. Final release build of ethra-app and ethra-overlay passed after centering the notification-access icon. Live verification of actual audio/display support, taskbar hide/restore from bottom and left, and Windows flyouts remains required. No installed executable, registry startup entry, or release was changed.

## 2026-12-26 - #003: Shortcut icon alignment

Use distinct Windows and monitor glyphs in both control centers. Notch shortcut icons and chevrons have explicit centered bounds and labels elide instead of overlapping.

Verification: targeted Notch pointer/shortcut test passed, software-rendered control panel inspected, and release build of ethra-app and ethra-overlay succeeded at 15:21 WIB. No installed executable was changed.
