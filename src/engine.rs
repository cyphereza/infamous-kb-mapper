//! Turns key presses into actions for the active profile.

use crate::config::{Action, Config, MouseButton, Repeat, Step, Trigger};
use crate::keys;
use std::collections::{HashMap, HashSet};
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

/// A macro playing on its own thread. At most one per G key.
pub struct MacroRun {
    /// Set to stop it: checked before every step and every 20 ms during waits.
    stop: AtomicBool,
    /// Set by the macro thread when it has finished (and released its keys).
    done: AtomicBool,
}

impl MacroRun {
    fn active(&self) -> bool {
        !self.done.load(Ordering::Relaxed) && !self.stop.load(Ordering::Relaxed)
    }
    fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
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
    /// The macro currently playing, per G key.
    running: HashMap<String, Arc<MacroRun>>,
    /// Stop keys physically held down right now (for "all together" stop keys).
    stop_down: HashSet<u16>,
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
            stop_down: HashSet::new(),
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

    /// Keyboard keys set as a stop key in any profile (the hook reports these).
    pub fn stop_vks(&self) -> Vec<u16> {
        self.config.profiles.iter().flat_map(|p| p.stop_keys.values().flat_map(|s| s.keys.iter().copied())).collect()
    }

    /// A stop key was physically pressed or released (injected keys never get here).
    /// On a new press, stop the G keys (in the active profile) whose stop keys are now
    /// satisfied: this key for "any", or every one of their keys held for "all".
    pub fn on_stop_key(&mut self, vk: u16, pressed: bool) {
        if !pressed {
            self.stop_down.remove(&vk);
            return;
        }
        if !self.stop_down.insert(vk) || self.paused {
            return; // auto-repeat of a key already held, or paused
        }
        let Some(p) = self.config.profile(self.active_profile()) else { return };
        let down = &self.stop_down;
        let keys: Vec<String> = p
            .stop_keys
            .iter()
            .filter(|(_, s)| s.keys.contains(&vk) && (!s.all || s.keys.iter().all(|k| down.contains(k))))
            .map(|(k, _)| k.clone())
            .collect();
        for k in keys {
            self.stop_key(&k);
        }
    }

