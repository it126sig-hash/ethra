use std::sync::atomic::{AtomicU16, Ordering};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    KBDLLHOOKSTRUCT, LLKHF_EXTENDED, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEWHEEL,
    WM_RBUTTONDOWN, WM_XBUTTONDOWN,
};

// Store only which physical Win press is pending. The mouse hook shares this
// state, but neither hook ever waits for the other while dispatching input.
struct WinTap(AtomicU16);
static TAP: WinTap = WinTap(AtomicU16::new(0));
// If replay was blocked, the native Win-down never happened, so its later
// physical up must also be consumed. Never turn a failed chord into Start.
const BLOCKED_RELEASE: u16 = 0x8000;
// A native or successfully replayed Win press remains native until release,
// even if auto-repeat reports another Win-down with stale async state.
const PASS_RELEASE: u16 = 0x4000;
const RELEASE_FLAGS: u16 = BLOCKED_RELEASE | PASS_RELEASE;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    Pass,
    Consume,
    Toggle,
}

impl WinTap {
    fn key(
        &self,
        key: VIRTUAL_KEY,
        down: bool,
        held: impl FnOnce() -> bool,
        replay: impl FnOnce(VIRTUAL_KEY) -> u32,
    ) -> Action {
        let pending = self.0.load(Ordering::SeqCst);
        if pending & RELEASE_FLAGS != 0 {
            if pending & !RELEASE_FLAGS == key.0 {
                if !down {
                    let _ = self.0.compare_exchange(pending, 0, Ordering::SeqCst, Ordering::SeqCst);
                }
                return if pending & BLOCKED_RELEASE != 0 { Action::Consume } else { Action::Pass };
            }
            return Action::Pass;
        }
        if pending != 0 {
            if pending == key.0 {
                if down {
                    return Action::Consume;
                }
                if self
                    .0
                    .compare_exchange(pending, 0, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                {
                    return Action::Toggle;
                }
                return Action::Pass;
            }
            if down {
                return self.chord(replay);
            }
        } else if down && (key == VK_LWIN || key == VK_RWIN) {
            if held() {
                self.0.store(key.0 | PASS_RELEASE, Ordering::SeqCst);
                return Action::Pass;
            }
            self.0.store(key.0, Ordering::SeqCst);
            return Action::Consume;
        }
        Action::Pass
    }

    fn chord(&self, replay: impl FnOnce(VIRTUAL_KEY) -> u32) -> Action {
        let win = self.0.load(Ordering::SeqCst);
        if win == 0 || win & RELEASE_FLAGS != 0 {
            return Action::Pass;
        }
        let replaying = win | PASS_RELEASE;
        if self.0.compare_exchange(win, replaying, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return Action::Pass;
        }
        // With a partial batch only Win went down. Let the original chord
        // event and physical Win-up through to keep key state balanced.
        match replay(VIRTUAL_KEY(win)) {
            2 => Action::Consume,
            1 => Action::Pass,
            // UIPI blocked injection. Don't turn a shortcut into a bare
            // click or key press in the foreground window.
            _ => {
                let _ = self.0.compare_exchange(replaying, win | BLOCKED_RELEASE, Ordering::SeqCst, Ordering::SeqCst);
                Action::Consume
            }
        }
    }
}

pub(crate) fn cancel() {
    TAP.0.store(0, Ordering::SeqCst);
}

pub(super) fn keyboard_input(key: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                wScan: scan,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn replay(win: VIRTUAL_KEY, trigger: INPUT) -> u32 {
    let scan = if win == VK_LWIN { 0x5b } else { 0x5c };
    let batch = [keyboard_input(win, scan, KEYEVENTF_EXTENDEDKEY), trigger];
    unsafe { SendInput(&batch, std::mem::size_of::<INPUT>() as i32) }
}

// A low-level keyboard hook runs before the asynchronous key state is
// updated. A stale state for the very Win key being pressed is not a chord.
fn another_modifier_held(key: VIRTUAL_KEY, mut is_held: impl FnMut(VIRTUAL_KEY) -> bool) -> bool {
    [VK_LWIN, VK_RWIN, VK_SHIFT, VK_MENU, VK_CONTROL, VK_LBUTTON, VK_RBUTTON,
        VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
        .into_iter().filter(|vk| *vk != key).any(&mut is_held)
}

pub(super) fn keyboard(kb: &KBDLLHOOKSTRUCT, down: bool) -> Action {
    let key = VIRTUAL_KEY(kb.vkCode as u16);
    TAP.key(
        key,
        down,
        || {
            another_modifier_held(key, |vk| unsafe { GetAsyncKeyState(vk.0 as i32) < 0 })
        },
        |win| {
            let flags = if kb.flags.contains(LLKHF_EXTENDED) {
                KEYEVENTF_EXTENDEDKEY
            } else {
                Default::default()
            };
            replay(win, keyboard_input(key, kb.scanCode as u16, flags))
        },
    )
}

pub(crate) fn mouse(message: u32, data: u32) -> bool {
    let flags = match message {
        WM_LBUTTONDOWN => MOUSEEVENTF_LEFTDOWN,
        WM_RBUTTONDOWN => MOUSEEVENTF_RIGHTDOWN,
        WM_MBUTTONDOWN => MOUSEEVENTF_MIDDLEDOWN,
        WM_XBUTTONDOWN => MOUSEEVENTF_XDOWN,
        WM_MOUSEWHEEL => MOUSEEVENTF_WHEEL,
        WM_MOUSEHWHEEL => MOUSEEVENTF_HWHEEL,
        _ => return false,
    };
    TAP.chord(|win| {
        replay(
            win,
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dwFlags: flags,
                        mouseData: ((data as i32) >> 16) as u32,
                        ..Default::default()
                    },
                },
            },
        )
    }) == Action::Consume
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    fn press(tap: &WinTap, key: VIRTUAL_KEY, down: bool) -> Action {
        tap.key(key, down, || false, |_| panic!("unexpected replay"))
    }

