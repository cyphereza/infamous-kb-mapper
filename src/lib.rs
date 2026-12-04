//! Infamous KB: lightweight Corsair G-key mapper for Windows.

pub mod config;
pub mod corsair;
pub mod engine;
pub mod keys;
pub mod win;

/// Append a line to %APPDATA%\infamous-kb\debug.log when the IKB_DEBUG env var is set.
pub fn debug_log(msg: &str) {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("IKB_DEBUG").is_some()) {
        return;
    }
    use std::io::Write;
    let path = config::config_dir().join("debug.log");
    let _ = std::fs::create_dir_all(config::config_dir());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        let _ = writeln!(f, "{t} {msg}");
    }
}
