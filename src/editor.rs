//! Infamous KB settings window. Runs only while open; edits config.json and tells the
//! background process to reload.

#![windows_subsystem = "windows"]

use eframe::egui;
use ikb::config::{Action, Config, KeyDef, MouseButton, Profile, Repeat, Step, Trigger};
use ikb::corsair::{self, HidChange};
use ikb::keys;
use ikb::win::{self, HookKey};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

mod editor_theme;
use editor_theme as theme;

const ICON_RGBA: &[u8] = include_bytes!("../assets/icon64.rgba");

fn main() -> eframe::Result<()> {
    // One editor at a time: focus the existing one instead.
    unsafe {
        use windows_sys::Win32::Foundation::*;
        windows_sys::Win32::System::Threading::CreateMutexW(std::ptr::null(), 0, win::wide(&format!("Local\\InfamousKbEditor{}", ikb::config::instance_suffix())).as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            use windows_sys::Win32::UI::WindowsAndMessaging::*;
            let h = win::find_editor_window();
            if !h.is_null() {
                ShowWindow(h, SW_RESTORE);
                SetForegroundWindow(h);
            }
            return Ok(());
        }
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960.0, 660.0])
            .with_min_inner_size([700.0, 420.0])
            .with_icon(egui::IconData { rgba: ICON_RGBA.to_vec(), width: 64, height: 64 }),
        ..Default::default()
    };
    eframe::run_native(&win::editor_title(), options, Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx)))))
}

enum Learn {
    Off,
    /// Ignore HID bits that change by themselves for a moment.
    Baseline { key: usize, until: Instant, noisy: HashSet<Trigger> },
    /// First Corsair HID press and first normal key press seen since learning started.
    /// HID wins: in software mode every key (G keys included) reports over HID.
    Wait { key: usize, noisy: HashSet<Trigger>, hid: Option<(Trigger, Instant)>, vk: Option<(u16, Instant)> },
}

enum Capture {
    Off,
    Combo { downs: Vec<u16>, held: HashSet<u16> },
    Record { steps: Vec<Step>, last: Option<u32>, held: HashSet<u16> },
    /// Next key pressed becomes the key of macro step `idx` (Key down / Key up).
    StepKey { idx: usize },
    /// Next key pressed is added to the selected G key's stop keys.
    StopKey,
}

struct SoftConfirm {
    deadline: Instant,
    typed: String,
}

/// A copy of one G key's action onto another that already has one, waiting for "Replace".
struct CopyConfirm {
    profile: usize,
    from: String,
    to: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum EditorTab {
    Actions,
    Profiles,
    Settings,
}

struct App {
    icon: egui::TextureHandle,
    tab: EditorTab,
    /// Last input seen from the keyboard (for the "is anything arriving?" readout).
    last_input: Option<(String, Instant)>,
    learn_started: Option<Instant>,
    /// What learning saw, shown live so a failed learn can be diagnosed.
    learn_seen: Vec<String>,
    /// Guided setup: learn G1..G6 one after another.
    wizard: bool,
    /// Modifier state last seen in this window's input (to synthesize Ctrl/Shift/Alt events).
    mods: egui::Modifiers,
    /// When the first unsaved change was made (autosave fires shortly after).
    dirty_since: Option<Instant>,
    /// Serialized config as of the last frame, to notice every edit (for autosave timing).
    snapshot: String,
    cfg: Config,
    dirty: bool,
    sel_key: usize,
    sel_profile: usize,
    hid_rx: Receiver<HidChange>,
    hook_rx: Receiver<HookKey>,
    hook_tid: u32,
    hid: Arc<corsair::Controller>,
    lit: HashSet<String>,
    learn: Learn,
    capture: Capture,
    record_delays: bool,
    new_profile_name: String,
    rename_text: String,
    apps_text: String,
    running: Vec<String>,
    running_at: Option<Instant>,
    /// Open "Browse for program" dialog: what to do with the result, and where it arrives.
    browse: Option<(BrowseFor, Receiver<Option<String>>)>,
    /// When we last told the background app to pause G-key actions (None = not paused).
    paused_daemon: Option<Instant>,
    status: String,
    autostart: bool,
    soft_confirm: Option<SoftConfirm>,
    copy_confirm: Option<CopyConfirm>,
    /// Open "Delete profile?" box: (profile name, what the user has typed so far).
    delete_confirm: Option<(String, String)>,
    /// "Pick" on a Move cursor step: (profile, G key, step index, when to read the cursor).
    pick_pos: Option<(usize, usize, usize, Instant)>,
}

/// What a picked program is for.
#[derive(Clone)]
enum BrowseFor {
    /// Make a new profile for it.
    NewProfile,
    /// Add it to this profile's app list.
    AddTo(String),
}

impl App {
    fn new(ctx: &egui::Context) -> App {
        theme::apply(ctx);
        let icon = ctx.load_texture(
            "Infamous KB icon",
            egui::ColorImage::from_rgba_unmultiplied([64, 64], ICON_RGBA),
            egui::TextureOptions::LINEAR,
        );
        let (htx, hid_rx) = channel();
        let c1 = ctx.clone();
        let hid = corsair::start(
            Arc::new(move |c| {
                let ok = htx.send(c).is_ok();
                c1.request_repaint();
                ok
            }),
            false,
        );
        let (ktx, hook_rx) = channel();
        let hook_tid = win::spawn_hook_thread(ktx);
        let mut cfg = Config::load();
        normalize_keys(&mut cfg);
        hid.want_software.store(cfg.software_mode, std::sync::atomic::Ordering::Relaxed);
        hid.defer_to_daemon.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut app = App {
            icon,
            tab: EditorTab::Actions,
            dirty: false,
            sel_key: 0,
            sel_profile: cfg.profiles.iter().position(|p| p.name == cfg.default_profile).unwrap_or(0),
            cfg,
            hid_rx,
            hook_rx,
            hook_tid,
            hid,
            lit: HashSet::new(),
            learn: Learn::Off,
            capture: Capture::Off,
            record_delays: true,
            new_profile_name: String::new(),
            rename_text: String::new(),
            apps_text: String::new(),
            running: Vec::new(),
            running_at: None,
            browse: None,
            paused_daemon: None,
            status: String::new(),
            autostart: win::autostart_enabled(),
            soft_confirm: None,
            copy_confirm: None,
            delete_confirm: None,
            pick_pos: None,
            last_input: None,
            learn_started: None,
            learn_seen: Vec::new(),
            wizard: false,
            mods: egui::Modifiers::default(),
            dirty_since: None,
            snapshot: String::new(),
        };
        for p in &mut app.cfg.profiles {
            p.bindings.retain(|_, a| *a != Action::None);
        }
        app.snapshot = serde_json::to_string(&app.cfg).unwrap_or_default();
        app.sync_apps_text();
        app
    }

    fn sync_apps_text(&mut self) {
        self.apps_text = self.cfg.profiles.get(self.sel_profile).map(|p| p.apps.join(", ")).unwrap_or_default();
    }

    fn save(&mut self) {
        match self.cfg.save() {
            Ok(()) => {
                self.dirty = false;
                self.dirty_since = None;
                if !win::notify_daemon(win::MSG_RELOAD, 0) {
                    self.status = "Saved, but the background app is not running: click Start.".into();
                }
            }
            Err(e) => self.status = format!("Save failed: {e}"),
        }
    }

    /// The G key whose trigger is this normal key (e.g. G1 set to F13 in iCUE), if any.
    fn g_key_for_vk(&self, vk: u16) -> Option<String> {
        self.key_name_for(&Trigger::Vk(vk))
    }

    /// Where the first macro step without a key is (blocks saving), e.g. "G2 in Default, step 3".
    fn first_alert(&self) -> Option<String> {
        for p in &self.cfg.profiles {
            for (key, a) in &p.bindings {
                if let Action::Macro { steps, .. } = a {
                    if let Some(i) = steps.iter().position(|s| matches!(s, Step::KeyDown(0) | Step::KeyUp(0))) {
                        return Some(format!("{key} in {}, step {}", p.name, i + 1));
                    }
                }
            }
        }
        None
    }

    fn key_name_for(&self, t: &Trigger) -> Option<String> {
        self.cfg.keys.iter().find(|k| k.trigger.as_ref() == Some(t)).map(|k| k.name.clone())
    }

    fn start_learn(&mut self, key: usize) {
        ikb::debug_log(&format!("editor learn start {key}"));
        self.learn_started = Some(Instant::now());
        self.learn_seen.clear();
        self.learn = Learn::Baseline { key, until: Instant::now() + Duration::from_millis(400), noisy: HashSet::new() };
    }

    fn finish_learn(&mut self, key: usize, t: Option<Trigger>) {
        self.learn = Learn::Off;
        let Some(t) = t else {
            self.wizard = false;
            return;
        };
        // During setup, pressing an already-done key again (e.g. G1 twice) is ignored.
        if self.wizard {
            if let Some(prev) = self.cfg.keys[..key].iter().find(|k| k.trigger.as_ref() == Some(&t)) {
                self.status = format!("That was {} again. Press {}.", prev.name, self.cfg.keys[key].name);
                self.start_learn(key);
                return;
            }
        }
        for k in self.cfg.keys.iter_mut() {
            if k.trigger.as_ref() == Some(&t) {
                k.trigger = None;
            }
        }
        self.status = format!("{} is set up.", self.cfg.keys[key].name);
        self.cfg.keys[key].trigger = Some(t);
        self.dirty = true;
        if self.wizard {
            if key + 1 < self.cfg.keys.len() {
                self.sel_key = key + 1;
                self.start_learn(key + 1);
            } else {
                self.wizard = false;
                self.sel_key = 0;
                self.status = "All G keys are set up.".into();
            }
        }
    }

