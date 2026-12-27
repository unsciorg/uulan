//! Keys, written once: the protocol sends PC Set-1 scancodes (`0xE0xx` = extended), and every
//! platform's own key codes are mapped here. The Mac host injects macOS virtual key codes
//! (`to_mac`); viewers read macOS key codes (`from_mac`), USB HID usages (iOS / iPadOS,
//! `from_hid`), Android key codes (`from_android`) and characters typed on a soft keyboard
//! (`for_char`). Windows reads and injects scancodes as they are.

pub const ESC: u16 = 0x01;
pub const BACKSPACE: u16 = 0x0E;
pub const TAB: u16 = 0x0F;
pub const ENTER: u16 = 0x1C;
pub const CTRL: u16 = 0x1D;
pub const SHIFT: u16 = 0x2A;
pub const SHIFT_RIGHT: u16 = 0x36;
pub const ALT: u16 = 0x38;
pub const SPACE: u16 = 0x39;
pub const CAPS_LOCK: u16 = 0x3A;
pub const NUM_LOCK: u16 = 0x45;
pub const SCROLL_LOCK: u16 = 0x46;
pub const CTRL_RIGHT: u16 = 0xE01D;
pub const ALT_RIGHT: u16 = 0xE038;
pub const WIN: u16 = 0xE05B;
pub const WIN_RIGHT: u16 = 0xE05C;

/// The modifier keys that differ between a PC and a Mac keyboard, by their PC name: on a Mac
/// `Ctrl` is ⌃ Control, `Alt` ⌥ Option and `Win` ⌘ Command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ModKey {
    Ctrl,
    Alt,
    Win,
}

impl ModKey {
    pub const ALL: [ModKey; 3] = [ModKey::Ctrl, ModKey::Alt, ModKey::Win];

    /// What a computer running `os` (proto::OS_*) calls it.
    pub fn name(self, os: u8) -> &'static str {
        let mac = os == crate::proto::OS_MAC;
        match self {
            ModKey::Ctrl if mac => "⌃ Control",
            ModKey::Alt if mac => "⌥ Option",
            ModKey::Win if mac => "⌘ Command",
            ModKey::Ctrl => "Ctrl",
            ModKey::Alt => "Alt",
            ModKey::Win => "Win",
        }
    }

    fn of(sc: u16) -> Option<(ModKey, bool)> {
        Some(match sc {
            CTRL => (ModKey::Ctrl, false),
            CTRL_RIGHT => (ModKey::Ctrl, true),
            ALT => (ModKey::Alt, false),
            ALT_RIGHT => (ModKey::Alt, true),
            WIN => (ModKey::Win, false),
            WIN_RIGHT => (ModKey::Win, true),
            _ => return None,
        })
    }

    fn scancode(self, right: bool) -> u16 {
        match (self, right) {
            (ModKey::Ctrl, false) => CTRL,
            (ModKey::Ctrl, true) => CTRL_RIGHT,
            (ModKey::Alt, false) => ALT,
            (ModKey::Alt, true) => ALT_RIGHT,
            (ModKey::Win, false) => WIN,
            (ModKey::Win, true) => WIN_RIGHT,
        }
    }
}

/// 按键映射: which modifier of the host each modifier on this keyboard is, one to one (a Mac viewer
/// of a Windows host, or the other way round; between two of a kind keys go as they are).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeyMap {
    pub ctrl: ModKey,
    pub alt: ModKey,
    pub win: ModKey,
}

impl Default for KeyMap {
    /// Command <-> Control, so Cmd+C on a Mac is Ctrl+C on a Windows host (and back).
    fn default() -> Self {
        KeyMap { ctrl: ModKey::Win, alt: ModKey::Alt, win: ModKey::Ctrl }
    }
}

impl KeyMap {
    /// Every key as it is.
    pub const DIRECT: KeyMap = KeyMap { ctrl: ModKey::Ctrl, alt: ModKey::Alt, win: ModKey::Win };

