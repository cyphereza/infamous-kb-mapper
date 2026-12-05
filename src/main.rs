//! Infamous KB background process: tray icon + keyboard listener + action engine.
//! No window is ever shown, so it stays at a few MB of RAM.

#![windows_subsystem = "windows"]

use ikb::config::{Config, Trigger};
use ikb::corsair::{self, HidChange};
use ikb::engine::Engine;
use ikb::win::{self, wide};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

enum Event {
    Hid(HidChange),
    Vk(u16, bool),
    /// A key set as a stop key was physically pressed or released.
    StopKey(u16, bool),
    Foreground(String),
    Reload(Config),
    /// One of the pause flags changed; the engine re-reads them.
    PauseChanged,
    ManualProfile(Option<String>),
    Quit,
}

const MSG_TRAY: u32 = WM_APP + 1;
const MSG_STATUS: u32 = WM_APP + 2; // engine thread -> UI: profile changed
const ID_SETTINGS: usize = 1;
const ID_PAUSE: usize = 2;
const ID_RELOAD: usize = 3;
const ID_EXIT: usize = 4;
const ID_AUTO: usize = 10;
const ID_PROFILE_BASE: usize = 100;
const TIMER_ICUE: usize = 1;

/// 256-bit set of VKs used as triggers; read by the keyboard hook without locking.
static VK_TRIGGERS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// 256-bit set of VKs used as stop keys (in any profile); reported, never swallowed.
static VK_STOPS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Paused from the tray menu.
static USER_PAUSED: AtomicBool = AtomicBool::new(false);
/// Paused while the settings window is capturing keys (learning, recording, Press).
static LEARN_PAUSED: AtomicBool = AtomicBool::new(false);
/// Paused while the settings window is the window in front, so G keys don't type into it.
static EDITOR_FRONT: AtomicBool = AtomicBool::new(false);
/// Paused because iCUE is running (and the user gave iCUE priority).
static ICUE_PAUSED: AtomicBool = AtomicBool::new(false);
static PAUSE_WHEN_ICUE: AtomicBool = AtomicBool::new(true);

fn is_paused() -> bool {
    USER_PAUSED.load(Ordering::Relaxed)
        || LEARN_PAUSED.load(Ordering::Relaxed)
        || EDITOR_FRONT.load(Ordering::Relaxed)
        || ICUE_PAUSED.load(Ordering::Relaxed)
}
static SUPPRESS: AtomicBool = AtomicBool::new(true);
static HWND_MAIN: AtomicIsize = AtomicIsize::new(0);

struct Shared {
    tx: Sender<Event>,
    hid: Arc<corsair::Controller>,
    profiles: Mutex<(Vec<String>, String, bool)>, // (names, active, manual)
}
static SHARED: OnceLock<Shared> = OnceLock::new();

fn shared() -> &'static Shared {
    SHARED.get().unwrap()
}

fn set_vk_bits(set: &[AtomicU64; 4], vks: &[u16]) {
    let mut bits = [0u64; 4];
    for &v in vks {
        let v = (v & 0xFF) as usize;
        bits[v / 64] |= 1 << (v % 64);
    }
    for (a, b) in set.iter().zip(bits) {
        a.store(b, Ordering::Relaxed);
    }
}

fn has_vk(set: &[AtomicU64; 4], vk: u16) -> bool {
    let v = (vk & 0xFF) as usize;
    set[v / 64].load(Ordering::Relaxed) & (1 << (v % 64)) != 0
}

