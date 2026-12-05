//! Configuration model, stored as JSON in %APPDATA%\infamous-kb\config.json.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// Where a physical key's press comes from.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Trigger {
    /// A bit in a Corsair vendor HID report (learned by pressing the key).
    Hid { pid: u16, iface: i32, header: [u8; 2], bit: u32 },
    /// A normal Windows virtual-key (e.g. F13 assigned to the G key in hardware/iCUE).
    Vk(u16),
}

impl Trigger {
    pub fn describe(&self) -> String {
        match self {
            Trigger::Hid { pid, iface, bit, .. } => format!("HID {pid:04X}/if{iface} bit {bit}"),
            Trigger::Vk(vk) => format!("Key {}", crate::keys::vk_name(*vk)),
        }
    }
}

/// A physical key the user can bind (G1..G6 by default).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KeyDef {
    pub name: String,
    #[serde(default)]
    pub trigger: Option<Trigger>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Repeat {
    /// Play once per press.
    #[default]
    Once,
    /// Repeat while the key is held.
    WhileHeld,
    /// Press to start repeating, press again to stop.
    Toggle,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Step {
    KeyDown(u16),
    KeyUp(u16),
    /// Press and release a combo such as "Ctrl+Shift+Esc".
    Tap(String),
    Text(String),
    Delay(u32),
    /// Press and release a mouse button.
    Click(MouseButton),
    MouseDown(MouseButton),
    MouseUp(MouseButton),
    /// Turn the wheel by `notches` (positive = up / right).
    Scroll { notches: i32, horizontal: bool },
    /// Move the cursor to screen pixel (x, y), or by (x, y) when `relative`, gliding
    /// there from where it is over `duration_ms` (0 = jump).
    MoveCursor {
        x: i32,
        y: i32,
        relative: bool,
        #[serde(default)]
        duration_ms: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

impl MouseButton {
    pub const ALL: [MouseButton; 5] = [MouseButton::Left, MouseButton::Right, MouseButton::Middle, MouseButton::X1, MouseButton::X2];

    pub fn name(self) -> &'static str {
        match self {
            MouseButton::Left => "Left",
            MouseButton::Right => "Right",
            MouseButton::Middle => "Middle",
            MouseButton::X1 => "Back (X1)",
            MouseButton::X2 => "Forward (X2)",
        }
    }
}

/// The most recently pressed mouse button that a macro holds down at its end.
pub fn last_unreleased_button(steps: &[Step]) -> Option<MouseButton> {
    let mut held: Vec<MouseButton> = Vec::new();
    for s in steps {
        match s {
            Step::MouseDown(b) => {
                held.retain(|v| v != b);
                held.push(*b);
            }
            Step::MouseUp(b) => held.retain(|v| v != b),
            _ => {}
        }
    }
    held.last().copied()
}

/// The most recently pressed key that a macro holds down at its end (a Key down with no
/// Key up after it), so a new Key up step can release it.
pub fn last_unreleased(steps: &[Step]) -> Option<u16> {
    let mut held: Vec<u16> = Vec::new();
    for s in steps {
        match s {
            Step::KeyDown(vk) => {
                held.retain(|v| v != vk);
                held.push(*vk);
            }
            Step::KeyUp(vk) => held.retain(|v| v != vk),
            _ => {}
        }
    }
    held.last().copied()
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub enum Action {
    #[default]
    None,
    /// Behaves like the real key/combo: held down while the G key is held.
    /// With `toggle`, one press latches it down and the next press releases it.
    Remap {
        combo: String,
        #[serde(default)]
        toggle: bool,
        /// Wait this long after the G key goes down before pressing.
        #[serde(default)]
        delay_ms: u32,
        /// Toggle hold only: release automatically after this long (0 = until pressed again).
        #[serde(default)]
        release_after_ms: u32,
    },
    /// Recorded or hand-written sequence of key events and delays.
    Macro {
        steps: Vec<Step>,
        repeat: Repeat,
        /// Pause between repetitions (repeat-while-held and toggle modes).
        #[serde(default)]
        repeat_delay_ms: u32,
    },
    /// Type a block of text.
    Text { text: String },
    /// Start a program.
    Launch { path: String, args: String },
    /// Open a URL, file or folder with its default handler.
    Open { target: String },
    /// Switch to the named profile.
    SwitchProfile { name: String },
    /// Cycle to the next profile.
    NextProfile,
}

impl Action {
    pub const KINDS: [&'static str; 8] =
        ["None", "Remap", "Macro", "Text", "Launch", "Open", "Switch profile", "Next profile"];

    pub fn kind(&self) -> &'static str {
        match self {
            Action::None => "None",
            Action::Remap { .. } => "Remap",
            Action::Macro { .. } => "Macro",
            Action::Text { .. } => "Text",
            Action::Launch { .. } => "Launch",
            Action::Open { .. } => "Open",
            Action::SwitchProfile { .. } => "Switch profile",
            Action::NextProfile => "Next profile",
        }
    }

    pub fn from_kind(kind: &str) -> Action {
        match kind {
            "Remap" => Action::Remap { combo: String::new(), toggle: false, delay_ms: 0, release_after_ms: 0 },
            "Macro" => Action::Macro { steps: Vec::new(), repeat: Repeat::Once, repeat_delay_ms: 0 },
            "Text" => Action::Text { text: String::new() },
            "Launch" => Action::Launch { path: String::new(), args: String::new() },
            "Open" => Action::Open { target: String::new() },
            "Switch profile" => Action::SwitchProfile { name: String::new() },
            "Next profile" => Action::NextProfile,
            _ => Action::None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    /// Executable names (e.g. "game.exe") that activate this profile automatically.
    #[serde(default)]
    pub apps: Vec<String>,
    /// Key name -> action.
    #[serde(default)]
    pub bindings: BTreeMap<String, Action>,
    /// Keys that, when pressed, stop whatever the other G keys are doing (macros, holds,
    /// latched toggles) before running their own action.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub interrupts: BTreeSet<String>,
    /// Key name -> keyboard keys that, when physically pressed, stop that G key's running
    /// macro, held key or latched toggle. The keys themselves still reach the app.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stop_keys: BTreeMap<String, StopKeys>,
    /// Settings-window colours while this profile is selected (None = built-in theme).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colors: Option<ProfileColors>,
}

/// Keys that stop a G key's action.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(from = "StopKeysRepr")]
pub struct StopKeys {
    /// Virtual-key codes.
    pub keys: Vec<u16>,
    /// true = all keys held down together (AND); false = any one of them (OR).
    #[serde(default)]
    pub all: bool,
}

/// Also reads the older single-key form (`"G1": 83`).
#[derive(Deserialize)]
#[serde(untagged)]
enum StopKeysRepr {
    One(u16),
    Full {
        keys: Vec<u16>,
        #[serde(default)]
        all: bool,
    },
}

impl From<StopKeysRepr> for StopKeys {
    fn from(r: StopKeysRepr) -> StopKeys {
        match r {
            StopKeysRepr::One(vk) => StopKeys { keys: vec![vk], all: false },
            StopKeysRepr::Full { keys, all } => StopKeys { keys, all },
        }
    }
}

/// Two sRGB colours the settings window derives its whole palette from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileColors {
    pub background: [u8; 3],
    pub foreground: [u8; 3],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    pub keys: Vec<KeyDef>,
    pub profiles: Vec<Profile>,
    /// Profile used when no app-specific profile matches.
    pub default_profile: String,
    /// Put the keyboard in software mode when iCUE is not running (needed for G keys without iCUE).
    #[serde(default)]
    pub software_mode: bool,
    /// Swallow keys used as Vk triggers so they don't also reach the app.
    #[serde(default = "yes")]
    pub suppress_vk_triggers: bool,
    /// Give iCUE priority: turn all mappings off while iCUE.exe is running.
    #[serde(default = "yes")]
    pub pause_when_icue: bool,
}

fn yes() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Config {
            keys: (1..=6).map(|i| KeyDef { name: format!("G{i}"), trigger: default_trigger(&format!("G{i}")) }).collect(),
            profiles: vec![Profile { name: "Default".into(), apps: vec![], bindings: BTreeMap::new(), interrupts: BTreeSet::new(), stop_keys: BTreeMap::new(), colors: None }],
            default_profile: "Default".into(),
            software_mode: false,
            suppress_vk_triggers: true,
            pause_when_icue: true,
        }
    }
}

/// Known G-key signals per keyboard, so they work without setup:
/// (product id, input interface, report header, bit of G1, number of G keys).
/// G2, G3, ... follow G1 consecutively.
const KNOWN_G_KEYS: &[(u16, i32, [u8; 2], u32, u32)] = &[
    // K95 RGB PLATINUM XT (Bragi): G1-G6 = bits 131-136 on interface 2. Captured on real hardware.
    (0x1B89, 2, [0x00, 0x02], 131, 6),
];

/// Default trigger for "G<n>" if a known keyboard defines it.
pub fn default_trigger(name: &str) -> Option<Trigger> {
    let n: u32 = name.strip_prefix('G')?.parse().ok()?;
    KNOWN_G_KEYS
        .iter()
        .find(|k| n >= 1 && n <= k.4)
        .map(|&(pid, iface, header, g1, _)| Trigger::Hid { pid, iface, header, bit: g1 + n - 1 })
}

pub fn config_dir() -> PathBuf {
    // Override for testing or portable use.
    if let Some(dir) = std::env::var_os("IKB_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("infamous-kb")
}

/// Suffix for single-instance names, so a copy using IKB_CONFIG_DIR runs separately.
pub fn instance_suffix() -> String {
    match std::env::var_os("IKB_CONFIG_DIR") {
        Some(d) => {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            d.hash(&mut h);
            format!("-{:x}", h.finish())
        }
        None => String::new(),
    }
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

impl Config {
    pub fn load() -> Config {
        let path = config_path();
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Config::default();
        };
        // Tolerate a UTF-8 BOM (Notepad / PowerShell add one).
        match serde_json::from_str::<Config>(text.trim_start_matches('\u{feff}')) {
            Ok(mut c) => {
                // Keys never set up get the built-in signal for known keyboards.
                for k in &mut c.keys {
                    if k.trigger.is_none() {
                        k.trigger = default_trigger(&k.name);
                    }
                }
                c
            }
            Err(_) => {
                // Keep the unreadable file instead of letting the next save overwrite it.
                let _ = std::fs::copy(&path, path.with_extension("json.broken"));
                Config::default()
            }
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(config_dir())?;
        let tmp = config_path().with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self).unwrap())?;
        std::fs::rename(tmp, config_path())
    }

    pub fn profile(&self, name: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.name == name)
    }

    /// Profile for a foreground executable, falling back to the default profile.
    pub fn profile_for_exe(&self, exe: &str) -> String {
        self.profiles
            .iter()
            .find(|p| p.apps.iter().any(|a| a.eq_ignore_ascii_case(exe)))
            .map(|p| p.name.clone())
            .unwrap_or_else(|| self.default_profile.clone())
    }
}