    #[test]
    fn repeated_solo_taps_never_reach_shell() {
        let tap = WinTap(AtomicU16::new(0));
        for win in [VK_LWIN, VK_LWIN, VK_RWIN, VK_RWIN, VK_LWIN] {
            assert_eq!(press(&tap, win, true), Consume);
            assert_eq!(press(&tap, win, true), Consume);
            assert_eq!(press(&tap, win, false), Toggle);
            assert_eq!(press(&tap, win, false), Pass);
        }
    }

    #[test]
    fn only_first_chord_key_is_replayed() {
        let tap = WinTap(AtomicU16::new(0));
        for key in [VK_E, VK_R, VK_TAB, VK_L, VK_RWIN, VK_SHIFT] {
            press(&tap, VK_LWIN, true);
            assert_eq!(
                tap.key(
                    key,
                    true,
                    || false,
                    |win| {
                        assert_eq!(win, VK_LWIN);
                        2
                    }
                ),
                Consume
            );
            assert_eq!(press(&tap, VK_E, true), Pass);
            assert_eq!(press(&tap, key, false), Pass);
            assert_eq!(press(&tap, VK_LWIN, false), Pass);
        }
    }

    #[test]
    fn held_modifier_preserves_native_input() {
        let tap = WinTap(AtomicU16::new(0));
        assert_eq!(tap.key(VK_RWIN, true, || true, |_| panic!()), Pass);
        assert_eq!(press(&tap, VK_RWIN, false), Pass);
    }

    #[test]
    fn mouse_or_partial_batch_never_toggles() {
        let tap = WinTap(AtomicU16::new(0));
        for (sent, expected) in [(2, Consume), (1, Pass), (0, Consume)] {
            press(&tap, VK_RWIN, true);
            assert_eq!(
                tap.chord(|win| {
                    assert_eq!(win, VK_RWIN);
                    sent
                }),
                expected
            );
            assert_eq!(tap.chord(|_| panic!()), Pass);
            assert_eq!(press(&tap, VK_RWIN, false), if sent == 0 { Consume } else { Pass });
        }
    }

    #[test]
    fn win_tap_ignores_stale_async_state_of_own_key_but_preserves_real_modifiers() {
        for win in [VK_LWIN, VK_RWIN] {
            assert!(!another_modifier_held(win, |key| key == win));
            assert!(another_modifier_held(win, |key| key == VK_CONTROL));
            let other = if win == VK_LWIN { VK_RWIN } else { VK_LWIN };
            assert!(another_modifier_held(win, |key| key == other));
            let tap = WinTap(AtomicU16::new(0));
            for _ in 0..4 {
                assert_eq!(tap.key(win, true, || another_modifier_held(win, |key| key == win), |_| panic!()), Consume);
                assert_eq!(press(&tap, win, false), Toggle);
            }
        }
    }

    #[test]
    fn win_tap_native_repeat_after_replay_or_held_modifier_stays_native() {
        let tap = WinTap(AtomicU16::new(0));
        assert_eq!(press(&tap, VK_LWIN, true), Consume);
        assert_eq!(tap.key(VK_E, true, || false, |_| 2), Consume);
        assert_eq!(press(&tap, VK_LWIN, true), Pass);
        assert_eq!(press(&tap, VK_LWIN, false), Pass);
        assert_eq!(tap.key(VK_RWIN, true, || true, |_| panic!()), Pass);
        assert_eq!(press(&tap, VK_RWIN, true), Pass);
        assert_eq!(press(&tap, VK_RWIN, false), Pass);
        assert_eq!(press(&tap, VK_RWIN, true), Consume);
        assert_eq!(press(&tap, VK_RWIN, false), Toggle);
    }

    #[test]
    fn win_tap_blocked_chord_does_not_leak_release_or_toggle_search() {
        let tap = WinTap(AtomicU16::new(0));
        assert_eq!(press(&tap, VK_LWIN, true), Consume);
        assert_eq!(tap.key(VK_E, true, || false, |_| 0), Consume);
        assert_eq!(press(&tap, VK_LWIN, true), Consume);
        assert_eq!(press(&tap, VK_LWIN, false), Consume);
        assert_eq!(press(&tap, VK_LWIN, true), Consume);
        assert_eq!(press(&tap, VK_LWIN, false), Toggle);
    }
}
