//! Corsair keyboard access over raw HID.
//!
//! Corsair keyboards report every key (G keys included) as a bitfield on a vendor-defined
//! HID interface (usage page 0xFF42 on "Bragi" boards like the K95 Platinum XT / K100,
//! 0xFFC2 on older boards). Windows lets several processes read that interface at once,
//! so this works next to iCUE. Without iCUE the keyboard must be told to enter software
//! mode before the G keys report anything; the Bragi command for that is
//! `08 01 03 00 02` (hardware mode is `08 01 03 00 01`), and it is re-sent every couple of
//! seconds as a keepalive.
//!
//! Keys are identified by (product id, interface, 2-byte report header, bit index), which
//! the editor learns by watching which bit flips when the user presses a key.

use crate::config::Trigger;
use hidapi::{HidApi, HidDevice};
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const CORSAIR_VID: u16 = 0x1B1C;
const BRAGI_PAGE: u16 = 0xFF42;

#[derive(Clone, Debug)]
pub struct HidChange {
    pub trigger: Trigger,
    pub pressed: bool,
}

#[derive(Clone, Debug)]
pub struct KeyboardInfo {
    pub pid: u16,
    pub name: String,
    pub bragi: bool,
}

#[derive(Default)]
pub struct Status {
    pub keyboards: Vec<KeyboardInfo>,
    pub software_mode_active: bool,
    pub icue_running: bool,
}

pub struct Controller {
    /// User wants software mode (only applied while iCUE is not running).
    pub want_software: AtomicBool,
    pub status: Mutex<Status>,
    pub stop: AtomicBool,
    /// The settings window sets this: it leaves mode commands to the background app
    /// whenever that is running, so only one process ever talks to the keyboard.
    pub defer_to_daemon: AtomicBool,
}

/// Product ids of Corsair devices that expose a keyboard collection.
/// Used so we never talk to fan hubs, mice, etc.
fn keyboard_pids(api: &HidApi) -> HashSet<u16> {
    api.device_list()
        .filter(|d| d.vendor_id() == CORSAIR_VID && d.usage_page() == 0x01 && d.usage() == 0x06)
        .map(|d| d.product_id())
        .collect()
}

/// Receives key changes on HID reader threads; return false to stop that reader.
pub type Sink = Arc<dyn Fn(HidChange) -> bool + Send + Sync>;

/// Start background HID threads. Key changes are passed to `sink`.
pub fn start(tx: Sink, want_software: bool) -> Arc<Controller> {
    let ctl = Arc::new(Controller {
        want_software: AtomicBool::new(want_software),
        status: Mutex::new(Status::default()),
        stop: AtomicBool::new(false),
        defer_to_daemon: AtomicBool::new(false),
    });
    let c = ctl.clone();
    std::thread::Builder::new()
        .name("hid-manager".into())
        .stack_size(256 * 1024)
        .spawn(move || manager(c, tx))
        .unwrap();
    ctl
}