    /// As the switch it was before (「Ctrl 与 Command 互换」), and still is on the phones.
    pub fn from_swap(swap: bool) -> KeyMap {
        if swap {
            KeyMap::default()
        } else {
            KeyMap::DIRECT
        }
    }

    pub fn get(&self, key: ModKey) -> ModKey {
        match key {
            ModKey::Ctrl => self.ctrl,
            ModKey::Alt => self.alt,
            ModKey::Win => self.win,
        }
    }

    fn slot(&mut self, key: ModKey) -> &mut ModKey {
        match key {
            ModKey::Ctrl => &mut self.ctrl,
            ModKey::Alt => &mut self.alt,
            ModKey::Win => &mut self.win,
        }
    }

    /// `key` becomes `to`. The key that was `to` gets what `key` had, so that none is left out.
    pub fn set(&mut self, key: ModKey, to: ModKey) {
        let had = self.get(key);
        if let Some(other) = ModKey::ALL.into_iter().find(|k| self.get(*k) == to) {
            *self.slot(other) = had;
        }
        *self.slot(key) = to;
    }

    /// Each modifier once (a config edited by hand may say anything).
    pub fn is_one_to_one(&self) -> bool {
        ModKey::ALL.iter().all(|to| ModKey::ALL.iter().any(|k| self.get(*k) == *to))
    }

    /// The scancode to send for the key with `sc`: left stays left, right stays right.
    pub fn map(&self, sc: u16) -> u16 {
        match ModKey::of(sc) {
            Some((key, right)) => self.get(key).scancode(right),
            None => sc,
        }
    }

    /// In a number, for an atomic (`InputSender`).
    pub fn pack(self) -> u32 {
        self.ctrl as u32 | (self.alt as u32) << 8 | (self.win as u32) << 16
    }

    pub fn unpack(v: u32) -> KeyMap {
        let key = |n: u32| ModKey::ALL[(v >> n & 0xFF).min(2) as usize];
        KeyMap { ctrl: key(0), alt: key(8), win: key(16) }
    }
}

pub fn is_modifier(sc: u16) -> bool {
    matches!(sc, CTRL | CTRL_RIGHT | SHIFT | SHIFT_RIGHT | 0xE036 | ALT | ALT_RIGHT | WIN | WIN_RIGHT)
}

