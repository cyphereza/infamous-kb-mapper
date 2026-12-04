//! Small Win32 helpers: processes, foreground app, shell launching, autostart, keyboard hook.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

pub fn process_running(exe: &str) -> bool {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = false;
        let mut ok = Process32FirstW(snap, &mut e);
        while ok != 0 {
            if from_wide(&e.szExeFile).eq_ignore_ascii_case(exe) {
                found = true;
                break;
            }
            ok = Process32NextW(snap, &mut e);
        }
        CloseHandle(snap);
        found
    }
}

/// Executable file name (e.g. "chrome.exe") of the process owning a window.
pub fn window_exe(hwnd: HWND) -> Option<String> {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return None;
        }
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        if ok == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        full.rsplit('\\').next().map(str::to_string)
    }
}

pub fn foreground_exe() -> Option<String> {
    window_exe(unsafe { GetForegroundWindow() })
}

/// ShellExecute "open" a file, folder, URL or program.
pub fn shell_open(target: &str, args: &str) -> bool {
    let (t, a, verb) = (wide(target), wide(args), wide("open"));
    let r = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            t.as_ptr(),
            if args.is_empty() { std::ptr::null() } else { a.as_ptr() },
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    r as isize > 32
}

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_NAME: &str = "InfamousKB";

pub fn autostart_enabled() -> bool {
    unsafe {
        let mut key: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), 0, KEY_READ, &mut key) != 0 {
            return false;
        }
        let r = RegQueryValueExW(key, wide(RUN_NAME).as_ptr(), std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        RegCloseKey(key);
        r == 0
    }
}

pub fn set_autostart(on: bool, exe: &std::path::Path) -> bool {
    unsafe {
        let mut key: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), 0, KEY_SET_VALUE, &mut key) != 0 {
            return false;
        }
        let r = if on {
            let v = wide(&format!("\"{}\"", exe.display()));
            RegSetValueExW(key, wide(RUN_NAME).as_ptr(), 0, REG_SZ, v.as_ptr() as *const u8, (v.len() * 2) as u32)
        } else {
            RegDeleteValueW(key, wide(RUN_NAME).as_ptr())
        };
        RegCloseKey(key);
        r == 0
    }
}

// ---------- Low-level keyboard hook ----------

#[derive(Clone, Copy, Debug)]
pub struct HookKey {
    pub vk: u16,
    pub pressed: bool,
    pub time: u32,
}

/// Called on the hook thread for every real (non-injected) key event; returns true to swallow it.
/// Must be fast: Windows drops hooks that take too long.
pub type HookFn = Box<dyn Fn(HookKey) -> bool + Send>;

static HOOK: OnceLock<Mutex<Option<HookFn>>> = OnceLock::new();
static HOOK_ON: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn ll_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && HOOK_ON.load(Ordering::Relaxed) {
        let k = &*(lparam as *const KBDLLHOOKSTRUCT);
        if k.dwExtraInfo != crate::keys::INJECT_TAG {
            let pressed = matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            if let Some(m) = HOOK.get() {
                if let Ok(g) = m.try_lock() {
                    if let Some(f) = g.as_ref() {
                        if f(HookKey { vk: k.vkCode as u16, pressed, time: k.time }) {
                            return 1;
                        }
                    }
                }
            }
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}

/// Install a low-level keyboard hook on the current thread (which must pump messages).
pub fn install_hook(f: HookFn) -> HHOOK {
    *HOOK.get_or_init(|| Mutex::new(None)).lock().unwrap() = Some(f);
    HOOK_ON.store(true, Ordering::Relaxed);
    unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_proc), GetModuleHandleW(std::ptr::null()), 0) }
}

pub fn uninstall_hook(h: HHOOK) {
    HOOK_ON.store(false, Ordering::Relaxed);
    if !h.is_null() {
        unsafe { UnhookWindowsHookEx(h) };
    }
}

/// Run a message loop on a new thread with a keyboard hook (used by the editor).
/// Returns the thread id; stop it with `stop_thread`.
pub fn spawn_hook_thread(tx: Sender<HookKey>) -> u32 {
    let (tid_tx, tid_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || unsafe {
        let _ = tid_tx.send(GetCurrentThreadId());
        let h = install_hook(Box::new(move |k| {
            let _ = tx.send(k);
            false
        }));
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            DispatchMessageW(&msg);
        }
        uninstall_hook(h);
    });
    tid_rx.recv().unwrap_or(0)
}