    /// Key events from this window's own input. While the window is focused Windows does not
    /// deliver keys to our low-level hook, so egui's events are the source then.
    fn window_keys(&mut self, ctx: &egui::Context) -> Vec<HookKey> {
        let now = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount() };
        let mut out = Vec::new();
        let (events, final_mods) = ctx.input(|i| (i.events.clone(), i.modifiers));
        let push_mods = |m: egui::Modifiers, out: &mut Vec<HookKey>, prev: &mut egui::Modifiers| {
            for (was, is, vk) in [(prev.ctrl, m.ctrl, 0xA2u16), (prev.shift, m.shift, 0xA0), (prev.alt, m.alt, 0xA4)] {
                if was != is {
                    out.push(HookKey { vk, pressed: is, time: now });
                }
            }
            *prev = m;
        };
        let mut prev = self.mods;
        for e in events {
            match e {
                egui::Event::Key { key, physical_key, pressed, repeat, modifiers } => {
                    push_mods(modifiers, &mut out, &mut prev);
                    if repeat {
                        continue;
                    }
                    if let Some(vk) = egui_key_to_vk(physical_key.unwrap_or(key)) {
                        out.push(HookKey { vk, pressed, time: now });
                    }
                }
                // egui turns Ctrl+C/X/V presses into these instead of key events.
                egui::Event::Copy => out.push(HookKey { vk: 0x43, pressed: true, time: now }),
                egui::Event::Cut => out.push(HookKey { vk: 0x58, pressed: true, time: now }),
                egui::Event::Paste(_) => out.push(HookKey { vk: 0x56, pressed: true, time: now }),
                _ => {}
            }
        }
        push_mods(final_mods, &mut out, &mut prev);
        self.mods = prev;
        out
    }