/// Scancode -> macOS virtual key code (kVK_*).
const MAC: &[(u16, u16)] = &[
    (0x01, 0x35), // Esc
    (0x02, 0x12), (0x03, 0x13), (0x04, 0x14), (0x05, 0x15), (0x06, 0x17), // 1-5
    (0x07, 0x16), (0x08, 0x1A), (0x09, 0x1C), (0x0A, 0x19), (0x0B, 0x1D), // 6-0
    (0x0C, 0x1B), // -
    (0x0D, 0x18), // =
    (0x0E, 0x33), // Backspace
    (0x0F, 0x30), // Tab
    (0x10, 0x0C), (0x11, 0x0D), (0x12, 0x0E), (0x13, 0x0F), (0x14, 0x11), // Q W E R T
    (0x15, 0x10), (0x16, 0x20), (0x17, 0x22), (0x18, 0x1F), (0x19, 0x23), // Y U I O P
    (0x1A, 0x21), // [
    (0x1B, 0x1E), // ]
    (0x1C, 0x24), // Enter
    (0x1D, 0x3B), // Left Ctrl -> Control
    (0x1E, 0x00), (0x1F, 0x01), (0x20, 0x02), (0x21, 0x03), (0x22, 0x05), // A S D F G
    (0x23, 0x04), (0x24, 0x26), (0x25, 0x28), (0x26, 0x25),               // H J K L
    (0x27, 0x29), // ;
    (0x28, 0x27), // '
    (0x29, 0x32), // `
    (0x2A, 0x38), // Left Shift
    (0x2B, 0x2A), // backslash
    (0x2C, 0x06), (0x2D, 0x07), (0x2E, 0x08), (0x2F, 0x09), (0x30, 0x0B), // Z X C V B
    (0x31, 0x2D), (0x32, 0x2E),                                           // N M
    (0x33, 0x2B), // ,
    (0x34, 0x2F), // .
    (0x35, 0x2C), // /
    (0x36, 0x3C), // Right Shift
    (0x37, 0x43), // Keypad *
    (0x38, 0x3A), // Left Alt -> Option
    (0x39, 0x31), // Space
    (0x3A, 0x39), // Caps Lock
    (0x3B, 0x7A), (0x3C, 0x78), (0x3D, 0x63), (0x3E, 0x76), (0x3F, 0x60), // F1-F5
    (0x40, 0x61), (0x41, 0x62), (0x42, 0x64), (0x43, 0x65), (0x44, 0x6D), // F6-F10
    (0x45, 0x47), // Num Lock -> Keypad Clear
    (0x46, 0x6B), // Scroll Lock -> F14
    (0x47, 0x59), (0x48, 0x5B), (0x49, 0x5C), // KP 7 8 9
    (0x4A, 0x4E), // KP -
    (0x4B, 0x56), (0x4C, 0x57), (0x4D, 0x58), // KP 4 5 6
    (0x4E, 0x45), // KP +
    (0x4F, 0x53), (0x50, 0x54), (0x51, 0x55), // KP 1 2 3
    (0x52, 0x52), // KP 0
    (0x53, 0x41), // KP .
    (0x56, 0x0A), // ISO extra key
    (0x57, 0x67), (0x58, 0x6F), // F11 F12
    (0x64, 0x69), (0x65, 0x6B), (0x66, 0x71), (0x67, 0x6A), // F13-F16
    (0x68, 0x40), (0x69, 0x4F), (0x6A, 0x50), (0x6B, 0x5A), // F17-F20
    (0x70, 0x68), // JIS Kana
    (0x73, 0x5E), // JIS Ro (_)
    (0x7B, 0x66), // JIS Muhenkan -> Eisu
    (0x7D, 0x5D), // JIS Yen
    (0x7E, 0x5F), // KP , (JIS/BR)
    (0xE01C, 0x4C), // KP Enter
    (0xE01D, 0x3E), // Right Ctrl -> Right Control
    (0xE020, 0x4A), // Mute
    (0xE02E, 0x49), // Volume Down
    (0xE030, 0x48), // Volume Up
    (0xE035, 0x4B), // KP /
    (0xE036, 0x3C), // Right Shift: the Windows viewer up to 0.5.0 sends it as extended
    (0xE037, 0x69), // Print Screen -> F13
    (0xE038, 0x3D), // Right Alt -> Right Option
    (0xE047, 0x73), // Home
    (0xE048, 0x7E), // Up
    (0xE049, 0x74), // Page Up
    (0xE04B, 0x7B), // Left
    (0xE04D, 0x7C), // Right
    (0xE04F, 0x77), // End
    (0xE050, 0x7D), // Down
    (0xE051, 0x79), // Page Down
    (0xE052, 0x72), // Insert -> Help
    (0xE053, 0x75), // Delete -> Forward Delete
    (0xE05B, 0x37), // Left Win -> Command
    (0xE05C, 0x36), // Right Win -> Right Command
    (0xE05D, 0x6E), // Menu -> Contextual Menu
    (0xE11D, 0x71), // Pause -> F15
];

/// The macOS key code a scancode is injected as.
pub fn to_mac(sc: u16) -> Option<u16> {
    MAC.iter().find(|&&(s, _)| s == sc).map(|&(_, k)| k)
}

