//! Turns key presses into actions for the active profile.

use crate::config::{Action, Config, Repeat, Step, Trigger};
use crate::keys;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PENDING: u8 = 0;
const DOWN: u8 = 1;
const DONE: u8 = 2;

/// A remapped key combo that is (or will be, after a delay) held down.
struct RemapHold {
    vks: Vec<u16>,
    state: Mutex<u8>,
}

impl RemapHold {
    fn new(vks: Vec<u16>) -> Arc<RemapHold> {
        Arc::new(RemapHold { vks, state: Mutex::new(PENDING) })
    }

    /// Press the keys unless the hold was already released/cancelled.
    fn press(&self) {
        let mut s = self.state.lock().unwrap();
        if *s == PENDING {
            keys::combo_down(&self.vks);
            *s = DOWN;
        }
    }

    /// Release (or cancel) the hold. Returns true if it was still active.
    fn release(&self) -> bool {
        let mut s = self.state.lock().unwrap();
        let active = *s != DONE;
        if *s == DOWN {
            keys::combo_up(&self.vks);
        }
        *s = DONE;
        active
    }

    /// Runs on its own thread for an active hold: auto-repeats the key like a physical key
    /// held down (Windows doesn't repeat injected keys), and auto-releases if asked.
    fn run(&self, auto_release_ms: u32) {
        let rk = keys::repeat_key(&self.vks);
        let (initial, interval) = keys::typematic();
        let start = Instant::now();
        let deadline = (auto_release_ms > 0).then(|| start + Duration::from_millis(auto_release_ms as u64));
        let mut next = start + initial;
        loop {
            std::thread::sleep(Duration::from_millis(5));
            let now = Instant::now();
            if deadline.is_some_and(|d| now >= d) {
                self.release();
                return;
            }
            let s = self.state.lock().unwrap();
            if *s != DOWN {
                return;
            }
            if let Some(vk) = rk {
                if now >= next {
                    keys::key_down(vk); // under the lock, so it can't follow the key-up
                    next += interval;
                    if next < now {
                        next = now + interval;
                    }
                }
            } else if deadline.is_none() {
                return; // nothing to repeat, nothing to time
            }
        }
    }

    /// Sleep up to `ms`, waking early if released. Returns false if it was released.
    fn wait(&self, ms: u32) -> bool {
        let mut left = ms;
        while left > 0 {
            if *self.state.lock().unwrap() == DONE {
                return false;
            }
            let d = left.min(20);
            std::thread::sleep(Duration::from_millis(d as u64));
            left -= d;
        }
        *self.state.lock().unwrap() != DONE
    }
}

pub struct Engine {
    pub config: Config,
    /// Profile chosen from the foreground app.
    app_profile: String,
    /// Profile chosen manually (by a profile action or the tray menu).
    manual_profile: Option<String>,
    triggers: HashMap<Trigger, String>,
    /// Remapped keys held while the G key is held, per G key.
    held: HashMap<String, Arc<RemapHold>>,
    /// Toggle-hold remaps currently latched down, per G key.
    latched: HashMap<String, Arc<RemapHold>>,
    /// Stop flags for repeating macros, per G key.
    running: HashMap<String, Arc<AtomicBool>>,
    pub paused: bool,
}

impl Engine {
    pub fn new(config: Config) -> Engine {
        let mut e = Engine {
            app_profile: config.default_profile.clone(),
            config,
            manual_profile: None,
            triggers: HashMap::new(),
            held: HashMap::new(),
            latched: HashMap::new(),
            running: HashMap::new(),
            paused: false,
        };
        e.reindex();
        e
    }

    pub fn set_config(&mut self, config: Config) {
        self.release_all();
        self.config = config;
        if let Some(m) = &self.manual_profile {
            if self.config.profile(m).is_none() {
                self.manual_profile = None;
            }
        }
        self.reindex();
    }

    fn reindex(&mut self) {
        self.triggers = self
            .config
            .keys
            .iter()
            .filter_map(|k| k.trigger.clone().map(|t| (t, k.name.clone())))
            .collect();
    }

    /// Virtual keys used as triggers (the hook swallows these).
    pub fn vk_triggers(&self) -> Vec<u16> {
        self.triggers.keys().filter_map(|t| if let Trigger::Vk(v) = t { Some(*v) } else { None }).collect()
    }

    pub fn active_profile(&self) -> &str {
        self.manual_profile.as_deref().unwrap_or(&self.app_profile)
    }

    pub fn set_manual_profile(&mut self, name: Option<String>) {
        let before = self.active_profile().to_string();
        self.manual_profile = name;
        self.after_profile_change(&before);
    }

    /// Latched keys belong to the profile that latched them: release them when it changes.
    fn after_profile_change(&mut self, before: &str) {
        if before != self.active_profile() {
            self.release_latched();
        }
    }

    pub fn release_latched(&mut self) {
        for (_, h) in self.latched.drain() {
            h.release();
        }
    }



    /// Called when the foreground app changes. Returns true if the active profile changed.
    pub fn on_foreground(&mut self, exe: &str) -> bool {
        let before = self.active_profile().to_string();
        let p = self.config.profile_for_exe(exe);
        // An app with its own profile overrides a manual choice.
        if p != self.config.default_profile {
            self.manual_profile = None;
        }
        self.app_profile = p;
        self.after_profile_change(&before);
        before != self.active_profile()
    }