    fn pump(&mut self, ctx: &egui::Context) {
        // Result of the "Browse..." dialog
        let done = match &self.browse {
            Some((what, rx)) => match rx.try_recv() {
                Ok(picked) => Some(picked.map(|exe| (what.clone(), exe))),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(None),
                Err(_) => None,
            },
            None => None,
        };
        if let Some(picked) = done {
            self.browse = None;
            if let Some((what, exe)) = picked {
                self.use_app(what, exe);
            }
        }
        // HID events
        while let Ok(c) = self.hid_rx.try_recv() {
            if c.pressed {
                let name = self.key_name_for(&c.trigger).unwrap_or_else(|| c.trigger.describe());
                self.last_input = Some((format!("{name} (Corsair HID)"), Instant::now()));
            }
            if let Some(n) = self.key_name_for(&c.trigger) {
                if c.pressed { self.lit.insert(n); } else { self.lit.remove(&n); }
            }
            if c.pressed && !matches!(self.learn, Learn::Off) {
                let note = match &self.learn {
                    Learn::Baseline { .. } => " (ignored: too early)",
                    Learn::Wait { noisy, .. } if noisy.contains(&c.trigger) => " (ignored: changes by itself)",
                    _ => "",
                };
                self.learn_seen.push(format!("{}{note}", c.trigger.describe()));
            }
            match &mut self.learn {
                Learn::Baseline { noisy, .. } => {
                    noisy.insert(c.trigger);
                }
                Learn::Wait { noisy, hid, .. } => {
                    if c.pressed && hid.is_none() && !noisy.contains(&c.trigger) && self.soft_confirm.is_none() {
                        *hid = Some((c.trigger, Instant::now()));
                    }
                }
                Learn::Off => {}
            }
        }
        // Keyboard events: from the hook while another window is in front, from this
        // window's own input while it is focused (never both, to avoid duplicates).
        let focused = ctx.input(|i| i.focused);
        // While a key is being captured (even with another window in front), G-key actions
        // are off so they don't end up in a recording. The background app itself turns them
        // off whenever this window is in front.
        let want_pause = !matches!(self.learn, Learn::Off) || !matches!(self.capture, Capture::Off);
        match (want_pause, self.paused_daemon) {
            // Re-sent every 2 s, so a background app started later also pauses.
            (true, last) if last.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) => {
                win::notify_daemon(win::MSG_PAUSE, 1);
                self.paused_daemon = Some(Instant::now());
            }
            (false, Some(_)) => {
                win::notify_daemon(win::MSG_PAUSE, 0);
                self.paused_daemon = None;
            }
            _ => {}
        }
        let hooked: Vec<HookKey> = self.hook_rx.try_iter().collect();
        let mut keys_in = if focused { Vec::new() } else { hooked };
        keys_in.extend(self.window_keys(ctx));
        if (!matches!(self.learn, Learn::Off) || !matches!(self.capture, Capture::Off)) && self.soft_confirm.is_none() {
            // Keep buttons and text boxes from reacting to the keys being captured.
            ctx.memory_mut(|m| {
                m.stop_text_input();
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
        }
        for k in keys_in {
            if k.pressed {
                self.last_input = Some((keys::vk_name(k.vk), Instant::now()));
            }
            if let Some(n) = self.key_name_for(&Trigger::Vk(k.vk)) {
                if k.pressed { self.lit.insert(n); } else { self.lit.remove(&n); }
            }
            if k.pressed && !matches!(self.learn, Learn::Off) {
                self.learn_seen.push(format!("Key {}", keys::vk_name(k.vk)));
            }
            if let Learn::Wait { vk, .. } = &mut self.learn {
                // Keys typed into the "is your keyboard still typing?" box are not candidates.
                if k.pressed && vk.is_none() && self.soft_confirm.is_none() {
                    *vk = Some((k.vk, Instant::now()));
                }
                continue;
            }
            match &mut self.capture {
                Capture::Combo { downs, held } => {
                    if k.pressed {
                        if held.insert(k.vk) && !downs.contains(&k.vk) {
                            downs.push(k.vk);
                        }
                    } else {
                        held.remove(&k.vk);
                        if held.is_empty() && !downs.is_empty() {
                            let combo = keys::combo_name(downs);
                            self.capture = Capture::Off;
                            if let Some(Action::Remap { combo: c, .. }) = self.current_action_mut() {
                                *c = combo;
                            }
                            self.dirty = true;
                        }
                    }
                }
                Capture::Record { steps, last, held } => {
                    // A G key's own key (e.g. F13 set in iCUE) is never recorded.
                    if self.cfg.keys.iter().any(|g| g.trigger == Some(Trigger::Vk(k.vk))) {
                        continue;
                    }
                    if k.pressed && !held.insert(k.vk) {
                        continue; // auto-repeat
                    }
                    if !k.pressed && !held.remove(&k.vk) {
                        continue;
                    }
                    if self.record_delays {
                        if let Some(t) = *last {
                            let d = k.time.wrapping_sub(t);
                            if d > 0 {
                                steps.push(Step::Delay(d.min(60_000)));
                            }
                        }
                    }
                    *last = Some(k.time);
                    steps.push(if k.pressed { Step::KeyDown(k.vk) } else { Step::KeyUp(k.vk) });
                }
                Capture::StepKey { idx } => {
                    if !k.pressed {
                        continue;
                    }
                    let idx = *idx;
                    if let Some(g) = self.g_key_for_vk(k.vk) {
                        self.status = format!("{g} can't be a macro step key. Press another key.");
                        continue;
                    }
                    self.capture = Capture::Off;
                    if let Some(Action::Macro { steps, .. }) = self.current_action_mut() {
                        if let Some(Step::KeyDown(v) | Step::KeyUp(v)) = steps.get_mut(idx) {
                            *v = k.vk;
                        }
                    }
                    self.dirty = true;
                }
                Capture::StopKey => {
                    if !k.pressed {
                        continue;
                    }
                    if let Some(g) = self.g_key_for_vk(k.vk) {
                        self.status = format!("{g} can't be a stop key. Press another key.");
                        continue;
                    }
                    if keys::vk_mouse_button(k.vk).is_some() {
                        continue;
                    }
                    self.capture = Capture::Off;
                    let g = self.cfg.keys[self.sel_key].name.clone();
                    let s = self.cfg.profiles[self.sel_profile].stop_keys.entry(g).or_default();
                    if !s.keys.contains(&k.vk) {
                        s.keys.push(k.vk);
                    }
                    self.dirty = true;
                }
                Capture::Off => {}
            }
        }
        // Learn state transitions
        let now = Instant::now();
        match std::mem::replace(&mut self.learn, Learn::Off) {
            Learn::Baseline { key, until, noisy } if now >= until => {
                self.learn = Learn::Wait { key, noisy, hid: None, vk: None };
            }
            // A Corsair HID press always wins (G keys only ever report this way).
            Learn::Wait { key, hid: Some((t, at)), .. } if now.duration_since(at) > Duration::from_millis(150) => {
                self.finish_learn(key, Some(t));
            }
            // Only a normal key and no HID at all: e.g. a G key that iCUE maps to F13.
            Learn::Wait { key, hid: None, vk: Some((v, at)), .. } if now.duration_since(at) > Duration::from_millis(400) => {
                self.finish_learn(key, Some(Trigger::Vk(v)));
            }
            other => self.learn = other,
        }
        if let Some(sc) = &self.soft_confirm {
            if now >= sc.deadline {
                self.soft_confirm = None;
                self.set_software_mode(false);
                self.status = "Software mode reverted (not confirmed).".into();
            }
        }
    }

    /// Turn software mode on/off (applied by both this window and the background app).
    /// Turning it on starts the "is your keyboard still typing?" check.
    fn set_software_mode(&mut self, on: bool) {
        self.cfg.software_mode = on;
        self.hid.want_software.store(on, std::sync::atomic::Ordering::Relaxed);
        self.save();
        if on {
            self.soft_confirm = Some(SoftConfirm { deadline: Instant::now() + Duration::from_secs(20), typed: String::new() });
        }
    }

    /// Copy `from`'s action onto `to` in profile `profile`, replacing whatever `to` had.
    fn copy_action(&mut self, profile: usize, from: &str, to: &str) {
        let Some(p) = self.cfg.profiles.get_mut(profile) else { return };
        let Some(a) = p.bindings.get(from).cloned() else { return };
        p.bindings.insert(to.to_string(), a);
        // "Stops other G keys" is part of how the key behaves: copy it too.
        if p.interrupts.contains(from) {
            p.interrupts.insert(to.to_string());
        } else {
            p.interrupts.remove(to);
        }
        match p.stop_keys.get(from).cloned() {
            Some(s) => p.stop_keys.insert(to.to_string(), s),
            None => p.stop_keys.remove(to),
        };
        self.status = format!("Copied {from} to {to}.");
        self.dirty = true;
    }

    /// Copy the selected key's action to `to`, asking first if `to` already has an action.
    fn request_copy(&mut self, to: String) {
        let from = self.cfg.keys[self.sel_key].name.clone();
        let profile = self.sel_profile;
        let taken = self.cfg.profiles[profile].bindings.get(&to).is_some_and(|a| *a != Action::None);
        if taken {
            self.copy_confirm = Some(CopyConfirm { profile, from, to });
        } else {
            self.copy_action(profile, &from, &to);
        }
    }

    fn current_action_mut(&mut self) -> Option<&mut Action> {
        let key = self.cfg.keys.get(self.sel_key)?.name.clone();
        let p = self.cfg.profiles.get_mut(self.sel_profile)?;
        Some(p.bindings.entry(key).or_default())
    }
}

impl Drop for App {
    fn drop(&mut self) {
        win::stop_thread(self.hook_tid);
        self.hid.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if self.dirty {
            // Never lose changes when the window is closed, but never save a step without a key.
            for p in &mut self.cfg.profiles {
                for a in p.bindings.values_mut() {
                    if let Action::Macro { steps, .. } = a {
                        steps.retain(|s| !matches!(s, Step::KeyDown(0) | Step::KeyUp(0)));
                    }
                }
            }
            self.save();
        }
        if self.paused_daemon.is_some() {
            win::notify_daemon(win::MSG_PAUSE, 0);
        }
    }
}

/// Always G1..G6 (plus any extras), sorted by number.
fn normalize_keys(cfg: &mut Config) {
    for i in 1..=6 {
        let n = format!("G{i}");
        if !cfg.keys.iter().any(|k| k.name == n) {
            cfg.keys.push(KeyDef { name: n, trigger: None });
        }
    }
    let num = |k: &KeyDef| k.name.trim_start_matches('G').parse::<u32>().unwrap_or(u32::MAX);
    cfg.keys.sort_by_key(num);
}

fn egui_key_to_vk(k: egui::Key) -> Option<u16> {
    use egui::Key::*;
    Some(match k {
        ArrowDown => 0x28, ArrowLeft => 0x25, ArrowRight => 0x27, ArrowUp => 0x26,
        Escape => 0x1B, Tab => 0x09, Backspace => 0x08, Enter => 0x0D, Space => 0x20,
        Insert => 0x2D, Delete => 0x2E, Home => 0x24, End => 0x23, PageUp => 0x21, PageDown => 0x22,
        Comma => 0xBC, Backslash | Pipe => 0xDC, Slash | Questionmark => 0xBF,
        OpenBracket | OpenCurlyBracket => 0xDB, CloseBracket | CloseCurlyBracket => 0xDD,
        Backtick => 0xC0, Minus => 0xBD, Period => 0xBE, Plus | Equals => 0xBB,
        Semicolon | Colon => 0xBA, Quote => 0xDE,
        BrowserBack => 0xA6, BrowserForward => 0xA7, BrowserRefresh => 0xA8, BrowserHome => 0xAC,
        MediaPlayPause => 0xB3, MediaTrackNext => 0xB0, MediaTrackPrevious => 0xB1,
        _ => return keys::parse_key(k.name()), // letters, digits ("0"..), F1..F24
    })
}

fn step_label(s: &Step) -> String {
    match s {
        Step::KeyDown(0) => "down ?".into(),
        Step::KeyUp(0) => "up ?".into(),
        Step::KeyDown(v) => format!("down {}", keys::vk_name(*v)),
        Step::KeyUp(v) => format!("up {}", keys::vk_name(*v)),
        Step::Tap(c) => format!("Tap {c}"),
        Step::Text(t) => format!("Text \"{t}\""),
        Step::Delay(ms) => format!("Wait {ms} ms"),
        Step::Click(b) => format!("Click {}", b.name()),
        Step::MouseDown(b) => format!("Mouse down {}", b.name()),
        Step::MouseUp(b) => format!("Mouse up {}", b.name()),
        Step::Scroll { notches, horizontal } => format!("Scroll {notches}{}", if *horizontal { " sideways" } else { "" }),
        Step::MoveCursor { x, y, relative, duration_ms } => {
            format!("Move {} {x}, {y}{}", if *relative { "by" } else { "to" }, if *duration_ms > 0 { format!(" over {duration_ms} ms") } else { String::new() })
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &ui.ctx().clone();
        self.pump(ctx);
        theme::set(ctx, self.cfg.profiles.get(self.sel_profile).and_then(|p| p.colors));
        // Autosave: apply changes ~0.6 s after they are made (not mid-capture).
        // Viewing a key creates an empty "None" entry; drop those so they never count as edits.
        for p in &mut self.cfg.profiles {
            p.bindings.retain(|_, a| *a != Action::None);
        }
        // Every edit restarts the timer, so typing (e.g. an app name) saves once you pause.
        let snap = serde_json::to_string(&self.cfg).unwrap_or_default();
        if snap != self.snapshot {
            self.snapshot = snap;
            self.dirty = true;
            self.dirty_since = Some(Instant::now());
        }
        if self.dirty && matches!(self.capture, Capture::Off) && self.first_alert().is_none() {
            if self.dirty_since.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(1000) {
                self.save();
            }
        }
        let busy = self.dirty || !matches!(self.learn, Learn::Off) || !matches!(self.capture, Capture::Off) || self.soft_confirm.is_some();
        ctx.request_repaint_after(Duration::from_millis(if busy { 50 } else { 1000 }));

        egui::Panel::top("top")
            .frame(
                egui::Frame::new()
                    .fill(theme::pal().chrome)
                    .inner_margin(egui::Margin::symmetric(18, 12)),
            )
            .show(ui, |ui| self.header(ui));

        egui::Panel::bottom("status")
            .frame(
                egui::Frame::new()
                    .fill(theme::pal().chrome)
                    .inner_margin(egui::Margin::symmetric(18, 7)),
            )
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let (saved, color) = match (self.dirty, self.first_alert()) {
                        (true, Some(at)) => (
                            format!("Missing key in {at}. Changes pending."),
                            theme::pal().warning,
                        ),
                        (true, None) => ("Saving…".into(), theme::pal().muted),
                        _ => ("All changes saved".into(), theme::pal().success),
                    };
                    ui.label(egui::RichText::new(saved).small().color(color));
                    ui.separator();
                    let input = match &self.last_input {
                        Some((what, at)) if at.elapsed() < Duration::from_secs(10) => {
                            format!("Last key seen: {what}")
                        }
                        _ => "Last key seen: none in the last 10 s".into(),
                    };
                    ui.label(egui::RichText::new(input).small().weak());
                    if !self.status.is_empty() {
                        ui.separator();
                        ui.small(&self.status);
                    }
                });
            });

        if self.tab != EditorTab::Settings {
            egui::Panel::left(("editor_sidebar", self.tab))
                .resizable(false)
                .exact_size(244.0)
                .frame(egui::Frame::new().fill(theme::pal().chrome).inner_margin(16))
                .show(ui, |ui| {
                    if self.tab == EditorTab::Profiles {
                        // "+" pinned to the bottom, the list scrolling above it.
                        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                            self.new_profile_button(ui);
                            ui.add_space(4.0);
                            ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                                egui::ScrollArea::vertical()
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| self.profile_picker(ui));
                            });
                        });
                        return;
                    }
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| match self.tab {
                            EditorTab::Actions => self.key_picker(ui),
                            EditorTab::Profiles | EditorTab::Settings => {}
                        });
                });
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::pal().background).inner_margin(18))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(self.tab)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        theme::card().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            match self.tab {
                                EditorTab::Actions => self.action_editor(ui),
                                EditorTab::Profiles => self.profile_editor(ui),
                                EditorTab::Settings => self.keyboard_settings(ui),
                            }
                        });
                    });
            });

        if let Some(sc) = &mut self.soft_confirm {
            let left = sc
                .deadline
                .saturating_duration_since(Instant::now())
                .as_secs();
            let mut confirmed = false;
            egui::Window::new("Is your keyboard still typing?").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.label("Software mode is on. Type \"ok\" below with the Corsair keyboard to keep it.");
                ui.colored_label(theme::pal().warning, format!("Reverting automatically in {left} s."));
                let r = ui.text_edit_singleline(&mut sc.typed);
                r.request_focus();
                confirmed = sc.typed.trim().eq_ignore_ascii_case("ok");
            });
            if confirmed {
                self.soft_confirm = None;
                self.status = "Software mode kept.".into();
            }
        }

        if let Some((name, typed)) = &mut self.delete_confirm {
            // Like deleting a GitHub repo: type the profile's name to enable the button.
            let mut answer = None;
            let modal = egui::Modal::new(egui::Id::unique("delete_confirm")).show(ctx, |ui| {
                ui.set_width(360.0);
                ui.heading(format!("Delete \"{name}\"?"));
                ui.add_space(4.0);
                ui.label("This removes the profile and all its G-key actions. It can't be undone.");
                ui.add_space(4.0);
                ui.label(format!("Type {name} to confirm:"));
                let r = ui.add(egui::TextEdit::singleline(typed).hint_text(name.as_str()).desired_width(f32::INFINITY));
                r.request_focus();
                let matches = typed.as_str() == name.as_str();
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let p = theme::pal();
                    let delete = egui::Button::new(egui::RichText::new("Delete profile").strong().color(p.on_danger))
                        .fill(p.error)
                        .stroke(egui::Stroke::new(1.0, p.error));
                    let enter = matches && r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.add_enabled(matches, delete).clicked() || enter {
                        answer = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        answer = Some(false);
                    }
                });
            });
            if modal.should_close() && answer.is_none() {
                answer = Some(false);
            }
            if let Some(yes) = answer {
                let (name, _) = self.delete_confirm.take().unwrap();
                let i = self.cfg.profiles.iter().position(|p| p.name == name);
                match i {
                    Some(i) if yes && name != self.cfg.default_profile && self.cfg.profiles.len() > 1 => {
                        self.cfg.profiles.remove(i);
                        self.sel_profile = self.cfg.profiles.iter().position(|p| p.name == self.cfg.default_profile).unwrap_or(0);
                        self.sync_apps_text();
                        self.dirty = true;
                        self.status = format!("Deleted profile \"{name}\".");
                    }
                    _ => {}
                }
            }
        }

        if let Some(cc) = &self.copy_confirm {
            let p = &self.cfg.profiles[cc.profile];
            let kind = |k: &str| p.bindings.get(k).map_or("None", Action::kind);
            let (to_kind, from_kind) = (kind(&cc.to), kind(&cc.from));
            let mut answer = None;
            let modal = egui::Modal::new(egui::Id::unique("copy_confirm")).show(ctx, |ui| {
                ui.set_width(340.0);
                ui.heading(format!("Replace {}'s action?", cc.to));
                ui.add_space(4.0);
                ui.label(format!(
                    "{} already has a {to_kind} action in profile \"{}\". Replace it with {}'s {from_kind} action?",
                    cc.to, p.name, cc.from
                ));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if theme::primary(ui, "Replace").clicked() {
                        answer = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        answer = Some(false);
                    }
                });
            });
            if modal.should_close() && answer.is_none() {
                answer = Some(false);
            }
            if let Some(yes) = answer {
                let cc = self.copy_confirm.take().unwrap();
                if yes {
                    self.copy_action(cc.profile, &cc.from, &cc.to);
                } else {
                    self.status = format!("{} left unchanged.", cc.to);
                }
            }
        }
    }
}