/// A key on a Mac keyboard: the scancode it sends.
pub fn from_mac(kc: u16) -> Option<u16> {
    // Keys the PC side has twice: what the key on a Mac keyboard means.
    let pc = match kc {
        0x69 => Some(0xE037), // F13 sits where Print Screen is
        0x6B => Some(0x46),   // F14 -> Scroll Lock
        0x71 => Some(0xE11D), // F15 -> Pause
        0x72 => Some(0xE052), // Help -> Insert
        0x47 => Some(0x45),   // keypad Clear -> Num Lock
        _ => None,
    };
    pc.or_else(|| MAC.iter().filter(|&&(_, k)| k == kc).map(|&(s, _)| s).min())
}

/// USB HID Keyboard/Keypad page (0x07) usage -> scancode; iOS's `UIKeyboardHIDUsage`.
pub fn from_hid(usage: u16) -> Option<u16> {
    const LETTERS: [u16; 26] = [
        0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19, 0x10,
        0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C,
    ];
    Some(match usage {
        0x04..=0x1D => LETTERS[(usage - 0x04) as usize],
        0x1E..=0x27 => 0x02 + (usage - 0x1E), // 1-9, 0
        0x28 => ENTER,
        0x29 => ESC,
        0x2A => BACKSPACE,
        0x2B => TAB,
        0x2C => SPACE,
        0x2D => 0x0C,
        0x2E => 0x0D,
        0x2F => 0x1A,
        0x30 => 0x1B,
        0x31 | 0x32 => 0x2B, // backslash; Non-US # and ~
        0x33 => 0x27,
        0x34 => 0x28,
        0x35 => 0x29,
        0x36 => 0x33,
        0x37 => 0x34,
        0x38 => 0x35,
        0x39 => CAPS_LOCK,
        0x3A..=0x43 => 0x3B + (usage - 0x3A), // F1-F10
        0x44 => 0x57,
        0x45 => 0x58,
        0x46 => 0xE037, // Print Screen
        0x47 => SCROLL_LOCK,
        0x48 => 0xE11D, // Pause
        0x49 => 0xE052,
        0x4A => 0xE047,
        0x4B => 0xE049,
        0x4C => 0xE053,
        0x4D => 0xE04F,
        0x4E => 0xE051,
        0x4F => 0xE04D,
        0x50 => 0xE04B,
        0x51 => 0xE050,
        0x52 => 0xE048,
        0x53 => NUM_LOCK,
        0x54 => 0xE035,
        0x55 => 0x37,
        0x56 => 0x4A,
        0x57 => 0x4E,
        0x58 => 0xE01C,
        0x59 => 0x4F,
        0x5A => 0x50,
        0x5B => 0x51,
        0x5C => 0x4B,
        0x5D => 0x4C,
        0x5E => 0x4D,
        0x5F => 0x47,
        0x60 => 0x48,
        0x61 => 0x49,
        0x62 => 0x52,
        0x63 => 0x53,
        0x64 => 0x56,   // Non-US backslash
        0x65 => 0xE05D, // Application / Context Menu
        0x68..=0x6B => 0x64 + (usage - 0x68), // F13-F16
        0x6C..=0x6F => 0x68 + (usage - 0x6C), // F17-F20
        0xE0 => CTRL,
        0xE1 => SHIFT,
        0xE2 => ALT,
        0xE3 => WIN,
        0xE4 => CTRL_RIGHT,
        0xE5 => SHIFT_RIGHT,
        0xE6 => ALT_RIGHT,
        0xE7 => WIN_RIGHT,
        _ => return None,
    })
}