    /// Stop one G key's macro, held key and latched toggle.
    fn stop_key(&mut self, key: &str) {
        if let Some(h) = self.held.remove(key) {
            h.release();
        }
        if let Some(h) = self.latched.remove(key) {
            h.release();
        }
        if let Some(m) = self.running.remove(key) {
            m.stop();
        }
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

    /// Release toggle-held keys and stop playing macros: they belong to the profile
    /// that started them (e.g. a game), not the app you just switched to.
    pub fn release_latched(&mut self) {
        for (_, h) in self.latched.drain() {
            h.release();
        }
        for (_, m) in self.running.drain() {
            m.stop();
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
            if self.repeat_of(key) == Some(Repeat::WhileHeld) {
                if let Some(m) = self.running.remove(key) {
                    m.stop();
                }
            }
            return;
        }
        if self.config.profile(self.active_profile()).is_some_and(|p| p.interrupts.contains(key)) {
            self.stop_others(key);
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
                // One instance per G key: pressing it while its macro is still playing
                // stops it right away (keys it holds are released) instead of starting
                // another copy. So spamming the key never queues up runs.
                if let Some(m) = self.running.remove(key) {
                    if m.active() {
                        m.stop();
                        return;
                    }
                }
                let run = Arc::new(MacroRun { stop: AtomicBool::new(false), done: AtomicBool::new(false) });
                self.running.insert(key.to_string(), run.clone());
                std::thread::Builder::new()
                    .stack_size(64 * 1024)
                    .spawn(move || {
                        run_macro(&steps, repeat, repeat_delay_ms, &run.stop);
                        run.done.store(true, Ordering::Relaxed);
                    })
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

    /// Stop every other G key's macro, held key and latched toggle (not `key`'s own).
    fn stop_others(&mut self, key: &str) {
        self.held.retain(|k, h| k == key || !h.release());
        self.latched.retain(|k, h| k == key || !h.release());
        self.running.retain(|k, m| {
            if k == key {
                return true;
            }
            m.stop();
            false
        });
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
        for (_, m) in self.running.drain() {
            m.stop();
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

/// Move the cursor smoothly (eased in and out) from where it is now, over `ms`.
/// Absolute moves end exactly on (x, y). Relative moves are sent as raw motion so games
/// see them; their steps add up to exactly (x, y) before Windows' pointer speed applies.
fn glide(x: i32, y: i32, relative: bool, ms: u32, stop: &AtomicBool) {
    const FRAME: Duration = Duration::from_millis(8);
    let start_pos = if relative { (0, 0) } else { keys::cursor_pos() };
    let (dx, dy) = if relative { (x, y) } else { (x - start_pos.0, y - start_pos.1) };
    if ms == 0 || (dx == 0 && dy == 0) {
        if relative { keys::move_by(x, y) } else { keys::move_to(x, y) }
        return;
    }
    let total = Duration::from_millis(ms as u64);
    let start = Instant::now();
    let mut sent = (0, 0); // offset from the start reached so far
    loop {
        let t = (start.elapsed().as_secs_f64() / total.as_secs_f64()).min(1.0);
        let e = t * t * (3.0 - 2.0 * t); // smoothstep: slow start and end
        let at = ((dx as f64 * e).round() as i32, (dy as f64 * e).round() as i32);
        if at != sent {
            if relative {
                keys::move_by(at.0 - sent.0, at.1 - sent.1);
            } else {
                keys::move_to(start_pos.0 + at.0, start_pos.1 + at.1);
            }
            sent = at;
        }
        if t >= 1.0 || stop.load(Ordering::Relaxed) {
            return;
        }
        std::thread::sleep(FRAME);
    }
}

pub fn run_macro(steps: &[Step], repeat: Repeat, repeat_delay_ms: u32, stop: &AtomicBool) {
    let mut down: Vec<u16> = Vec::new();
    let mut buttons: Vec<MouseButton> = Vec::new();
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
                Step::Click(b) => keys::click(*b),
                Step::MouseDown(b) => {
                    keys::mouse_down(*b);
                    buttons.push(*b);
                }
                Step::MouseUp(b) => {
                    keys::mouse_up(*b);
                    buttons.retain(|v| v != b);
                }
                Step::Scroll { notches, horizontal } => keys::scroll(*notches, *horizontal),
                Step::MoveCursor { x, y, relative, duration_ms } => glide(*x, *y, *relative, *duration_ms, stop),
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
    // Never leave keys or mouse buttons stuck down.
    for vk in down.into_iter().rev() {
        keys::key_up(vk);
    }
    for b in buttons.into_iter().rev() {
        keys::mouse_up(b);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{KeyDef, Profile, StopKeys};
    use std::collections::{BTreeMap, BTreeSet};

    /// Engine whose G1 plays a macro that only waits (sends no keys).
    fn engine(repeat: Repeat) -> Engine {
        let mut cfg = Config::default();
        cfg.keys = vec![KeyDef { name: "G1".into(), trigger: None }];
        let mut b = BTreeMap::new();
        b.insert("G1".to_string(), Action::Macro { steps: vec![Step::Delay(5000)], repeat, repeat_delay_ms: 0 });
        cfg.profiles = vec![Profile { name: "Default".into(), apps: vec![], bindings: b, interrupts: BTreeSet::new(), stop_keys: BTreeMap::new(), colors: None }];
        Engine::new(cfg)
    }

    /// G1 and G2 both play a waiting macro in toggle mode; `g2_interrupts` sets G2's checkbox.
    fn two_keys(g2_interrupts: bool) -> Engine {
        let mut e = engine(Repeat::Toggle);
        e.config.keys.push(KeyDef { name: "G2".into(), trigger: None });
        let p = &mut e.config.profiles[0];
        let m = p.bindings["G1"].clone();
        p.bindings.insert("G2".into(), m);
        if g2_interrupts {
            p.interrupts.insert("G2".into());
        }
        e
    }

    #[test]
    fn interrupting_key_stops_others() {
        for interrupts in [false, true] {
            let mut e = two_keys(interrupts);
            tap(&mut e);
            let g1 = e.running.get("G1").cloned().unwrap();
            e.on_key("G2", true);
            e.on_key("G2", false);
            let g2 = e.running.get("G2").cloned().expect("G2 still starts its own macro");
            if interrupts {
                assert!(finish_time(&g1) < Duration::from_millis(100), "G1 should stop");
                assert!(e.running.get("G1").is_none());
            } else {
                std::thread::sleep(Duration::from_millis(60));
                assert!(g1.active(), "G1 should keep running");
            }
            assert!(g2.active());
            e.release_all();
        }
    }

    fn tap(e: &mut Engine) {
        e.on_key("G1", true);
        e.on_key("G1", false);
    }

    /// Wait for the run to finish; returns how long that took.
    fn finish_time(run: &Arc<MacroRun>) -> Duration {
        let t = Instant::now();
        while !run.done.load(Ordering::Relaxed) {
            assert!(t.elapsed() < Duration::from_secs(2), "macro did not stop");
            std::thread::sleep(Duration::from_millis(2));
        }
        t.elapsed()
    }

    #[test]
    fn second_press_stops_immediately() {
        for repeat in [Repeat::Once, Repeat::Toggle] {
            let mut e = engine(repeat);
            tap(&mut e);
            let run = e.running.get("G1").cloned().expect("running");
            std::thread::sleep(Duration::from_millis(100));
            assert!(run.active());
            tap(&mut e); // toggle off / cancel
            assert!(e.running.get("G1").is_none(), "{repeat:?}: second press must not start another run");
            assert!(finish_time(&run) < Duration::from_millis(100), "{repeat:?}: stop was not immediate");
        }
    }

    #[test]
    fn spamming_never_queues() {
        let mut e = engine(Repeat::Toggle);
        let mut runs = Vec::new();
        for _ in 0..9 {
            tap(&mut e);
            if let Some(r) = e.running.get("G1") {
                runs.push(r.clone());
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        // 9 presses: on, off, on, ... on. Only the last run may still be playing.
        let active = runs.iter().filter(|r| r.active()).count();
        assert_eq!(active, 1);
        tap(&mut e);
        std::thread::sleep(Duration::from_millis(60));
        assert!(runs.iter().all(|r| r.done.load(Ordering::Relaxed)), "all runs finished after the last toggle off");
    }

    #[test]
    fn stop_key_stops_its_g_key() {
        let mut e = two_keys(false);
        e.config.profiles[0].stop_keys.insert("G1".into(), StopKeys { keys: vec![0x53, 0x41], all: false }); // S or A
        tap(&mut e);
        e.on_key("G2", true);
        e.on_key("G2", false);
        let g1 = e.running.get("G1").cloned().unwrap();
        let g2 = e.running.get("G2").cloned().unwrap();
        e.on_stop_key(0x57, true); // W: not a stop key
        std::thread::sleep(Duration::from_millis(40));
        assert!(g1.active());
        e.on_stop_key(0x41, true);
        assert!(finish_time(&g1) < Duration::from_millis(100), "G1 should stop");
        assert!(g2.active(), "G2 has no stop key");
        // G1 starts fresh on its next press (not treated as a toggle-off).
        tap(&mut e);
        assert!(e.running.get("G1").is_some_and(|r| r.active()));
        e.release_all();
    }

    #[test]
    fn all_together_stop_keys() {
        let mut e = engine(Repeat::Toggle);
        e.config.profiles[0].stop_keys.insert("G1".into(), StopKeys { keys: vec![0x53, 0x41], all: true }); // S and A
        tap(&mut e);
        let g1 = e.running.get("G1").cloned().unwrap();
        e.on_stop_key(0x53, true);
        e.on_stop_key(0x53, false);
        e.on_stop_key(0x41, true);
        std::thread::sleep(Duration::from_millis(40));
        assert!(g1.active(), "S then A one at a time must not stop it");
        e.on_stop_key(0x53, true); // A still held: now both are down
        assert!(finish_time(&g1) < Duration::from_millis(100), "S+A together should stop G1");
        // Still holding both: auto-repeat must not stop a fresh run.
        tap(&mut e);
        e.on_stop_key(0x53, true);
        e.on_stop_key(0x41, true);
        assert!(e.running.get("G1").is_some_and(|r| r.active()));
        e.release_all();
    }

    #[test]
    fn old_single_stop_key_still_loads() {
        let m: BTreeMap<String, StopKeys> = serde_json::from_str(r#"{"G1": 83, "G2": {"keys": [65, 68], "all": true}}"#).unwrap();
        assert_eq!(m["G1"], StopKeys { keys: vec![83], all: false });
        assert_eq!(m["G2"], StopKeys { keys: vec![65, 68], all: true });
    }

    #[test]
    fn profile_change_stops_macro() {
        let mut e = engine(Repeat::Toggle);
        tap(&mut e);
        let run = e.running.get("G1").cloned().unwrap();
        e.set_manual_profile(Some("Other".into()));
        assert!(finish_time(&run) < Duration::from_millis(100));
    }
}