fn main() {
    // `infamous-kb.exe --quit` closes the running instance cleanly (releases held keys,
    // restores hardware mode).
    if std::env::args().any(|a| a == "--quit") {
        win::notify_daemon(WM_CLOSE, 0);
        return;
    }
    // Single instance.
    unsafe {
        CreateMutexW(std::ptr::null(), 0, wide(&format!("Local\\InfamousKbDaemon{}", ikb::config::instance_suffix())).as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            win::notify_daemon(win::MSG_RELOAD, 0);
            return;
        }
    }

    let config = Config::load();
    if !ikb::config::config_path().exists() {
        let _ = config.save();
    }
    let (tx, rx) = channel::<Event>();

    let hid_tx = tx.clone();
    let hid = corsair::start(Arc::new(move |c| hid_tx.send(Event::Hid(c)).is_ok()), config.software_mode);
    SHARED
        .set(Shared { tx: tx.clone(), hid: hid.clone(), profiles: Mutex::new((vec![], String::new(), false)) })
        .ok();

    // Engine thread owns all mapping state.
    std::thread::Builder::new()
        .name("engine".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let mut engine = Engine::new(config);
            let publish = |e: &Engine, manual: bool| {
                set_vk_bits(&VK_TRIGGERS, &e.vk_triggers());
                set_vk_bits(&VK_STOPS, &e.stop_vks());
                SUPPRESS.store(e.config.suppress_vk_triggers, Ordering::Relaxed);
                PAUSE_WHEN_ICUE.store(e.config.pause_when_icue, Ordering::Relaxed);
                let names = e.config.profiles.iter().map(|p| p.name.clone()).collect();
                *shared().profiles.lock().unwrap() = (names, e.active_profile().to_string(), manual);
                let h = HWND_MAIN.load(Ordering::Relaxed);
                if h != 0 {
                    unsafe { PostMessageW(h as HWND, MSG_STATUS, 0, 0) };
                }
            };
            let mut manual = false;
            publish(&engine, manual);
            if let Some(exe) = win::foreground_exe() {
                engine.on_foreground(&exe);
                publish(&engine, manual);
            }
            for ev in rx {
                match &ev {
                    Event::Vk(v, p) => ikb::debug_log(&format!("vk {v:#x} {p}")),
                    Event::Foreground(e) => ikb::debug_log(&format!("fg {e}")),
                    Event::Quit => ikb::debug_log("engine: quit"),
                    _ => {}
                }
                match ev {
                    Event::Hid(c) => {
                        // Only mapped keys are logged; other keys are never recorded.
                        if engine.on_trigger(&c.trigger, c.pressed) {
                            ikb::debug_log(&format!("hid {:?} {}", c.trigger, c.pressed));
                        }
                    }
                    Event::Vk(vk, p) => {
                        engine.on_trigger(&Trigger::Vk(vk), p);
                    }
                    Event::StopKey(vk, p) => engine.on_stop_key(vk, p),
                    Event::Foreground(exe) => {
                        if engine.on_foreground(&exe) {
                            manual = false;
                            publish(&engine, manual);
                        }
                    }
                    Event::Reload(c) => {
                        shared().hid.want_software.store(c.software_mode, Ordering::Relaxed);
                        engine.set_config(c);
                        publish(&engine, manual);
                    }
                    Event::PauseChanged => {
                        let p = is_paused();
                        ikb::debug_log(&format!("paused {p} (icue {})", ICUE_PAUSED.load(Ordering::Relaxed)));
                        if p && !engine.paused {
                            engine.release_all();
                        }
                        engine.paused = p;
                    }
                    Event::ManualProfile(p) => {
                        manual = p.is_some();
                        engine.set_manual_profile(p);
                        if !manual {
                            if let Some(exe) = win::foreground_exe() {
                                engine.on_foreground(&exe);
                            }
                        }
                        publish(&engine, manual);
                    }
                    Event::Quit => {
                        engine.release_all();
                        ikb::debug_log("engine: released all");
                        break;
                    }
                }
                // Profile actions may have switched profile.
                let cur = shared().profiles.lock().unwrap().1.clone();
                if cur != engine.active_profile() {
                    manual = true;
                    publish(&engine, manual);
                }
            }
        })
        .unwrap();

    unsafe { run_ui() };
    ikb::debug_log("ui loop ended");
    // Exiting the app closes the settings window too (it saves first).
    win::close_editor();

    let _ = tx.send(Event::Quit);
    hid.stop.store(true, Ordering::Relaxed);
    // Give the HID manager a moment to put the keyboard back in hardware mode.
    std::thread::sleep(std::time::Duration::from_millis(700));
    ikb::debug_log("main returning");
}