/// android.view.KeyEvent's KEYCODE_* -> scancode.
pub fn from_android(kc: i32) -> Option<u16> {
    const LETTERS: [u16; 26] = [
        0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19, 0x10,
        0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C,
    ];
    const F: [u16; 12] = [0x3B, 0x3C, 0x3D, 0x3E, 0x3F, 0x40, 0x41, 0x42, 0x43, 0x44, 0x57, 0x58];
    const PAD_1_9: [u16; 9] = [0x4F, 0x50, 0x51, 0x4B, 0x4C, 0x4D, 0x47, 0x48, 0x49];
    Some(match kc {
        29..=54 => LETTERS[(kc - 29) as usize], // A-Z
        7 => 0x0B,                               // 0
        8..=16 => 0x02 + (kc - 8) as u16,        // 1-9
        131..=142 => F[(kc - 131) as usize],     // F1-F12
        145..=153 => PAD_1_9[(kc - 145) as usize],
        144 => 0x52, // NUMPAD_0
        69 => 0x0C,  // MINUS
        70 => 0x0D,  // EQUALS
        71 => 0x1A,  // LEFT_BRACKET
        72 => 0x1B,  // RIGHT_BRACKET
        73 => 0x2B,  // BACKSLASH
        74 => 0x27,  // SEMICOLON
        75 => 0x28,  // APOSTROPHE
        68 => 0x29,  // GRAVE
        55 => 0x33,  // COMMA
        56 => 0x34,  // PERIOD
        76 => 0x35,  // SLASH
        67 => BACKSPACE, // DEL
        112 => 0xE053,   // FORWARD_DEL
        66 => ENTER,
        160 => 0xE01C, // NUMPAD_ENTER
        61 => TAB,
        111 => ESC,
        62 => SPACE,
        19 => 0xE048,  // DPAD_UP
        20 => 0xE050,  // DPAD_DOWN
        21 => 0xE04B,  // DPAD_LEFT
        22 => 0xE04D,  // DPAD_RIGHT
        122 => 0xE047, // MOVE_HOME
        123 => 0xE04F, // MOVE_END
        92 => 0xE049,  // PAGE_UP
        93 => 0xE051,  // PAGE_DOWN
        124 => 0xE052, // INSERT
        120 => 0xE037, // SYSRQ
        121 => 0xE11D, // BREAK
        82 => 0xE05D,  // MENU
        115 => CAPS_LOCK,
        143 => NUM_LOCK,
        116 => SCROLL_LOCK,
        59 => SHIFT,
        60 => SHIFT_RIGHT,
        113 => CTRL,
        114 => CTRL_RIGHT,
        57 => ALT,
        58 => ALT_RIGHT,
        117 => WIN,
        118 => WIN_RIGHT,
        158 => 0x53, // NUMPAD_DOT
        157 => 0x4E, // NUMPAD_ADD
        156 => 0x4A, // NUMPAD_SUBTRACT
        155 => 0x37, // NUMPAD_MULTIPLY
        154 => 0xE035, // NUMPAD_DIVIDE
        _ => return None,
    })
}