fn manager(ctl: Arc<Controller>, tx: Sink) {
    let open_paths: Arc<Mutex<HashSet<CString>>> = Arc::default();
    #[allow(deprecated)]
    let mut api = match HidApi::new_without_enumerate() {
        Ok(a) => a,
        Err(_) => return,
    };
    let mut sw_applied = false;
    // Which keyboard command interfaces software mode was applied to (re-apply on replug).
    let mut applied_to: Vec<CString> = Vec::new();
    let mut tick = 0u32;
    while !ctl.stop.load(Ordering::Relaxed) {
        if tick % 4 == 0 {
            let _ = api.reset_devices();
            let _ = api.add_devices(CORSAIR_VID, 0);
            let kb = keyboard_pids(&api);
            let mut boards: HashMap<u16, KeyboardInfo> = HashMap::new();
            for d in api.device_list() {
                if !kb.contains(&d.product_id()) || d.usage_page() < 0xFF00 {
                    continue;
                }
                let is_command_iface = d.usage_page() == BRAGI_PAGE && d.usage() == 0x01;
                let e = boards.entry(d.product_id()).or_insert_with(|| KeyboardInfo {
                    pid: d.product_id(),
                    name: d.product_string().unwrap_or("Corsair keyboard").to_string(),
                    bragi: false,
                });
                e.bragi |= d.usage_page() == BRAGI_PAGE;
                let path = d.path().to_owned();
                let mut open = open_paths.lock().unwrap();
                // The Bragi command interface only carries replies to commands, not keys.
                if is_command_iface || open.contains(&path) {
                    continue;
                }
                if let Ok(dev) = d.open_device(&api) {
                    open.insert(path.clone());
                    let (tx, paths, ctl2) = (tx.clone(), open_paths.clone(), ctl.clone());
                    let (pid, iface) = (d.product_id(), d.interface_number());
                    std::thread::Builder::new()
                        .name("hid-reader".into())
                        .stack_size(128 * 1024)
                        .spawn(move || {
                            reader(dev, pid, iface, &tx, &ctl2);
                            paths.lock().unwrap().remove(&path);
                        })
                        .unwrap();
                }
            }
            let icue = crate::win::process_running("iCUE.exe");
            let mut st = ctl.status.lock().unwrap();
            st.keyboards = boards.into_values().collect();
            st.icue_running = icue;
        }

        // Software mode, never while iCUE owns the keyboard. The mode command is sent only
        // when needed (start, replug, iCUE closing): re-sending it makes the keyboard re-enter
        // software mode and stall key reports. In between, a harmless status query keeps
        // the connection alive.
        if tick % 4 == 0 {
            let icue = ctl.status.lock().unwrap().icue_running;
            let deferred = ctl.defer_to_daemon.load(Ordering::Relaxed) && !crate::win::daemon_window().is_null();
            let want = ctl.want_software.load(Ordering::Relaxed) && !icue && !deferred;
            if want {
                let targets = command_paths(&api);
                if !sw_applied || targets != applied_to {
                    if set_mode(&api, true) {
                        sw_applied = true;
                        applied_to = targets;
                    }
                } else {
                    bragi_send(&api, &[0x08, 0x02, 0x03, 0x00]); // GET mode: keepalive only
                }
            } else if sw_applied {
                // Hand back to hardware mode, unless iCUE or the background app now owns it.
                if !icue && !deferred {
                    set_mode(&api, false);
                }
                sw_applied = false;
                applied_to.clear();
            }
            ctl.status.lock().unwrap().software_mode_active = sw_applied || (deferred && ctl.want_software.load(Ordering::Relaxed) && !icue);
        }
        tick = tick.wrapping_add(1);
        std::thread::sleep(Duration::from_millis(500));
    }
    let deferred = ctl.defer_to_daemon.load(Ordering::Relaxed) && !crate::win::daemon_window().is_null();
    if sw_applied && !deferred && !crate::win::process_running("iCUE.exe") {
        set_mode(&api, false);
    }
}

/// Bragi command interfaces of connected Corsair keyboards (usage page 0xFF42, usage 1).
fn command_paths(api: &HidApi) -> Vec<CString> {
    let kb = keyboard_pids(api);
    let mut v: Vec<CString> = api
        .device_list()
        .filter(|d| kb.contains(&d.product_id()) && d.usage_page() == BRAGI_PAGE && d.usage() == 0x01)
        .map(|d| d.path().to_owned())
        .collect();
    v.sort();
    v
}

/// Send one Bragi packet to every keyboard's command interface. True if any accepted it.
fn bragi_send(api: &HidApi, payload: &[u8]) -> bool {
    let kb = keyboard_pids(api);
    let mut ok = false;
    for d in api.device_list() {
        if !kb.contains(&d.product_id()) || d.usage_page() != BRAGI_PAGE || d.usage() != 0x01 {
            continue;
        }
        if let Ok(dev) = d.open_device(api) {
            let mut pkt = [0u8; 65]; // report id 0 + 64-byte Bragi packet
            pkt[1..1 + payload.len()].copy_from_slice(payload);
            ok |= dev.write(&pkt).is_ok();
        }
    }
    ok
}

/// Bragi "set mode": software (G keys report) or hardware.
fn set_mode(api: &HidApi, software: bool) -> bool {
    bragi_send(api, &[0x08, 0x01, 0x03, 0x00, if software { 0x02 } else { 0x01 }])
}

fn reader(dev: HidDevice, pid: u16, iface: i32, tx: &Sink, ctl: &Controller) {
    let mut prev: HashMap<[u8; 2], Vec<u8>> = HashMap::new();
    let mut buf = [0u8; 1100];
    while !ctl.stop.load(Ordering::Relaxed) {
        let n = match dev.read_timeout(&mut buf, 1000) {
            Ok(n) => n,
            Err(_) => return, // unplugged
        };
        if n < 3 {
            continue;
        }
        let header = [buf[0], buf[1]];
        let data = &buf[2..n];
        let old = prev.entry(header).or_insert_with(|| vec![0; data.len()]);
        if old.len() != data.len() {
            *old = vec![0; data.len()];
        }
        for (i, (o, nw)) in old.iter().zip(data).enumerate() {
            let diff = o ^ nw;
            if diff == 0 {
                continue;
            }
            for b in 0..8 {
                if diff & (1 << b) != 0 {
                    let change = HidChange {
                        trigger: Trigger::Hid { pid, iface, header, bit: (i * 8 + b) as u32 },
                        pressed: nw & (1 << b) != 0,
                    };
                    if !tx(change) {
                        return;
                    }
                }
            }
        }
        old.copy_from_slice(data);
    }
}