impl App {
    fn header(&mut self, ui: &mut egui::Ui) {
        let (keyboard, icue_running) = {
            let status = self.hid.status.lock().unwrap();
            let keyboard = if status.keyboards.is_empty() {
                "No Corsair keyboard detected".to_string()
            } else {
                status
                    .keyboards
                    .iter()
                    .map(|k| format!("{}{}", k.name, if k.bragi { "" } else { " (legacy)" }))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            (keyboard, status.icue_running)
        };
        let running = !win::daemon_window().is_null();
        let (_, header) = ui.allocate_space(egui::vec2(ui.available_width(), 48.0));
        let icon =
            egui::Rect::from_min_size(header.min + egui::vec2(0.0, 2.0), egui::vec2(44.0, 44.0));
        ui.place(icon, egui::Image::new((self.icon.id(), icon.size())));

        let service =
            egui::Rect::from_min_max(egui::pos2(header.right() - 224.0, header.top()), header.max);
        let title = egui::Rect::from_min_max(
            egui::pos2(
                icon.right() + ui.spacing().item_spacing.x,
                header.top() + 2.0,
            ),
            egui::pos2(
                service.left() - ui.spacing().item_spacing.x,
                header.bottom(),
            ),
        );
        let mut title_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(title)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        title_ui.spacing_mut().item_spacing.y = 2.0;
        title_ui.label(egui::RichText::new("Infamous KB").size(25.0).strong());
        title_ui.add(egui::Label::new(egui::RichText::new(keyboard).small().weak()).truncate());

        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(service)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
            |ui| {
                if !running && theme::primary(ui, "Start").clicked() {
                    if let Ok(exe) = std::env::current_exe() {
                        win::shell_open(
                            &exe.with_file_name("infamous-kb.exe").to_string_lossy(),
                            "",
                        );
                    }
                }
                let (label, color) = if running {
                    ("Background app running", theme::pal().success)
                } else {
                    ("Background app stopped", theme::pal().warning)
                };
                egui::Frame::new()
                    .fill(theme::pal().surface)
                    .stroke(egui::Stroke::new(1.0, theme::pal().border))
                    .inner_margin(egui::Margin::symmetric(9, 5))
                    .corner_radius(7)
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new(label).small().color(color));
                    });
            },
        );
        ui.separator();
        let capturing = !matches!(self.capture, Capture::Off) || !matches!(self.learn, Learn::Off);
        ui.horizontal_wrapped(|ui| {
            for (tab, label) in [
                (EditorTab::Actions, "G-key actions"),
                (EditorTab::Profiles, "Profiles"),
                (EditorTab::Settings, "Settings"),
            ] {
                let selected = self.tab == tab;
                let button = egui::Button::selectable(selected, label);
                if ui.add_enabled(!capturing || selected, button)
                    .on_disabled_hover_text("Finish or cancel key capture before switching tabs.")
                    .clicked()
                {
                    self.tab = tab;
                }
            }
        });
        if self.tab == EditorTab::Actions {
            ui.separator();
            self.action_profile_bar(ui, capturing);
        }
        if icue_running && self.cfg.pause_when_icue {
            ui.colored_label(
                theme::pal().warning,
                "iCUE has priority. Mappings are paused while iCUE runs.",
            );
        } else if icue_running {
            ui.label(
                egui::RichText::new("Clear G-key actions in iCUE to prevent double inputs.")
                    .small()
                    .weak(),
            );
        }
    }

    fn keyboard_settings(&mut self, ui: &mut egui::Ui) {
        ui.heading("Startup");
        if ui
            .checkbox(&mut self.autostart, "Start with Windows")
            .changed()
        {
            if let Ok(exe) = std::env::current_exe() {
                win::set_autostart(self.autostart, &exe.with_file_name("infamous-kb.exe"));
            }
        }
        ui.label(egui::RichText::new("Launch the background app when you sign in.").small().weak());
        ui.separator();
        ui.heading("Keyboard behavior");
        self.dirty |= ui
            .checkbox(&mut self.cfg.suppress_vk_triggers, "Swallow trigger keys")
            .on_hover_text("When a normal key (e.g. F13) is a trigger, don't pass it on to apps")
            .changed();
        ui.label(egui::RichText::new("Keep trigger keystrokes, such as F13, from reaching the foreground app.").small().weak());
        self.dirty |= ui
            .checkbox(&mut self.cfg.pause_when_icue, "Turn off while iCUE runs")
            .on_hover_text("Give iCUE priority: all Infamous KB mappings stop while iCUE.exe is running and resume when it exits")
            .changed();
        ui.label(egui::RichText::new("Pause Infamous KB mappings while Corsair iCUE is open.").small().weak());
        let mut software_mode = self.cfg.software_mode;
        if ui
            .checkbox(&mut software_mode, "Software mode when iCUE is closed")
            .on_hover_text("Needed for G keys to report anything without iCUE. Re-sent every 2 s; reverts to hardware mode on exit.")
            .changed()
        {
            self.set_software_mode(software_mode);
        }
        ui.label(egui::RichText::new("Let supported Corsair keyboards report G-key presses without iCUE.").small().weak());
    }

    fn key_picker(&mut self, ui: &mut egui::Ui) {
        ui.heading("G keys");
        ui.add_space(2.0);
        let learning_key = match &self.learn {
            Learn::Baseline { key, .. } | Learn::Wait { key, .. } => Some(*key),
            Learn::Off => None,
        };
        let bindings = &self.cfg.profiles[self.sel_profile].bindings;
        for (i, key) in self.cfg.keys.iter().enumerate() {
            let (label, color) = if self.lit.contains(&key.name) {
                ("Pressed", theme::pal().success)
            } else if learning_key == Some(i) {
                ("Listening…", theme::pal().accent)
            } else if key.trigger.is_none() {
                ("Not set up", theme::pal().warning)
            } else {
                (
                    bindings
                        .get(&key.name)
                        .filter(|a| **a != Action::None)
                        .map_or("Unassigned", Action::kind),
                    theme::pal().muted,
                )
            };
            let row = egui::Button::new(
                egui::RichText::new(&key.name)
                    .monospace()
                    .size(16.0)
                    .strong(),
            )
            .selected(self.sel_key == i)
            .right_text(egui::RichText::new(label).small().color(color))
            .min_size(egui::vec2(ui.available_width(), 36.0));
            let mut response = ui.add(row);
            if let Some(trigger) = &key.trigger {
                response = response.on_hover_text(trigger.describe());
            }
            if response.clicked() {
                self.sel_key = i;
            }
        }
        ui.separator();
        let (icue, sw_active) = {
            let st = self.hid.status.lock().unwrap();
            (st.icue_running, st.software_mode_active)
        };
        let g_keys_silent = !icue && !sw_active;
        if let Some(i) = learning_key {
            ui.colored_label(
                theme::pal().accent,
                egui::RichText::new(format!("Press {} now", self.cfg.keys[i].name)).strong(),
            );
            for s in self.learn_seen.iter().rev().take(3) {
                ui.small(format!("seen: {s}"));
            }
            let waited = self
                .learn_started
                .map(|t| t.elapsed().as_secs())
                .unwrap_or(0);
            if g_keys_silent {
                ui.colored_label(
                        theme::pal().warning,
                        "The keyboard is in hardware mode (iCUE closed, software mode off), so G keys send nothing.",
                    );
                if !self.cfg.software_mode
                    && self.soft_confirm.is_none()
                    && ui.button("Turn on software mode").clicked()
                {
                    self.set_software_mode(true);
                }
            } else if waited >= 8 {
                ui.small("Nothing received yet. Press the key again.");
            }
            if ui.button("Cancel").clicked() {
                self.wizard = false;
                self.learn = Learn::Off;
            }
        } else {
            let all_set = self.cfg.keys.iter().all(|k| k.trigger.is_some());
            if g_keys_silent {
                ui.colored_label(
                        theme::pal().warning,
                        "G keys are silent in hardware mode. Turn on \"Software mode when iCUE is closed\" (or start iCUE).",
                    );
            }
            let setup = if all_set {
                ui.button("Redo G-key setup")
            } else {
                theme::primary(ui, "Set up G keys")
            };
            if setup
                .on_hover_text("Press G1 to G6 once, in order, so the app knows each key")
                .clicked()
            {
                self.wizard = true;
                self.sel_key = 0;
                self.start_learn(0);
            }
        }
        ui.label(egui::RichText::new("G-key actions are paused while this window is in front. Use \"Test in 3 s\" to try one.").small().weak());
    }

    fn action_profile_bar(&mut self, ui: &mut egui::Ui, capturing: bool) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Editing actions for");
            ui.add_enabled_ui(!capturing, |ui| {
                let before = self.sel_profile;
                egui::ComboBox::from_id_salt("action_profile")
                    .selected_text(&self.cfg.profiles[self.sel_profile].name)
                    .show_ui(ui, |ui| {
                        for (i, profile) in self.cfg.profiles.iter().enumerate() {
                            ui.selectable_value(&mut self.sel_profile, i, &profile.name);
                        }
                    });
                if before != self.sel_profile {
                    self.sync_apps_text();
                }
                if ui.button("Edit profile").clicked() {
                    self.tab = EditorTab::Profiles;
                }
            });
        });
    }

    fn profile_picker(&mut self, ui: &mut egui::Ui) {
        ui.heading("Profiles");
        let before = self.sel_profile;
        for (index, profile) in self.cfg.profiles.iter().enumerate() {
            let scope = if profile.name == self.cfg.default_profile {
                "Global"
            } else if profile.apps.is_empty() {
                "Manual"
            } else {
                "App-specific"
            };
            let row = egui::Button::new(&profile.name)
                .selected(index == self.sel_profile)
                .right_text(egui::RichText::new(scope).small().weak())
                .truncate()
                .min_size(egui::vec2(ui.available_width(), 36.0));
            if ui.add(row).on_hover_text(&profile.name).clicked() {
                self.sel_profile = index;
            }
        }
        if before != self.sel_profile {
            self.sync_apps_text();
        }
    }

    fn profile_editor(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.heading(&self.cfg.profiles[self.sel_profile].name);
            if ui.button("Edit G-key actions").clicked() {
                self.tab = EditorTab::Actions;
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.rename_text).hint_text("New name").desired_width(130.0));
            let name = self.rename_text.trim().to_string();
            let valid = !name.is_empty() && self.cfg.profile(&name).is_none();
            if ui.add_enabled(valid, egui::Button::new("Rename")).clicked() {
                let old = std::mem::replace(&mut self.cfg.profiles[self.sel_profile].name, name.clone());
                if self.cfg.default_profile == old {
                    self.cfg.default_profile = name.clone();
                }
                self.rename_text.clear();
                self.dirty = true;
            }
            let is_default = self.cfg.profiles[self.sel_profile].name == self.cfg.default_profile;
            if ui.add_enabled(!is_default, egui::Button::new("Make default")).clicked() {
                self.cfg.default_profile = self.cfg.profiles[self.sel_profile].name.clone();
                self.dirty = true;
            }
            if ui.add_enabled(!is_default && self.cfg.profiles.len() > 1, egui::Button::new("Delete...")).clicked() {
                self.delete_confirm = Some((self.cfg.profiles[self.sel_profile].name.clone(), String::new()));
            }
        });
        self.profile_colors(ui);
        if self.cfg.profiles[self.sel_profile].name == self.cfg.default_profile {
            ui.label(egui::RichText::new("The default profile applies to apps without their own profile.").weak());
            if !self.cfg.profiles[self.sel_profile].apps.is_empty() {
                // App lists do nothing on the default profile; drop them to avoid confusion.
                self.cfg.profiles[self.sel_profile].apps.clear();
                self.apps_text.clear();
            }
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("Activate for apps:");
            let w = ui.available_width().clamp(120.0, 300.0);
            let r = ui.add(egui::TextEdit::singleline(&mut self.apps_text).hint_text("game.exe, obs64.exe").desired_width(w));
            if r.changed() {
                self.cfg.profiles[self.sel_profile].apps =
                    self.apps_text.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
                self.dirty = true;
            }
            let name = self.cfg.profiles[self.sel_profile].name.clone();
            self.app_picker(ui, "Add open app...", BrowseFor::AddTo(name));
        });
        if self.cfg.profiles[self.sel_profile].apps.is_empty() {
            ui.label("No apps yet: this profile is only used when picked from the tray menu or a Switch profile key.");
        }
    }

    /// Background and foreground pickers; the window's palette is derived from them.
    fn profile_colors(&mut self, ui: &mut egui::Ui) {
        let profile = &mut self.cfg.profiles[self.sel_profile];
        ui.horizontal_wrapped(|ui| {
            ui.label("Colours:");
            let mut c = profile.colors.unwrap_or(theme::DEFAULT_COLORS);
            let mut changed = false;
            ui.label(egui::RichText::new("Background").weak());
            changed |= ui.color_edit_button_srgb(&mut c.background).on_hover_text("Window background").changed();
            ui.label(egui::RichText::new("Foreground").weak());
            changed |= ui.color_edit_button_srgb(&mut c.foreground).on_hover_text("Accent and text tint").changed();
            if changed {
                profile.colors = (c != theme::DEFAULT_COLORS).then_some(c);
            }
            if ui.add_enabled(profile.colors.is_some(), egui::Button::new("Reset")).clicked() {
                profile.colors = None;
            }
        });
        ui.label(egui::RichText::new("Just for fun: this window takes these colours while the profile is selected.").small().weak());
    }

    /// Drop-down of apps that have a window open right now, plus a Browse button for any
    /// program on disk. The chosen app is used for `what`.
    fn app_picker(&mut self, ui: &mut egui::Ui, label: &str, what: BrowseFor) {
        let mut picked = None;
        let resp = egui::ComboBox::from_id_salt(label).selected_text(label).width(200.0).show_ui(ui, |ui| {
            picked = self.running_app_list(ui);
        });
        if resp.inner.is_none() {
            // Closed: refresh next time it opens.
            self.running_at = None;
        }
        self.browse_button(ui, what.clone());
        if let Some(path) = picked {
            self.use_app(what, path);
        }
    }

    /// Apps with a window open right now (refreshed every 2 s); returns the clicked app's path.
    fn running_app_list(&mut self, ui: &mut egui::Ui) -> Option<String> {
        let stale = self.running_at.is_none_or(|t| t.elapsed() > Duration::from_secs(2));
        if stale {
            self.running = win::running_apps();
            self.running_at = Some(Instant::now());
        }
        if self.running.is_empty() {
            ui.label("No app windows found");
        }
        let mut picked = None;
        for path in &self.running {
            if ui.selectable_label(false, win::exe_name(path)).on_hover_text(path).clicked() {
                picked = Some(path.clone());
            }
        }
        picked
    }

    fn browse_button(&mut self, ui: &mut egui::Ui, what: BrowseFor) -> bool {
        let browsing = self.browse.is_some();
        let clicked = ui
            .add_enabled(!browsing, egui::Button::new("Browse..."))
            .on_hover_text("Pick the app's .exe file, for apps that aren't open right now")
            .clicked();
        if clicked {
            let (tx, rx) = channel();
            let owner = win::find_editor_window() as isize;
            let c = ui.ctx().clone();
            std::thread::spawn(move || {
                let _ = tx.send(win::browse_exe(owner));
                c.request_repaint();
            });
            self.browse = Some((what, rx));
        }
        clicked
    }

    /// "+" at the bottom of the profile list: a blank profile, a copy of the selected one,
    /// or one for an app (coloured from the app's icon).
    fn new_profile_button(&mut self, ui: &mut egui::Ui) {
        let button = egui::Button::new(egui::RichText::new("+  New profile").strong())
            .min_size(egui::vec2(ui.available_width(), 34.0));
        let resp = ui.add(button);
        let mut close = false;
        egui::Popup::from_toggle_button_response(&resp)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .align(egui::RectAlign::TOP_START)
            .width(260.0)
            .show(|ui| {
                ui.label(egui::RichText::new("New profile").strong());
                let r = ui.add(egui::TextEdit::singleline(&mut self.new_profile_name).hint_text("Name").desired_width(f32::INFINITY));
                let name = self.new_profile_name.trim().to_string();
                let valid = !name.is_empty() && self.cfg.profile(&name).is_none();
                let enter = valid && r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.horizontal(|ui| {
                    if ui.add_enabled(valid, egui::Button::new("Blank")).clicked() || enter {
                        self.cfg.profiles.push(Profile { name: name.clone(), apps: vec![], bindings: BTreeMap::new(), interrupts: BTreeSet::new(), stop_keys: BTreeMap::new(), colors: None });
                        close = true;
                    }
                    let current = self.cfg.profiles[self.sel_profile].name.clone();
                    if ui
                        .add_enabled(valid, egui::Button::new("Copy of current").truncate())
                        .on_hover_text(format!("Same G-key actions and colours as \"{current}\""))
                        .clicked()
                    {
                        let mut p = self.cfg.profiles[self.sel_profile].clone();
                        p.name = name.clone();
                        p.apps.clear();
                        self.cfg.profiles.push(p);
                        close = true;
                    }
                });
                if close {
                    self.sel_profile = self.cfg.profiles.len() - 1;
                    self.new_profile_name.clear();
                    self.sync_apps_text();
                    self.dirty = true;
                }
                ui.separator();
                ui.label(egui::RichText::new("For an app").strong());
                ui.label(egui::RichText::new("Starts from the default profile's actions, coloured from the app's icon.").small().weak());
                let picked = egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| self.running_app_list(ui)).inner;
                if let Some(path) = picked {
                    self.use_app(BrowseFor::NewProfile, path);
                    close = true;
                }
                if self.browse_button(ui, BrowseFor::NewProfile) {
                    close = true;
                }
            });
        if close {
            egui::Popup::close_all(ui.ctx());
        }
    }

    /// Apply an app chosen in a picker (`path` is the program's full path, or just its name).
    fn use_app(&mut self, what: BrowseFor, path: String) {
        let exe = win::exe_name(&path);
        match what {
            BrowseFor::NewProfile => {
                // Start from a copy of the default profile's keys, active only in that app.
                let base = exe.strip_suffix(".exe").or_else(|| exe.strip_suffix(".EXE")).unwrap_or(&exe).to_string();
                let mut name = base.clone();
                let mut n = 2;
                while self.cfg.profile(&name).is_some() {
                    name = format!("{base} {n}");
                    n += 1;
                }
                let mut p = self.cfg.profile(&self.cfg.default_profile).cloned().unwrap_or_else(|| Profile {
                    name: String::new(),
                    apps: vec![],
                    bindings: BTreeMap::new(),
                    interrupts: BTreeSet::new(),
                    stop_keys: BTreeMap::new(),
                    colors: None,
                });
                p.name = name;
                p.apps = vec![exe];
                // Fun: take the app icon's colours (keeps the default's if the icon is grey).
                if let Some(c) = win::icon_rgba(&path, 48).as_deref().and_then(theme::colors_from_icon) {
                    p.colors = Some(c);
                }
                self.cfg.profiles.push(p);
                self.sel_profile = self.cfg.profiles.len() - 1;
            }
            BrowseFor::AddTo(profile) => {
                let Some(i) = self.cfg.profiles.iter().position(|p| p.name == profile) else { return };
                let apps = &mut self.cfg.profiles[i].apps;
                if !apps.iter().any(|a| a.eq_ignore_ascii_case(&exe)) {
                    apps.push(exe);
                }
            }
        }
        self.sync_apps_text();
        self.dirty = true;
    }

    fn action_editor(&mut self, ui: &mut egui::Ui) {
        let key_name = self.cfg.keys[self.sel_key].name.clone();
        let profile_names: Vec<String> = self.cfg.profiles.iter().map(|p| p.name.clone()).collect();
        ui.heading(format!("{key_name} action"));
        let capturing = !matches!(self.capture, Capture::Off);
        let capturing_step = if let Capture::StepKey { idx } = self.capture { Some(idx) } else { None };
        // Normal keys that G keys send (iCUE-style F13 etc.): not allowed as step keys.
        let g_vks: Vec<(u16, String)> = self
            .cfg
            .keys
            .iter()
            .filter_map(|k| match k.trigger {
                Some(Trigger::Vk(v)) => Some((v, k.name.clone())),
                _ => None,
            })
            .collect();
        let record_delays = &mut self.record_delays;
        let mut start_capture = None;
        let mut stop_record = false;
        let mut cancel_capture = false;
        let mut changed = false;
        // A cursor pick only applies to the G key and profile it was started on.
        let picking: Option<(usize, Instant)> = match self.pick_pos {
            Some((p, k, i, at)) if p == self.sel_profile && k == self.sel_key => Some((i, at)),
            _ => None,
        };
        let (sel_profile, sel_key) = (self.sel_profile, self.sel_key);
        let mut pick_change: Option<Option<(usize, usize, usize, Instant)>> = None;
        let recording_steps: Option<Vec<Step>> = if let Capture::Record { steps, .. } = &self.capture { Some(steps.clone()) } else { None };
        // Other G keys and what they do now, for "Copy to".
        let copy_targets: Vec<(String, &'static str)> = {
            let b = &self.cfg.profiles[self.sel_profile].bindings;
            self.cfg
                .keys
                .iter()
                .filter(|k| k.name != key_name)
                .map(|k| (k.name.clone(), b.get(&k.name).map_or("None", Action::kind)))
                .collect()
        };
        let mut copy_to: Option<String> = None;
        let mut interrupts = self.cfg.profiles[self.sel_profile].interrupts.contains(&key_name);
        if ui
            .checkbox(&mut interrupts, "Stops other G keys")
            .on_hover_text("Pressing this key first stops the other G keys' running macros, held keys and toggle holds (in this profile)")
            .changed()
        {
            let set = &mut self.cfg.profiles[self.sel_profile].interrupts;
            if interrupts { set.insert(key_name.clone()); } else { set.remove(&key_name); }
            self.dirty = true;
        }
        {
            let stop_hover = "Optional. Physically pressing these keyboard keys stops this G key's running macro, held key or toggle hold.                               The keys still type as normal, and keys sent by a macro or remap never count.";
            let stop_keys = &mut self.cfg.profiles[self.sel_profile].stop_keys;
            let adding = matches!(self.capture, Capture::StopKey);
            let mut remove: Option<usize> = None;
            let mut stop_changed = false;
            ui.horizontal_wrapped(|ui| {
                ui.label("Stop keys:").on_hover_text(stop_hover);
                let s = stop_keys.get(&key_name);
                let list: Vec<u16> = s.map(|s| s.keys.clone()).unwrap_or_default();
                let joiner = if s.is_some_and(|s| s.all) { "+" } else { "or" };
                if list.is_empty() && !adding {
                    ui.label(egui::RichText::new("none").weak()).on_hover_text(stop_hover);
                }
                for (i, vk) in list.iter().enumerate() {
                    if i > 0 {
                        ui.label(egui::RichText::new(joiner).weak());
                    }
                    if ui
                        .add_enabled(!capturing, egui::Button::new(format!("{}  ×", keys::vk_name(*vk))))
                        .on_hover_text("Remove this stop key")
                        .clicked()
                    {
                        remove = Some(i);
                    }
                }
                if adding {
                    ui.label(egui::RichText::new("press a key...").strong());
                    if ui.button("Cancel").clicked() {
                        cancel_capture = true;
                    }
                } else if ui.add_enabled(!capturing, egui::Button::new("Add key")).on_hover_text("Press the key to add as a stop key").clicked() {
                    start_capture = Some(Capture::StopKey);
                }
            });
            if let Some(s) = stop_keys.get_mut(&key_name) {
                if s.keys.len() >= 2 {
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        stop_changed |= ui.radio_value(&mut s.all, false, "Any one of them (OR)").on_hover_text("Pressing any of these keys stops the action").changed();
                        stop_changed |= ui.radio_value(&mut s.all, true, "All together (AND)").on_hover_text("The action stops only when all these keys are held down at the same time").changed();
                    });
                }
            }
            if let Some(i) = remove {
                if let Some(s) = stop_keys.get_mut(&key_name) {
                    s.keys.remove(i);
                    if s.keys.is_empty() {
                        stop_keys.remove(&key_name);
                    }
                }
                stop_changed = true;
            }
            if stop_changed {
                self.dirty = true;
            }
        }
        let action = self.cfg.profiles[self.sel_profile].bindings.entry(key_name.clone()).or_default();

        ui.horizontal(|ui| {
            ui.label("Action:");
            let mut kind = action.kind();
            egui::ComboBox::from_id_salt("kind").selected_text(kind).show_ui(ui, |ui| {
                for k in Action::KINDS {
                    ui.selectable_value(&mut kind, k, k);
                }
            });
            if kind != action.kind() {
                *action = Action::from_kind(kind);
                changed = true;
            }
            let can_copy = *action != Action::None && !capturing;
            ui.add_space(12.0);
            ui.add_enabled_ui(can_copy, |ui| {
                egui::ComboBox::from_id_salt("copy_to")
                    .selected_text("Copy to...")
                    .show_ui(ui, |ui| {
                        for (name, kind) in &copy_targets {
                            let label = if *kind == "None" { name.clone() } else { format!("{name}  ({kind}, will ask)") };
                            if ui.selectable_label(false, label).clicked() {
                                copy_to = Some(name.clone());
                            }
                        }
                    })
                    .response
                    .on_hover_text("Copy this action to another G key in this profile");
            });
        });
        ui.add_space(6.0);

        match action {
            Action::None => {
                ui.label(egui::RichText::new("Choose an action to assign to this key.").weak());
            }
            Action::Remap { combo, toggle, delay_ms, release_after_ms } => {
                ui.horizontal(|ui| {
                    ui.label("Mode:");
                    changed |= ui.radio_value(toggle, false, "Hold").on_hover_text("Held down for as long as the G key is held").changed();
                    changed |= ui.radio_value(toggle, true, "Toggle hold").on_hover_text("Press G once to hold the key down, press again to release it").changed();
                });
                ui.label(if *toggle {
                    "Press the G key to latch this key down; press it again to release. Also released on profile change or pause."
                } else {
                    "Acts like this key or shortcut, held for as long as the G key is held."
                });
                ui.horizontal(|ui| {
                    changed |= ui.add(egui::TextEdit::singleline(combo).hint_text("e.g. Ctrl+Shift+Esc, F13, VolumeUp").desired_width(ui.available_width().clamp(120.0, 260.0) - 70.0)).changed();
                    if capturing {
                        ui.label("press the shortcut...");
                    } else if ui.button("Capture").clicked() {
                        start_capture = Some(Capture::Combo { downs: vec![], held: HashSet::new() });
                    }
                });
                if !combo.is_empty() {
                    if let Err(e) = keys::parse_combo(combo) {
                        ui.colored_label(theme::pal().error, e);
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label("Mouse:");
                    for mb in MouseButton::ALL {
                        let hover = "Remap to this mouse button. Ctrl, Shift, Alt or Win already in the box are kept (e.g. Ctrl+MouseLeft).";
                        if ui.button(mb.name()).on_hover_text(hover).clicked() {
                            // Keep any modifiers already typed; replace the rest with the button.
                            let mut vks: Vec<u16> = keys::parse_combo(combo).unwrap_or_default().into_iter().filter(|v| keys::is_modifier(*v)).collect();
                            vks.push(keys::mouse_button_vk(mb));
                            *combo = keys::combo_name(&vks);
                            changed = true;
                        }
                    }
                });
                ui.small("Media: PlayPause, NextTrack, PrevTrack, StopMedia, VolumeUp, VolumeDown, Mute");
                ui.small("Mouse: MouseLeft, MouseRight, MouseMiddle, MouseBack, MouseForward");
                ui.add_space(4.0);
                egui::Grid::new("remap_delays").num_columns(2).show(ui, |ui| {
                    ui.label("Delay before press:");
                    changed |= ui
                        .add(egui::DragValue::new(delay_ms).range(0..=60_000).speed(5).suffix(" ms"))
                        .on_hover_text("Wait this long after the G key goes down before pressing (0 = immediately)")
                        .changed();
                    ui.end_row();
                    if *toggle {
                        ui.label("Auto-release after:");
                        changed |= ui
                            .add(egui::DragValue::new(release_after_ms).range(0..=3_600_000).speed(10).suffix(" ms"))
                            .on_hover_text("Release the latched key automatically after this long (0 = stay down until G is pressed again)")
                            .changed();
                        ui.end_row();
                    }
                });
            }
            Action::Macro { steps, repeat, repeat_delay_ms } => {
                ui.horizontal(|ui| {
                    ui.label("Playback:");
                    changed |= ui.radio_value(repeat, Repeat::Once, "Once").changed();
                    changed |= ui.radio_value(repeat, Repeat::WhileHeld, "Repeat while held").changed();
                    changed |= ui.radio_value(repeat, Repeat::Toggle, "Toggle repeat").changed();
                });
                if *repeat != Repeat::Once {
                    ui.horizontal(|ui| {
                        ui.label("Delay between repeats:");
                        changed |= ui.add(egui::DragValue::new(repeat_delay_ms).range(0..=600_000).speed(5).suffix(" ms")).changed();
                    });
                }
                ui.horizontal_wrapped(|ui| {
                    if let Some(rec) = &recording_steps {
                        if theme::primary(ui, "Stop recording").clicked() {
                            stop_record = true;
                        }
                        let tail: Vec<String> = rec.iter().rev().take(6).rev().map(step_label).collect();
                        ui.label(format!("recording... {} events  {}", rec.len(), tail.join(", ")));
                    } else {
                        if theme::primary(ui, "Record").on_hover_text("Records keystrokes (replaces the current steps)").clicked() {
                            start_capture = Some(Capture::Record { steps: vec![], last: None, held: HashSet::new() });
                        }
                        ui.checkbox(record_delays, "Record delays");
                        if ui.button("Clear").clicked() {
                            steps.clear();
                            changed = true;
                        }
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("Add:");
                    for (label, s) in [
                        ("Tap", Step::Tap("Enter".into())),
                        ("Key down", Step::KeyDown(0)),
                        // Releases the most recent key still held down, if any.
                        ("Key up", Step::KeyUp(ikb::config::last_unreleased(steps).unwrap_or(0))),
                        ("Text", Step::Text(String::new())),
                        ("Delay (wait)", Step::Delay(50)),
                    ] {
                        if ui.button(label).clicked() {
                            steps.push(s);
                            changed = true;
                        }
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("Mouse:");
                    let (cx, cy) = keys::cursor_pos();
                    for (label, s) in [
                        ("Click", Step::Click(MouseButton::Left)),
                        ("Button down", Step::MouseDown(MouseButton::Left)),
                        // Releases the most recent button still held down, if any.
                        ("Button up", Step::MouseUp(ikb::config::last_unreleased_button(steps).unwrap_or(MouseButton::Left))),
                        ("Scroll", Step::Scroll { notches: -3, horizontal: false }),
                        ("Move cursor", Step::MoveCursor { x: cx, y: cy, relative: false, duration_ms: 300 }),
                    ] {
                        if ui.button(label).clicked() {
                            steps.push(s);
                            changed = true;
                        }
                    }
                });
                ui.separator();
                let mut op: Option<(usize, i32)> = None; // (index, -1 up / +1 down / 0 delete)
                let down_flags: Vec<bool> = steps.iter().map(|s| matches!(s, Step::KeyDown(_))).collect();
                ui.vertical(|ui| {
                    for (i, s) in steps.iter_mut().enumerate() {
                        let row = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
                        ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("x").on_hover_text("Delete this step").clicked() { op = Some((i, 0)); }
                            if ui.small_button("down").clicked() { op = Some((i, 1)); }
                            if ui.small_button("up").clicked() { op = Some((i, -1)); }
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.set_clip_rect(ui.clip_rect().intersect(ui.max_rect()));
                            ui.monospace(format!("{:>3}", i + 1));
                            let s_kind = match s { Step::Click(_) => 1, Step::MouseDown(_) => 2, _ => 3 };
                            match s {
                                Step::KeyDown(vk) | Step::KeyUp(vk) => {
                                    ui.label(if down_flags[i] { "Key down" } else { "Key up" });
                                    // 0 = no key yet. While the box has focus, what is typed is
                                    // kept as typed (so "Ctrl" can be typed letter by letter).
                                    let buf_id = ui.scope_id().with(("step_key_text", i));
                                    let shown = if *vk == 0 { String::new() } else { keys::vk_name(*vk) };
                                    let mut text = ui.data(|d| d.get_temp::<String>(buf_id)).unwrap_or(shown);
                                    let r = ui.add(egui::TextEdit::singleline(&mut text).hint_text("key").desired_width(ui.available_width().clamp(50.0, 110.0)));
                                    let mut problem = None;
                                    if r.has_focus() {
                                        let t = text.trim();
                                        let is_g_name = t.len() > 1
                                            && t[..1].eq_ignore_ascii_case("g")
                                            && t[1..].chars().all(|c| c.is_ascii_digit());
                                        if is_g_name {
                                            problem = Some(format!("{} can't be used here", t.to_ascii_uppercase()));
                                        } else if let Some(v) = keys::parse_key(t) {
                                            if let Some((_, g)) = g_vks.iter().find(|(gv, _)| *gv == v) {
                                                problem = Some(format!("that's {g}'s key"));
                                            } else if *vk != v {
                                                *vk = v;
                                                changed = true;
                                            }
                                        } else if t.is_empty() && *vk != 0 {
                                            *vk = 0;
                                            changed = true;
                                        }
                                        ui.data_mut(|d| d.insert_temp(buf_id, text));
                                    } else {
                                        ui.data_mut(|d| d.remove::<String>(buf_id));
                                    }
                                    if capturing_step == Some(i) {
                                        if ui.button("press a key (click to cancel)").clicked() {
                                            cancel_capture = true;
                                        }
                                    } else if ui
                                        .add_enabled(!capturing, egui::Button::new("Press"))
                                        .on_hover_text("Click, then press the key (Ctrl, Alt, Shift and others work too)")
                                        .clicked()
                                    {
                                        start_capture = Some(Capture::StepKey { idx: i });
                                    }
                                    if let Some(p) = problem {
                                        ui.colored_label(theme::pal().error, p);
                                    } else if *vk == 0 && !r.has_focus() && capturing_step != Some(i) {
                                        ui.colored_label(theme::pal().warning, egui::RichText::new("!").strong())
                                            .on_hover_text("No key set. Changes are not saved until every step has a key.");
                                    }
                                }
                                Step::Tap(c) => {
                                    ui.label("Tap");
                                    changed |= ui.add(egui::TextEdit::singleline(c).desired_width(ui.available_width().clamp(60.0, 160.0) - 20.0)).changed();
                                    if keys::parse_combo(c).is_err() {
                                        ui.colored_label(theme::pal().error, "?");
                                    }
                                }
                                Step::Text(t) => {
                                    ui.label("Text");
                                    changed |= ui.add(egui::TextEdit::singleline(t).desired_width(ui.available_width().clamp(60.0, 240.0))).changed();
                                }
                                Step::Delay(ms) => {
                                    ui.label("Wait");
                                    changed |= ui.add(egui::DragValue::new(ms).range(0..=60_000).suffix(" ms")).changed();
                                }
                                Step::Click(b) | Step::MouseDown(b) | Step::MouseUp(b) => {
                                    ui.label(match s_kind {
                                        1 => "Click",
                                        2 => "Button down",
                                        _ => "Button up",
                                    });
                                    egui::ComboBox::from_id_salt(("mouse_btn", i)).selected_text(b.name()).show_ui(ui, |ui| {
                                        for v in MouseButton::ALL {
                                            changed |= ui.selectable_value(b, v, v.name()).changed();
                                        }
                                    });
                                }
                                Step::Scroll { notches, horizontal } => {
                                    ui.label("Scroll");
                                    changed |= ui
                                        .add(egui::DragValue::new(notches).range(-100..=100).speed(0.1).suffix(" notches"))
                                        .on_hover_text(if *horizontal { "Positive = right, negative = left" } else { "Positive = up, negative = down" })
                                        .changed();
                                    changed |= ui.checkbox(horizontal, "sideways").changed();
                                }
                                Step::MoveCursor { x, y, relative, duration_ms } => {
                                    ui.label("Move");
                                    egui::ComboBox::from_id_salt(("move_kind", i))
                                        .selected_text(if *relative { "by" } else { "to" })
                                        .width(48.0)
                                        .show_ui(ui, |ui| {
                                            changed |= ui.selectable_value(relative, false, "to").on_hover_text("A screen position (pixels)").changed();
                                            changed |= ui.selectable_value(relative, true, "by").on_hover_text("An offset from where the cursor is (Windows pointer speed applies)").changed();
                                        });
                                    changed |= ui.add(egui::DragValue::new(x).prefix("x ")).changed();
                                    changed |= ui.add(egui::DragValue::new(y).prefix("y ")).changed();
                                    changed |= ui
                                        .add(egui::DragValue::new(duration_ms).range(0..=10_000).speed(5).prefix("over ").suffix(" ms"))
                                        .on_hover_text("Glide smoothly from where the cursor is, taking this long (0 = jump instantly)")
                                        .changed();
                                    if !*relative {
                                        match picking {
                                            Some((pi, at)) if pi == i => {
                                                let left = at.saturating_duration_since(Instant::now());
                                                if left.is_zero() {
                                                    (*x, *y) = keys::cursor_pos();
                                                    changed = true;
                                                    pick_change = Some(None);
                                                } else {
                                                    let (cx, cy) = keys::cursor_pos();
                                                    if ui.button(format!("{:.1} s... {cx}, {cy}", left.as_secs_f32())).on_hover_text("Click to cancel").clicked() {
                                                        pick_change = Some(None);
                                                    }
                                                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
                                                }
                                            }
                                            _ => {
                                                if ui
                                                    .add_enabled(picking.is_none(), egui::Button::new("Pick"))
                                                    .on_hover_text("Click, then put the cursor where it should go: the position is taken after 3 s")
                                                    .clicked()
                                                {
                                                    pick_change = Some(Some((sel_profile, sel_key, i, Instant::now() + std::time::Duration::from_secs(3))));
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            });
                        });
                    }
                    if steps.is_empty() {
                        ui.label("No steps yet. Record or add some.");
                    }
                });
                if let Some((i, d)) = op {
                    // Step numbers change: a key capture in progress would land on the wrong step.
                    if capturing_step.is_some() {
                        cancel_capture = true;
                    }
                    if picking.is_some() {
                        pick_change = Some(None);
                    }
                    match d {
                        0 => { steps.remove(i); }
                        -1 if i > 0 => steps.swap(i, i - 1),
                        1 if i + 1 < steps.len() => steps.swap(i, i + 1),
                        _ => {}
                    }
                    changed = true;
                }
            }
            Action::Text { text } => {
                ui.label("Types this text (any language/emoji; new lines press Enter).");
                changed |= ui.add(egui::TextEdit::multiline(text).desired_rows(6).desired_width(f32::INFINITY)).changed();
            }
            Action::Launch { path, args } => {
                egui::Grid::new("launch").num_columns(2).show(ui, |ui| {
                    ui.label("Program:");
                    changed |= ui.add(egui::TextEdit::singleline(path).hint_text(r"C:\Program Files\App\app.exe").desired_width((ui.available_width() - 90.0).clamp(150.0, 420.0))).changed();
                    ui.end_row();
                    ui.label("Arguments:");
                    changed |= ui.add(egui::TextEdit::singleline(args).desired_width((ui.available_width() - 90.0).clamp(150.0, 420.0))).changed();
                    ui.end_row();
                });
            }
            Action::Open { target } => {
                ui.label("Opens a website, file or folder with its default app.");
                changed |= ui.add(egui::TextEdit::singleline(target).hint_text("https://... or C:\\path").desired_width((ui.available_width() - 90.0).clamp(150.0, 420.0))).changed();
            }
            Action::SwitchProfile { name } => {
                egui::ComboBox::from_id_salt("target_profile").selected_text(name.as_str()).show_ui(ui, |ui| {
                    for n in &profile_names {
                        changed |= ui.selectable_value(name, n.clone(), n).changed();
                    }
                });
            }
            Action::NextProfile => {
                ui.label("Cycles through profiles in order.");
            }
        }

        // Test button for one-shot actions.
        ui.add_space(8.0);
        let action = action.clone();
        if !matches!(action, Action::None | Action::SwitchProfile { .. } | Action::NextProfile) {
            ui.separator();
            if theme::primary(ui, "Test in 3 s").on_hover_text("Runs the action after 3 seconds so you can focus another window").clicked() {
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(3));
                    let mut cfg = Config::default();
                    cfg.keys = vec![KeyDef { name: "T".into(), trigger: None }];
                    let mut b = BTreeMap::new();
                    let once = match action {
                        Action::Macro { steps, .. } => Action::Macro { steps, repeat: Repeat::Once, repeat_delay_ms: 0 },
                        a => a,
                    };
                    b.insert("T".into(), once);
                    cfg.profiles[0].bindings = b;
                    let mut e = ikb::engine::Engine::new(cfg);
                    e.on_key("T", true);
                    std::thread::sleep(Duration::from_millis(80));
                    e.on_key("T", false);
                    std::thread::sleep(Duration::from_secs(2));
                    // A toggle hold would otherwise stay latched after the test.
                    e.release_all();
                });
            }
        }

        if changed {
            self.dirty = true;
        }
        if let Some(to) = copy_to {
            self.request_copy(to);
        }
        match pick_change {
            Some(p) => self.pick_pos = p,
            // Picks started on another G key or profile are dropped once it is left.
            None if self.pick_pos.is_some() && picking.is_none() => self.pick_pos = None,
            None => {}
        }
        if cancel_capture {
            self.capture = Capture::Off;
        }
        if let Some(c) = start_capture {
            self.capture = c;
        }
        if stop_record {
            if let Capture::Record { mut steps, held, .. } = std::mem::replace(&mut self.capture, Capture::Off) {
                // Close any keys still held when recording stopped.
                for vk in held {
                    steps.push(Step::KeyUp(vk));
                }
                if let Some(Action::Macro { steps: s, .. }) = self.current_action_mut() {
                    *s = steps;
                }
                self.dirty = true;
            }
        }
    }
}