unsafe fn run_ui() {
    let hinst = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null());
    let class = wide(&win::daemon_class());
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinst,
        lpszClassName: class.as_ptr(),
        ..std::mem::zeroed()
    };
    RegisterClassW(&wc);
    // Untitled tool window: never shown, not in Alt-Tab, and not findable by the editor's title.
    let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, class.as_ptr(), wide("").as_ptr(), WS_POPUP, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null());
    HWND_MAIN.store(hwnd as isize, Ordering::Relaxed);
    ikb::debug_log(&format!("window {hwnd:?} err {}", GetLastError()));

    let mut nid = tray_data(hwnd);
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = MSG_TRAY;
    nid.hIcon = app_icon();
    set_tip(&mut nid, "Infamous KB");
    Shell_NotifyIconW(NIM_ADD, &nid);

    // Check every second whether iCUE started or stopped.
    SetTimer(hwnd, TIMER_ICUE, 1000, None);
    check_icue(hwnd);

    let hook = win::install_hook(Box::new(|k| {
        // Stop keys are reported even while paused, so the engine always knows which are
        // held (for "all together"); it ignores the presses while paused.
        if has_vk(&VK_STOPS, k.vk) {
            let _ = shared().tx.send(Event::StopKey(k.vk, k.pressed));
        }
        if is_paused() {
            return false;
        }
        if !has_vk(&VK_TRIGGERS, k.vk) {
            return false;
        }
        let _ = shared().tx.send(Event::Vk(k.vk, k.pressed));
        SUPPRESS.load(Ordering::Relaxed)
    }));
    let fg_hook: HWINEVENTHOOK = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, std::ptr::null_mut(), Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT);
    // Started from the settings window's Start button: it's already in front.
    on_foreground(std::ptr::null_mut(), 0, GetForegroundWindow(), 0, 0, 0, 0);

    let mut msg: MSG = std::mem::zeroed();
    while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    windows_sys::Win32::UI::Accessibility::UnhookWinEvent(fg_hook);
    win::uninstall_hook(hook);
    Shell_NotifyIconW(NIM_DELETE, &tray_data(hwnd));
}

/// The embedded app icon (resource id 1) at the tray's small-icon size.
unsafe fn app_icon() -> HICON {
    let hinst = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null());
    let (w, h) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
    let icon = LoadImageW(hinst, 1 as _, IMAGE_ICON, w, h, LR_DEFAULTCOLOR);
    if icon.is_null() {
        LoadIconW(std::ptr::null_mut(), IDI_APPLICATION)
    } else {
        icon as HICON
    }
}

unsafe fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid
}

fn set_tip(nid: &mut NOTIFYICONDATAW, tip: &str) {
    let w: Vec<u16> = tip.encode_utf16().take(nid.szTip.len() - 1).collect();
    nid.szTip[..w.len()].copy_from_slice(&w);
    nid.szTip[w.len()] = 0;
}

unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32) {
    // Runs on the UI thread. Settings window in front: G-key actions off.
    let editor = !hwnd.is_null() && hwnd == win::find_editor_window();
    set_flag(&EDITOR_FRONT, editor, HWND_MAIN.load(Ordering::Relaxed) as HWND);
    if let Some(exe) = win::window_exe(hwnd) {
        let _ = shared().tx.send(Event::Foreground(exe));
    }
}

fn open_editor() {
    if let Ok(exe) = std::env::current_exe() {
        let editor = exe.with_file_name("infamous-kb-editor.exe");
        win::shell_open(&editor.to_string_lossy(), "");
    }
}

unsafe fn show_menu(hwnd: HWND) {
    let menu = CreatePopupMenu();
    let sub = CreatePopupMenu();
    let (names, active, manual) = shared().profiles.lock().unwrap().clone();
    AppendMenuW(sub, MF_STRING | if manual { 0 } else { MF_CHECKED }, ID_AUTO, wide("Automatic (by app)").as_ptr());
    AppendMenuW(sub, MF_SEPARATOR, 0, std::ptr::null());
    for (i, n) in names.iter().enumerate() {
        let flags = MF_STRING | if manual && *n == active { MF_CHECKED } else { 0 };
        AppendMenuW(sub, flags, ID_PROFILE_BASE + i, wide(n).as_ptr());
    }
    let st = shared().hid.status.lock().unwrap();
    let dev = if st.keyboards.is_empty() {
        "No Corsair keyboard found".to_string()
    } else {
        st.keyboards.iter().map(|k| k.name.clone()).collect::<Vec<_>>().join(", ")
    };
    let mode = if ICUE_PAUSED.load(Ordering::Relaxed) {
        "iCUE running: mappings off (iCUE has priority)"
    } else if st.icue_running {
        "iCUE running (shared)"
    } else if st.software_mode_active {
        "Software mode"
    } else {
        "Hardware mode"
    };
    drop(st);
    AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, wide(&dev).as_ptr());
    AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, wide(&format!("{mode} — profile: {active}")).as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
    AppendMenuW(menu, MF_STRING | MF_DEFAULT, ID_SETTINGS, wide("Settings…").as_ptr());
    AppendMenuW(menu, MF_POPUP, sub as usize, wide("Profile").as_ptr());
    let paused = USER_PAUSED.load(Ordering::Relaxed);
    AppendMenuW(menu, MF_STRING | if paused { MF_CHECKED } else { 0 }, ID_PAUSE, wide("Pause mappings").as_ptr());
    AppendMenuW(menu, MF_STRING, ID_RELOAD, wide("Reload config").as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
    AppendMenuW(menu, MF_STRING, ID_EXIT, wide("Exit").as_ptr());
    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, std::ptr::null()) as usize;
    DestroyMenu(menu);
    match cmd {
        ID_SETTINGS => open_editor(),
        ID_PAUSE => set_flag(&USER_PAUSED, !paused, hwnd),
        ID_RELOAD => {
            let _ = shared().tx.send(Event::Reload(Config::load()));
        }
        ID_EXIT => PostQuitMessage(0),
        ID_AUTO => {
            let _ = shared().tx.send(Event::ManualProfile(None));
        }
        c if c >= ID_PROFILE_BASE && c - ID_PROFILE_BASE < names.len() => {
            let _ = shared().tx.send(Event::ManualProfile(Some(names[c - ID_PROFILE_BASE].clone())));
        }
        _ => {}
    }
}