/// A browser's `KeyboardEvent.code` (the key's place on the keyboard, as here) for each key it
/// may send.
pub fn dom_codes() -> Vec<(String, u16)> {
    // By HID usage, like the codes themselves.
    const NAMES: &[(u16, &str)] = &[
        (0x28, "Enter"), (0x29, "Escape"), (0x2A, "Backspace"), (0x2B, "Tab"), (0x2C, "Space"), (0x2D, "Minus"),
        (0x2E, "Equal"), (0x2F, "BracketLeft"), (0x30, "BracketRight"), (0x31, "Backslash"), (0x33, "Semicolon"),
        (0x34, "Quote"), (0x35, "Backquote"), (0x36, "Comma"), (0x37, "Period"), (0x38, "Slash"), (0x39, "CapsLock"),
        (0x46, "PrintScreen"), (0x47, "ScrollLock"), (0x48, "Pause"), (0x49, "Insert"), (0x49, "Help"), (0x4A, "Home"),
        (0x4B, "PageUp"), (0x4C, "Delete"), (0x4D, "End"), (0x4E, "PageDown"), (0x4F, "ArrowRight"), (0x50, "ArrowLeft"),
        (0x51, "ArrowDown"), (0x52, "ArrowUp"), (0x53, "NumLock"), (0x54, "NumpadDivide"), (0x55, "NumpadMultiply"),
        (0x56, "NumpadSubtract"), (0x57, "NumpadAdd"), (0x58, "NumpadEnter"), (0x62, "Numpad0"), (0x63, "NumpadDecimal"),
        (0x64, "IntlBackslash"), (0x65, "ContextMenu"), (0xE0, "ControlLeft"), (0xE1, "ShiftLeft"), (0xE2, "AltLeft"),
        (0xE3, "MetaLeft"), (0xE4, "ControlRight"), (0xE5, "ShiftRight"), (0xE6, "AltRight"), (0xE7, "MetaRight"),
    ];
    // Not in `from_hid`.
    const OTHERS: &[(&str, u16)] = &[
        ("KanaMode", 0x70), ("IntlRo", 0x73), ("NonConvert", 0x7B), ("IntlYen", 0x7D), ("NumpadComma", 0x7E),
        ("AudioVolumeMute", 0xE020), ("AudioVolumeDown", 0xE02E), ("AudioVolumeUp", 0xE030),
        // Older browsers.
        ("OSLeft", WIN), ("OSRight", WIN_RIGHT),
    ];
    let range = |from: u16, names: Vec<String>| names.into_iter().enumerate().map(move |(i, n)| (from + i as u16, n));
    let letters = range(0x04, ('A'..='Z').map(|c| format!("Key{c}")).collect());
    let digits = range(0x1E, (1..=10).map(|n| format!("Digit{}", n % 10)).collect());
    let f = range(0x3A, (1..=12).map(|n| format!("F{n}")).collect()).chain(range(0x68, (13..=20).map(|n| format!("F{n}")).collect()));
    let pad = range(0x59, (1..=9).map(|n| format!("Numpad{n}")).collect());
    let named = NAMES.iter().map(|&(u, n)| (u, n.to_string()));
    let all = letters.chain(digits).chain(f).chain(pad).chain(named).filter_map(|(u, n)| Some((n, from_hid(u)?)));
    all.chain(OTHERS.iter().map(|&(n, sc)| (n.to_string(), sc))).collect()
}

