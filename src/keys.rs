//! Virtual-key names, combo parsing and key injection via SendInput.

use crate::config::MouseButton;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

/// Marker placed in dwExtraInfo of every event we inject, so our own hook ignores it.
pub const INJECT_TAG: usize = 0x494B_4221; // "IKB!"

const NAMED: &[(&str, u16)] = &[
    // Mouse buttons use their Windows virtual-key codes, so combos like "Ctrl+MouseLeft" work.
    ("MouseLeft", 0x01), ("MouseRight", 0x02), ("MouseMiddle", 0x04), ("MouseBack", 0x05), ("MouseForward", 0x06),
    ("Backspace", 0x08), ("Tab", 0x09), ("Enter", 0x0D), ("Shift", 0x10), ("Ctrl", 0x11),
    ("Alt", 0x12), ("Pause", 0x13), ("CapsLock", 0x14), ("Esc", 0x1B), ("Space", 0x20),
    ("PageUp", 0x21), ("PageDown", 0x22), ("End", 0x23), ("Home", 0x24), ("Left", 0x25),
    ("Up", 0x26), ("Right", 0x27), ("Down", 0x28), ("PrintScreen", 0x2C), ("Insert", 0x2D),
    ("Delete", 0x2E), ("Win", 0x5B), ("RWin", 0x5C), ("Menu", 0x5D), ("Sleep", 0x5F),
    ("Num0", 0x60), ("Num1", 0x61), ("Num2", 0x62), ("Num3", 0x63), ("Num4", 0x64),
    ("Num5", 0x65), ("Num6", 0x66), ("Num7", 0x67), ("Num8", 0x68), ("Num9", 0x69),
    ("NumMul", 0x6A), ("NumAdd", 0x6B), ("NumSub", 0x6D), ("NumDecimal", 0x6E), ("NumDiv", 0x6F),
    ("NumLock", 0x90), ("ScrollLock", 0x91),
    ("LShift", 0xA0), ("RShift", 0xA1), ("LCtrl", 0xA2), ("RCtrl", 0xA3), ("LAlt", 0xA4), ("RAlt", 0xA5),
    ("BrowserBack", 0xA6), ("BrowserForward", 0xA7), ("BrowserRefresh", 0xA8), ("BrowserHome", 0xAC),
    ("Mute", 0xAD), ("VolumeDown", 0xAE), ("VolumeUp", 0xAF), ("NextTrack", 0xB0),
    ("PrevTrack", 0xB1), ("StopMedia", 0xB2), ("PlayPause", 0xB3), ("Mail", 0xB4),
    ("Calculator", 0xB7),
    (";", 0xBA), ("=", 0xBB), (",", 0xBC), ("-", 0xBD), (".", 0xBE), ("/", 0xBF), ("`", 0xC0),
    ("[", 0xDB), ("\\", 0xDC), ("]", 0xDD), ("'", 0xDE),
];

const ALIASES: &[(&str, u16)] = &[
    ("control", 0x11), ("ctl", 0x11), ("escape", 0x1B), ("return", 0x0D), ("del", 0x2E),
    ("ins", 0x2D), ("pgup", 0x21), ("pgdn", 0x22), ("windows", 0x5B), ("super", 0x5B),
    ("meta", 0x5B), ("prtsc", 0x2C), ("play", 0xB3), ("next", 0xB0), ("prev", 0xB1),
    ("lmb", 0x01), ("rmb", 0x02), ("mmb", 0x04), ("leftclick", 0x01), ("rightclick", 0x02),
    ("middleclick", 0x04), ("mouse4", 0x05), ("mouse5", 0x06), ("xbutton1", 0x05), ("xbutton2", 0x06),
    ("volup", 0xAF), ("voldown", 0xAE), ("plus", 0xBB), ("minus", 0xBD),
];

/// Human-readable name for a virtual-key code.
pub fn vk_name(vk: u16) -> String {
    match vk {
        0x30..=0x39 | 0x41..=0x5A => (vk as u8 as char).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        _ => NAMED
            .iter()
            .find(|(_, v)| *v == vk)
            .map(|(n, _)| n.to_string())
            .unwrap_or_else(|| format!("VK{vk:02X}")),
    }
}

/// Parse a single key name ("A", "F13", "Ctrl", "VolumeUp", "VK7C").
pub fn parse_key(name: &str) -> Option<u16> {
    let n = name.trim();
    if n.is_empty() {
        return None;
    }
    let up = n.to_ascii_uppercase();
    if up.len() == 1 {
        let c = up.as_bytes()[0];
        if c.is_ascii_alphanumeric() {
            return Some(c as u16);
        }
    }
    if let Some(num) = up.strip_prefix('F').and_then(|s| s.parse::<u16>().ok()) {
        if (1..=24).contains(&num) {
            return Some(0x6F + num);
        }
    }
    if let Some(hex) = up.strip_prefix("VK").and_then(|s| u16::from_str_radix(s, 16).ok()) {
        return Some(hex);
    }
    NAMED
        .iter()
        .chain(ALIASES.iter())
        .find(|(k, _)| k.eq_ignore_ascii_case(n))
        .map(|(_, v)| *v)
}