fn set_flag(flag: &AtomicBool, on: bool, hwnd: HWND) {
    if flag.swap(on, Ordering::Relaxed) != on {
        let _ = shared().tx.send(Event::PauseChanged);
        unsafe { update_tip(hwnd) };
    }
}

/// Turn mappings off while iCUE is running (if enabled), back on when it exits.
fn check_icue(hwnd: HWND) {
    let icue = shared().hid.status.lock().unwrap().icue_running;
    set_flag(&ICUE_PAUSED, icue && PAUSE_WHEN_ICUE.load(Ordering::Relaxed), hwnd);
}

unsafe fn update_tip(hwnd: HWND) {
    let active = shared().profiles.lock().unwrap().1.clone();
    let tip = if ICUE_PAUSED.load(Ordering::Relaxed) {
        "Infamous KB — off while iCUE runs".to_string()
    } else if LEARN_PAUSED.load(Ordering::Relaxed) || EDITOR_FRONT.load(Ordering::Relaxed) {
        "Infamous KB — off while Settings is in front".to_string()
    } else if USER_PAUSED.load(Ordering::Relaxed) {
        format!("Infamous KB — paused ({active})")
    } else {
        format!("Infamous KB — {active}")
    };
    let mut nid = tray_data(hwnd);
    nid.uFlags = NIF_TIP;
    set_tip(&mut nid, &tip);
    Shell_NotifyIconW(NIM_MODIFY, &nid);
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        MSG_TRAY => {
            match lparam as u32 {
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
                WM_LBUTTONUP => open_editor(),
                _ => {}
            }
            0
        }
        MSG_STATUS => {
            // Config may have changed the iCUE setting.
            check_icue(hwnd);
            update_tip(hwnd);
            0
        }
        WM_TIMER if wparam == TIMER_ICUE => {
            check_icue(hwnd);
            // Settings window gone without un-pausing (e.g. it crashed): resume.
            let editor = win::find_editor_window();
            if LEARN_PAUSED.load(Ordering::Relaxed) && editor.is_null() {
                set_flag(&LEARN_PAUSED, false, hwnd);
            }
            // Foreground events can be missed or misleading (a window restored without
            // getting focus): re-check what is really in front.
            let fg = GetForegroundWindow();
            set_flag(&EDITOR_FRONT, !fg.is_null() && fg == editor, hwnd);
            0
        }
        m if m == win::MSG_RELOAD => {
            let _ = shared().tx.send(Event::Reload(Config::load()));
            0
        }
        m if m == win::MSG_PAUSE => {
            set_flag(&LEARN_PAUSED, wparam != 0, hwnd);
            0
        }
        WM_WINDOWPOSCHANGING => {
            // Refuse to ever become visible, whoever asks.
            let wp = &mut *(lparam as *mut WINDOWPOS);
            wp.flags &= !SWP_SHOWWINDOW;
            0
        }
        WM_ENDSESSION | WM_CLOSE => {
            PostQuitMessage(0);
            0
        }
        _ => {
            // Explorer restarted: re-add the tray icon.
            static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();
            let tc = *TASKBAR_CREATED.get_or_init(|| RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()));
            if msg == tc {
                let mut nid = tray_data(hwnd);
                nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
                nid.uCallbackMessage = MSG_TRAY;
                nid.hIcon = app_icon();
                set_tip(&mut nid, "Infamous KB");
                Shell_NotifyIconW(NIM_ADD, &nid);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}