/// A character typed on a soft keyboard -> (scancode, with Shift), on a US layout.
pub fn for_char(c: char) -> Option<(u16, bool)> {
    const ROWS: [(&str, &str, &[u16]); 4] = [
        ("1234567890-=", "!@#$%^&*()_+", &[0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D]),
        ("qwertyuiop[]", "QWERTYUIOP{}", &[0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x1B]),
        ("asdfghjkl;'`", "ASDFGHJKL:\"~", &[0x1E, 0x1F, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x29]),
        ("\\zxcvbnm,./", "|ZXCVBNM<>?", &[0x2B, 0x2C, 0x2D, 0x2E, 0x2F, 0x30, 0x31, 0x32, 0x33, 0x34, 0x35]),
    ];
    match c {
        ' ' => return Some((SPACE, false)),
        '\n' | '\r' => return Some((ENTER, false)),
        '\t' => return Some((TAB, false)),
        _ => {}
    }
    for (plain, shifted, codes) in ROWS {
        if let Some(i) = plain.chars().position(|p| p == c) {
            return Some((codes[i], false));
        }
        if let Some(i) = shifted.chars().position(|p| p == c) {
            return Some((codes[i], true));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_both_ways() {
        assert_eq!(to_mac(0x1E), Some(0x00), "A");
        assert_eq!(to_mac(WIN), Some(0x37));
        assert_eq!(to_mac(0x54), None);
        for &(sc, kc) in MAC {
            let back = from_mac(kc).unwrap();
            assert_eq!(to_mac(back), Some(kc), "0x{sc:x}");
        }
        assert_eq!(from_mac(0x3C), Some(SHIFT_RIGHT), "the plain one of two");
        assert_eq!(from_mac(0x69), Some(0xE037));
        assert_eq!(from_mac(0x47), Some(NUM_LOCK));
        assert_eq!(from_mac(0xFF), None);
    }

    #[test]
    fn hid() {
        assert_eq!(from_hid(0x04), Some(0x1E));
        assert_eq!(from_hid(0x1D), Some(0x2C));
        assert_eq!(from_hid(0x1E), Some(0x02));
        assert_eq!(from_hid(0x27), Some(0x0B));
        assert_eq!(from_hid(0x3A), Some(0x3B));
        assert_eq!(from_hid(0x43), Some(0x44));
        assert_eq!(from_hid(0x44), Some(0x57));
        assert_eq!(from_hid(0x50), Some(0xE04B));
        assert_eq!(from_hid(0x6F), Some(0x6B));
        assert_eq!(from_hid(0xE3), Some(WIN));
        assert_eq!(from_hid(0x66), None);
    }

    #[test]
    fn browsers() {
        let codes: std::collections::HashMap<_, _> = dom_codes().into_iter().collect();
        for (name, sc) in [
            ("KeyA", 0x1E), ("KeyZ", 0x2C), ("Digit1", 0x02), ("Digit0", 0x0B), ("F1", 0x3B), ("F12", 0x58), ("F13", 0x64),
            ("F20", 0x6B), ("Numpad7", 0x47), ("Numpad0", 0x52), ("ArrowLeft", 0xE04B), ("MetaLeft", WIN), ("AltRight", ALT_RIGHT),
        ] {
            assert_eq!(codes.get(name), Some(&sc), "{name}");
        }
        assert_eq!(codes.len(), dom_codes().len(), "each once");
        // What a Mac host makes of them (the few it has no key for: PC-only ones).
        assert!(codes.iter().all(|(n, &sc)| to_mac(sc).is_some() || n.is_empty()), "{codes:?}");
    }

    #[test]
    fn android() {
        assert_eq!(from_android(29), Some(0x1E), "A");
        assert_eq!(from_android(54), Some(0x2C), "Z");
        assert_eq!(from_android(7), Some(0x0B), "0");
        assert_eq!(from_android(16), Some(0x0A), "9");
        assert_eq!(from_android(111), Some(ESC));
        assert_eq!(from_android(131), Some(0x3B));
        assert_eq!(from_android(142), Some(0x58));
        assert_eq!(from_android(117), Some(WIN));
        assert_eq!(from_android(160), Some(0xE01C));
        assert_eq!(from_android(24), None, "volume up");
    }

    #[test]
    fn chars() {
        assert_eq!(for_char('a'), Some((0x1E, false)));
        assert_eq!(for_char('A'), Some((0x1E, true)));
        assert_eq!(for_char('!'), Some((0x02, true)));
        assert_eq!(for_char(' '), Some((SPACE, false)));
        assert_eq!(for_char('|'), Some((0x2B, true)));
        assert_eq!(for_char('\r'), Some((ENTER, false)));
        assert_eq!(for_char('中'), None);
    }

    #[test]
    fn modifiers_map_one_to_one() {
        let mut m = KeyMap::default();
        assert_eq!((m.map(CTRL), m.map(WIN_RIGHT), m.map(ALT_RIGHT), m.map(0x1E)), (WIN, CTRL_RIGHT, ALT_RIGHT, 0x1E));
        assert_eq!(KeyMap::from_swap(false).map(CTRL), CTRL);
        // Win takes Alt's: Alt gets the Ctrl that Win had, Ctrl keeps its own.
        m.set(ModKey::Win, ModKey::Alt);
        assert_eq!(m, KeyMap { ctrl: ModKey::Win, alt: ModKey::Ctrl, win: ModKey::Alt });
        for key in ModKey::ALL {
            for to in ModKey::ALL {
                let mut n = m;
                n.set(key, to);
                assert!(n.get(key) == to && n.is_one_to_one(), "{key:?} -> {to:?}: {n:?}");
                assert_eq!(KeyMap::unpack(n.pack()), n);
            }
        }
        assert!(!KeyMap { alt: ModKey::Win, ..m }.is_one_to_one());
        assert!(is_modifier(ALT_RIGHT) && !is_modifier(SPACE));
    }
}