/// Parse "Ctrl+Shift+Esc" into a list of keys (modifiers first, as written).
/// "+" itself can be written as "plus".
pub fn parse_combo(combo: &str) -> Result<Vec<u16>, String> {
    let parts: Vec<&str> = combo.split('+').map(str::trim).filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return Err("empty".into());
    }
    parts.iter().map(|p| parse_key(p).ok_or_else(|| format!("unknown key '{p}'"))).collect()
}

pub fn combo_name(vks: &[u16]) -> String {
    vks.iter().map(|v| vk_name(*v)).collect::<Vec<_>>().join("+")
}

fn is_extended(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 | 0x2D | 0x2E | 0x5B | 0x5C | 0x5D | 0x6F | 0x90 | 0xA3 | 0xA5 | 0x2C | 0xA6..=0xB7
    )
}

/// The mouse button a virtual-key code stands for, if any.
pub fn vk_mouse_button(vk: u16) -> Option<MouseButton> {
    match vk {
        0x01 => Some(MouseButton::Left),
        0x02 => Some(MouseButton::Right),
        0x04 => Some(MouseButton::Middle),
        0x05 => Some(MouseButton::X1),
        0x06 => Some(MouseButton::X2),
        _ => None,
    }
}

pub fn mouse_button_vk(b: MouseButton) -> u16 {
    match b {
        MouseButton::Left => 0x01,
        MouseButton::Right => 0x02,
        MouseButton::Middle => 0x04,
        MouseButton::X1 => 0x05,
        MouseButton::X2 => 0x06,
    }
}

fn key_input(vk: u16, up: bool) -> INPUT {
    if let Some(b) = vk_mouse_button(vk) {
        return button_input(b, up);
    }
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = 0;
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    if is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: INJECT_TAG },
        },
    }
}

fn send(inputs: &[INPUT]) {
    if inputs.is_empty() {
        return;
    }
    unsafe {
        SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn is_modifier(vk: u16) -> bool {
    matches!(vk, 0x10..=0x12 | 0xA0..=0xA5 | 0x5B | 0x5C)
}

/// The key that auto-repeats while a combo is held: its last non-modifier key
/// (C in Ctrl+C). Combos of only modifiers don't repeat.
pub fn repeat_key(vks: &[u16]) -> Option<u16> {
    // Mouse buttons don't auto-repeat, and neither do keys pressed together with one.
    if vks.iter().any(|v| vk_mouse_button(*v).is_some()) {
        return None;
    }
    vks.iter().rev().copied().find(|v| !is_modifier(*v))
}

/// Windows' keyboard repeat settings (Control Panel > Keyboard): initial delay and interval.
pub fn typematic() -> (std::time::Duration, std::time::Duration) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETKEYBOARDDELAY, SPI_GETKEYBOARDSPEED};
    let (mut delay, mut speed) = (1u32, 31u32);
    unsafe {
        SystemParametersInfoW(SPI_GETKEYBOARDDELAY, 0, &mut delay as *mut u32 as _, 0);
        SystemParametersInfoW(SPI_GETKEYBOARDSPEED, 0, &mut speed as *mut u32 as _, 0);
    }
    // delay 0..3 -> 250..1000 ms; speed 0..31 -> about 2.5..30 repeats per second.
    let initial = 250 * (delay.min(3) as u64 + 1);
    let per_sec = 2.5 + speed.min(31) as f64 * (27.5 / 31.0);
    (std::time::Duration::from_millis(initial), std::time::Duration::from_secs_f64(1.0 / per_sec))
}

pub fn key_down(vk: u16) {
    send(&[key_input(vk, false)]);
}

pub fn key_up(vk: u16) {
    send(&[key_input(vk, true)]);
}

pub fn combo_down(vks: &[u16]) {
    let v: Vec<INPUT> = vks.iter().map(|k| key_input(*k, false)).collect();
    send(&v);
}

pub fn combo_up(vks: &[u16]) {
    let v: Vec<INPUT> = vks.iter().rev().map(|k| key_input(*k, true)).collect();
    send(&v);
}

pub fn tap_combo(vks: &[u16]) {
    combo_down(vks);
    combo_up(vks);
}

/// Type arbitrary Unicode text (independent of keyboard layout).
pub fn type_text(text: &str) {
    let mut v = Vec::with_capacity(text.len() * 2);
    for unit in text.replace("\r\n", "\n").encode_utf16() {
        if unit == '\n' as u16 {
            v.push(key_input(0x0D, false));
            v.push(key_input(0x0D, true));
            continue;
        }
        for up in [false, true] {
            v.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: 0,
                        wScan: unit,
                        dwFlags: KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { 0 },
                        time: 0,
                        dwExtraInfo: INJECT_TAG,
                    },
                },
            });
        }
    }
    send(&v);
}

fn mouse_input(dx: i32, dy: i32, data: i32, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: INJECT_TAG },
        },
    }
}