pub fn stop_thread(tid: u32) {
    unsafe { PostThreadMessageW(tid, WM_QUIT, 0, 0) };
}

/// Window class name of the daemon's hidden window (the editor uses it to send messages).
pub const DAEMON_CLASS: &str = "InfamousKbDaemon";

/// Class name of this instance's daemon window (separate per IKB_CONFIG_DIR).
pub fn daemon_class() -> String {
    format!("{DAEMON_CLASS}{}", crate::config::instance_suffix())
}
/// Reload config from disk.
pub const MSG_RELOAD: u32 = WM_APP + 10;
/// wparam 1 = pause actions (editor is learning keys), 0 = resume.
pub const MSG_PAUSE: u32 = WM_APP + 11;

/// Executable names of apps that currently have a visible main window, sorted.
pub fn running_apps() -> Vec<String> {
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> windows_sys::core::BOOL {
        let v = &mut *(lp as *mut Vec<String>);
        if IsWindowVisible(h) != 0 && GetWindow(h, GW_OWNER).is_null() && GetWindowTextLengthW(h) > 0 {
            if let Some(exe) = window_exe(h) {
                let lower = exe.to_ascii_lowercase();
                let skip = lower.starts_with("infamous-kb") || lower == "textinputhost.exe" || lower == "applicationframehost.exe";
                if !skip && !v.iter().any(|e| e.eq_ignore_ascii_case(&exe)) {
                    v.push(exe);
                }
            }
        }
        1
    }
    let mut v: Vec<String> = Vec::new();
    unsafe { EnumWindows(Some(each), &mut v as *mut Vec<String> as LPARAM) };
    v.sort_by_key(|s| s.to_ascii_lowercase());
    v
}

/// Standard "Open" dialog filtered to programs; returns the chosen file's name (e.g. "Code.exe").
/// Blocks until closed, so call it off the UI thread. `owner` is an HWND as isize (0 = none).
pub fn browse_exe(owner: isize) -> Option<String> {
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    let filter: Vec<u16> = "Programs (*.exe)\0*.exe\0All files\0*.*\0\0".encode_utf16().collect();
    let title = wide("Choose the app's program file");
    let mut file = [0u16; 1024];
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner as HWND;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = file.as_mut_ptr();
    ofn.nMaxFile = file.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY;
    if unsafe { GetOpenFileNameW(&mut ofn) } == 0 {
        return None;
    }
    let full = from_wide(&file);
    full.rsplit('\\').next().filter(|s| !s.is_empty()).map(str::to_string)
}

/// Title of this instance's settings window (a copy using IKB_CONFIG_DIR gets its own).
pub fn editor_title() -> String {
    let s = crate::config::instance_suffix();
    if s.is_empty() { "Infamous KB".into() } else { format!("Infamous KB [test{s}]") }
}

/// Ask this instance's settings window to close (it saves unsaved changes first).
pub fn close_editor() {
    let h = find_editor_window();
    if !h.is_null() {
        unsafe { PostMessageW(h, WM_CLOSE, 0, 0) };
    }
}

/// The settings window of another running editor: a visible top-level "Infamous KB"
/// window that is not the background app's hidden window.
pub fn find_editor_window() -> HWND {
    struct Find(HWND, String);
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> windows_sys::core::BOOL {
        let f = &mut *(lp as *mut Find);
        let mut title = [0u16; 64];
        let mut class = [0u16; 64];
        let n = GetWindowTextW(h, title.as_mut_ptr(), title.len() as i32);
        GetClassNameW(h, class.as_mut_ptr(), class.len() as i32);
        if String::from_utf16_lossy(&title[..n.max(0) as usize]) == f.1 && !from_wide(&class).starts_with(DAEMON_CLASS) {
            f.0 = h;
            return 0;
        }
        1
    }
    let mut f = Find(std::ptr::null_mut(), editor_title());
    unsafe { EnumWindows(Some(each), &mut f as *mut Find as LPARAM) };
    f.0
}

pub fn daemon_window() -> HWND {
    unsafe { FindWindowW(wide(&daemon_class()).as_ptr(), std::ptr::null()) }
}

pub fn notify_daemon(msg: u32, wparam: usize) -> bool {
    let h = daemon_window();
    if h.is_null() {
        return false;
    }
    unsafe { PostMessageW(h, msg, wparam, 0) != 0 }
}
