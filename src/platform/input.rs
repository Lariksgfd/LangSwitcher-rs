//! SendInput-хелперы для автозамены. Без Sleep и без UI-работы.

use std::mem::size_of;

use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT,
    VK_LWIN, VK_RCONTROL, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN,
};

/// Отпускает Win/Alt/Ctrl/Shift, чтобы хоткей не оставил залипшие модификаторы.
pub fn release_modifiers() -> bool {
    send(&build_release_modifiers())
}

/// Выделяет `words` слов влево через Ctrl+Shift+Left.
pub fn select_left(words: usize) -> bool {
    send(&build_select_left(words))
}

/// Снимает выделение вправо нажатием Right (ставит каретку в конец).
pub fn deselect_right() -> bool {
    send(&build_deselect_right())
}

/// Ctrl+Insert.
pub fn copy() -> bool {
    send(&build_ctrl_insert())
}

/// Shift+Insert.
pub fn paste() -> bool {
    send(&build_shift_insert())
}

fn send(inputs: &[INPUT]) -> bool {
    send_with(
        inputs,
        |inputs| unsafe { SendInput(inputs, size_of::<INPUT>() as i32) },
        cleanup_modifiers,
    )
}

fn send_with<S, C>(inputs: &[INPUT], mut send_input: S, cleanup: C) -> bool
where
    S: FnMut(&[INPUT]) -> u32,
    C: FnOnce(),
{
    if inputs.is_empty() {
        return true;
    }
    let sent = send_input(inputs);
    if sent != inputs.len() as u32 {
        log::warn!("input: SendInput {sent}/{} (возможно UIPI)", inputs.len());
        cleanup();
        return false;
    }
    true
}

fn cleanup_modifiers() {
    let inputs = build_release_modifiers();
    unsafe {
        let _ = SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

fn key(vk: VIRTUAL_KEY, up: bool, extended: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn build_release_modifiers() -> [INPUT; 8] {
    [
        key(VK_LWIN, true, true),
        key(VK_RWIN, true, true),
        key(VK_LMENU, true, false),
        key(VK_RMENU, true, true),
        key(VK_LCONTROL, true, false),
        key(VK_RCONTROL, true, true),
        key(VK_LSHIFT, true, false),
        key(VK_RSHIFT, true, false),
    ]
}

fn build_select_left(words: usize) -> Vec<INPUT> {
    let words = words.clamp(1, 200);
    let mut inputs = Vec::with_capacity(4 + words * 2);
    inputs.push(key(VK_LCONTROL, false, false));
    inputs.push(key(VK_LSHIFT, false, false));
    for _ in 0..words {
        inputs.push(key(VK_LEFT, false, true));
        inputs.push(key(VK_LEFT, true, true));
    }
    inputs.push(key(VK_LSHIFT, true, false));
    inputs.push(key(VK_LCONTROL, true, false));
    inputs
}

fn build_deselect_right() -> [INPUT; 2] {
    [key(VK_RIGHT, false, true), key(VK_RIGHT, true, true)]
}

fn build_ctrl_insert() -> Vec<INPUT> {
    vec![
        key(VK_LCONTROL, false, false),
        key(VK_INSERT, false, true),
        key(VK_INSERT, true, true),
        key(VK_LCONTROL, true, false),
    ]
}

fn build_shift_insert() -> Vec<INPUT> {
    vec![
        key(VK_LSHIFT, false, false),
        key(VK_INSERT, false, true),
        key(VK_INSERT, true, true),
        key(VK_LSHIFT, true, false),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(input: &INPUT) -> (VIRTUAL_KEY, bool, bool) {
        let key = unsafe { input.Anonymous.ki };
        (
            key.wVk,
            key.dwFlags.contains(KEYEVENTF_KEYUP),
            key.dwFlags.contains(KEYEVENTF_EXTENDEDKEY),
        )
    }

    #[test]
    fn release_builds_all_modifier_keyups() {
        let inputs = build_release_modifiers();
        assert_eq!(inputs.len(), 8);
        let keys: Vec<_> = inputs.iter().map(fields).collect();
        assert!(keys.iter().all(|(_, up, _)| *up));
        for wanted in [
            VK_LWIN,
            VK_RWIN,
            VK_LMENU,
            VK_RMENU,
            VK_LCONTROL,
            VK_RCONTROL,
            VK_LSHIFT,
            VK_RSHIFT,
        ] {
            assert!(keys.iter().any(|(vk, _, _)| *vk == wanted));
        }
    }

    #[test]
    fn release_extended_bits_follow_api() {
        let expected = [
            (VK_LWIN, true),
            (VK_RWIN, true),
            (VK_LMENU, false),
            (VK_RMENU, true),
            (VK_LCONTROL, false),
            (VK_RCONTROL, true),
            (VK_LSHIFT, false),
            (VK_RSHIFT, false),
        ];
        let actual: Vec<_> = build_release_modifiers()
            .iter()
            .map(|input| {
                let (vk, _, extended) = fields(input);
                (vk, extended)
            })
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn partial_send_calls_cleanup() {
        let inputs = [
            key(VK_LCONTROL, false, false),
            key(VK_LCONTROL, true, false),
        ];
        let mut cleanup = 0;
        let ok = send_with(&inputs, |_| 1, || cleanup += 1);
        assert!(!ok);
        assert_eq!(cleanup, 1);
    }

    #[test]
    fn successful_send_does_not_cleanup() {
        let inputs = [key(VK_LCONTROL, false, false)];
        let mut cleanup = 0;
        let ok = send_with(&inputs, |_| 1, || cleanup += 1);
        assert!(ok);
        assert_eq!(cleanup, 0);
    }

    #[test]
    fn select_left_wraps_correct_number_of_words() {
        let inputs = build_select_left(3);
        assert_eq!(inputs.len(), 4 + 3 * 2);
        assert_eq!(fields(&inputs[0]), (VK_LCONTROL, false, false));
        assert_eq!(fields(&inputs[1]), (VK_LSHIFT, false, false));
        assert_eq!(fields(&inputs[2]), (VK_LEFT, false, true));
        assert_eq!(fields(&inputs[3]), (VK_LEFT, true, true));
        assert_eq!(fields(&inputs[inputs.len() - 2]), (VK_LSHIFT, true, false));
        assert_eq!(
            fields(&inputs[inputs.len() - 1]),
            (VK_LCONTROL, true, false)
        );
    }

    #[test]
    fn insert_helpers_use_extended_insert() {
        let copy = build_ctrl_insert();
        assert_eq!(copy.len(), 4);
        assert_eq!(fields(&copy[1]), (VK_INSERT, false, true));
        assert_eq!(fields(&copy[2]), (VK_INSERT, true, true));

        let paste = build_shift_insert();
        assert_eq!(paste.len(), 4);
        assert_eq!(fields(&paste[1]), (VK_INSERT, false, true));
        assert_eq!(fields(&paste[2]), (VK_INSERT, true, true));
    }

    #[test]
    fn select_left_allows_up_to_200_words() {
        let hundred = build_select_left(100);
        assert_eq!(hundred.len(), 4 + 100 * 2);
        let capped = build_select_left(250);
        assert_eq!(capped.len(), 4 + 200 * 2);
    }

    #[test]
    fn deselect_right_sends_extended_right_key() {
        let inputs = build_deselect_right();
        assert_eq!(inputs.len(), 2);
        assert_eq!(fields(&inputs[0]), (VK_RIGHT, false, true));
        assert_eq!(fields(&inputs[1]), (VK_RIGHT, true, true));
    }
}