fn button_input(b: MouseButton, up: bool) -> INPUT {
    let (down_flag, up_flag, data) = match b {
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
        MouseButton::X1 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 1), // XBUTTON1
        MouseButton::X2 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 2), // XBUTTON2
    };
    mouse_input(0, 0, data, if up { up_flag } else { down_flag })
}

pub fn mouse_down(b: MouseButton) {
    send(&[button_input(b, false)]);
}

pub fn mouse_up(b: MouseButton) {
    send(&[button_input(b, true)]);
}

pub fn click(b: MouseButton) {
    send(&[button_input(b, false), button_input(b, true)]);
}

/// Turn the wheel by whole notches (positive = up / right).
pub fn scroll(notches: i32, horizontal: bool) {
    const WHEEL_DELTA: i32 = 120;
    let flag = if horizontal { MOUSEEVENTF_HWHEEL } else { MOUSEEVENTF_WHEEL };
    send(&[mouse_input(0, 0, notches.saturating_mul(WHEEL_DELTA), flag)]);
}

/// Run `f` with this thread treating coordinates as physical pixels, so positions mean
/// the same in the settings window and the background app at any display scaling.
fn physical_pixels<T>(f: impl FnOnce() -> T) -> T {
    use windows_sys::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    unsafe {
        let old = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let r = f();
        if !old.is_null() {
            SetThreadDpiAwarenessContext(old);
        }
        r
    }
}

/// Where the cursor is now, in physical screen pixels.
pub fn cursor_pos() -> (i32, i32) {
    use windows_sys::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
    physical_pixels(|| {
        let mut p = POINT { x: 0, y: 0 };
        unsafe { GetCursorPos(&mut p) };
        (p.x, p.y)
    })
}

/// Move the cursor to physical screen pixel (x, y), on any monitor.
pub fn move_to(x: i32, y: i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    physical_pixels(|| {
        let (left, top, w, h) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2),
            )
        };
        // Absolute input is 0..=65535 across the whole virtual desktop.
        let nx = ((x - left).clamp(0, w - 1) as i64 * 65535 / (w - 1) as i64) as i32;
        let ny = ((y - top).clamp(0, h - 1) as i64 * 65535 / (h - 1) as i64) as i32;
        send(&[mouse_input(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)]);
    })
}

/// Move the cursor by (dx, dy). Sent as raw motion, so games see it too; Windows'
/// pointer speed setting applies.
pub fn move_by(dx: i32, dy: i32) {
    send(&[mouse_input(dx, dy, 0, MOUSEEVENTF_MOVE)]);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeat_keys() {
        assert_eq!(repeat_key(&[0x11, 0x43]), Some(0x43));
        assert_eq!(repeat_key(&[0x57]), Some(0x57));
        assert_eq!(repeat_key(&[0x11, 0x10]), None);
    }
    #[test]
    fn default_g_keys() {
        use crate::config::{default_trigger, Trigger};
        assert_eq!(default_trigger("G1"), Some(Trigger::Hid { pid: 0x1B89, iface: 2, header: [0, 2], bit: 131 }));
        assert_eq!(default_trigger("G6"), Some(Trigger::Hid { pid: 0x1B89, iface: 2, header: [0, 2], bit: 136 }));
        assert_eq!(default_trigger("G7"), None);
    }
    #[test]
    fn key_up_fills_last_held() {
        use crate::config::{last_unreleased, Step::*};
        assert_eq!(last_unreleased(&[]), None);
        assert_eq!(last_unreleased(&[KeyDown(0x11), KeyDown(0x43)]), Some(0x43));
        assert_eq!(last_unreleased(&[KeyDown(0x11), KeyDown(0x43), KeyUp(0x43)]), Some(0x11));
        assert_eq!(last_unreleased(&[KeyDown(0x11), Delay(50), KeyUp(0x11)]), None);
        assert_eq!(last_unreleased(&[KeyDown(0x41), Tap("Enter".into()), Text("x".into())]), Some(0x41));
    }
    #[test]
    fn mouse_combos() {
        assert_eq!(parse_combo("Ctrl+MouseLeft").unwrap(), vec![0x11, 0x01]);
        assert_eq!(parse_combo("mouse4").unwrap(), vec![0x05]);
        assert_eq!(combo_name(&[0x10, 0x06]), "Shift+MouseForward");
        assert_eq!(repeat_key(&[0x11, 0x01]), None);
        assert_eq!(vk_mouse_button(0x02), Some(MouseButton::Right));
    }

    #[test]
    fn combos() {
        assert_eq!(parse_combo("Ctrl+Shift+Esc").unwrap(), vec![0x11, 0x10, 0x1B]);
        assert_eq!(parse_combo("f13").unwrap(), vec![0x7C]);
        assert_eq!(parse_combo("Win + d").unwrap(), vec![0x5B, 0x44]);
        assert_eq!(parse_combo("Ctrl+plus").unwrap(), vec![0x11, 0xBB]);
        assert!(parse_combo("Ctrl+Bogus").is_err());
        assert_eq!(vk_name(0x7C), "F13");
        assert_eq!(combo_name(&[0x11, 0x43]), "Ctrl+C");
    }
}