    pub fn on_trigger(&mut self, t: &Trigger, pressed: bool) -> bool {
        match self.triggers.get(t).cloned() {
            Some(name) => {
                if !self.paused || !pressed {
                    self.on_key(&name, pressed);
                }
                true
            }
            None => false,
        }
    }

    pub fn on_key(&mut self, key: &str, pressed: bool) {
        if !pressed {
            if let Some(h) = self.held.remove(key) {
                h.release();
            }
            if let Some(flag) = self.running.get(key) {
                if self.repeat_of(key) == Some(Repeat::WhileHeld) {
                    flag.store(true, Ordering::Relaxed);
                    self.running.remove(key);
                }
            }
            return;
        }
        let action = self
            .config
            .profile(self.active_profile())
            .and_then(|p| p.bindings.get(key))
            .cloned()
            .unwrap_or_default();
        match action {
            Action::None => {}
            Action::Remap { combo, toggle, delay_ms, release_after_ms } => {
                if let Some(h) = self.latched.remove(key) {
                    // Second press of a toggle hold releases it (unless it already auto-released).
                    if h.release() {
                        return;
                    }
                }
                let Ok(vks) = keys::parse_combo(&combo) else { return };
                let h = RemapHold::new(vks);
                let auto_release = if toggle { release_after_ms } else { 0 };
                if delay_ms == 0 {
                    h.press(); // right away on this thread: lowest latency
                }
                let h2 = h.clone();
                std::thread::Builder::new()
                    .stack_size(64 * 1024)
                    .spawn(move || {
                        if delay_ms > 0 {
                            if !h2.wait(delay_ms) {
                                return;
                            }
                            h2.press();
                        }
                        h2.run(auto_release);
                    })
                    .ok();
                if toggle {
                    self.latched.insert(key.to_string(), h);
                } else {
                    self.held.insert(key.to_string(), h);
                }
            }
            Action::Macro { steps, repeat, repeat_delay_ms } => {
                if let Some(flag) = self.running.remove(key) {
                    // Second press of a toggle (or a re-press) stops the running macro.
                    flag.store(true, Ordering::Relaxed);
                    if repeat == Repeat::Toggle {
                        return;
                    }
                }
                let stop = Arc::new(AtomicBool::new(false));
                if repeat != Repeat::Once {
                    self.running.insert(key.to_string(), stop.clone());
                }
                std::thread::Builder::new()
                    .stack_size(64 * 1024)
                    .spawn(move || run_macro(&steps, repeat, repeat_delay_ms, &stop))
                    .ok();
            }
            Action::Text { text } => {
                std::thread::spawn(move || keys::type_text(&text));
            }
            Action::Launch { path, args } => {
                crate::win::shell_open(&path, &args);
            }
            Action::Open { target } => {
                crate::win::shell_open(&target, "");
            }
            Action::SwitchProfile { name } => {
                if self.config.profile(&name).is_some() {
                    self.set_manual_profile(Some(name));
                }
            }
            Action::NextProfile => {
                let names: Vec<&String> = self.config.profiles.iter().map(|p| &p.name).collect();
                if !names.is_empty() {
                    let i = names.iter().position(|n| *n == self.active_profile()).map_or(0, |i| (i + 1) % names.len());
                    let next = names[i].clone();
                    self.set_manual_profile(Some(next));
                }
            }
        }
    }

    fn repeat_of(&self, key: &str) -> Option<Repeat> {
        match self.config.profile(self.active_profile())?.bindings.get(key)? {
            Action::Macro { repeat, .. } => Some(*repeat),
            _ => None,
        }
    }

    pub fn release_all(&mut self) {
        self.release_latched();
        for (_, h) in self.held.drain() {
            h.release();
        }
        for (_, f) in self.running.drain() {
            f.store(true, Ordering::Relaxed);
        }
    }
}

/// Sleep in small slices so a stop request interrupts long delays.
fn sleep_stoppable(ms: u32, stop: &AtomicBool) {
    let mut left = ms;
    while left > 0 && !stop.load(Ordering::Relaxed) {
        let d = left.min(20);
        std::thread::sleep(Duration::from_millis(d as u64));
        left -= d;
    }
}

pub fn run_macro(steps: &[Step], repeat: Repeat, repeat_delay_ms: u32, stop: &AtomicBool) {
    let mut down: Vec<u16> = Vec::new();
    loop {
        for s in steps {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            match s {
                // 0 = key not filled in yet: skip.
                Step::KeyDown(0) | Step::KeyUp(0) => {}
                Step::KeyDown(vk) => {
                    keys::key_down(*vk);
                    down.push(*vk);
                }
                Step::KeyUp(vk) => {
                    keys::key_up(*vk);
                    down.retain(|v| v != vk);
                }
                Step::Tap(c) => {
                    if let Ok(v) = keys::parse_combo(c) {
                        keys::tap_combo(&v);
                    }
                }
                Step::Text(t) => keys::type_text(t),
                Step::Delay(ms) => sleep_stoppable(*ms, stop),
            }
        }
        if repeat == Repeat::Once || stop.load(Ordering::Relaxed) {
            break;
        }
        if repeat_delay_ms > 0 {
            sleep_stoppable(repeat_delay_ms, stop);
        } else if !steps.iter().any(|s| matches!(s, Step::Delay(d) if *d > 0)) {
            // A macro with no delays would spin; give the system a breather.
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    // Never leave keys stuck down.
    for vk in down.into_iter().rev() {
        keys::key_up(vk);
    }
}
