# infamous-kb-mapper: lightweight Corsair G-key mapper

An iCUE-style key mapper for Corsair keyboards (built and checked against the **K95 RGB Platinum XT**), written in Rust for minimal memory use.

> **Unofficial.** Not affiliated with, endorsed by or supported by Corsair. Corsair, iCUE and K95 are trademarks of Corsair Gaming, Inc., used here only to say which hardware and software this works with.

| Process | What it does | Memory (measured) |
|---|---|---|
| `infamous-kb.exe` | Tray background app: reads the keyboard, runs actions | ~2–3 MB private |
| `infamous-kb-editor.exe` | Settings window, only while open | ~135 MB (mostly the OpenGL driver), freed on close |

## Features
- **Works out of the box on the K95 RGB Platinum XT** (G1–G6 built in). Other boards: **one-time G-key setup**: press G1–G6 in order; the app records each key's Corsair HID signal (or a normal key such as F13–F24 if iCUE sends one).
- **Actions**: remap to a key or shortcut — **Hold** (held while the G key is held) or **Toggle hold** (both auto-repeat at your Windows key-repeat rate, like a real key; toggle latches the key down, again to release; also released on profile change, pause or exit), **macros** (record, or edit by hand; play once, repeat while held, or toggle repeat; one run per G key: pressing it again while its macro plays stops it at once and releases held keys, and switching profile stops it too), type text, launch a program, open a URL, file or folder, switch profile, or go to the next profile.
- **Delays**: *Delay (wait)* steps inside macros; *delay between repeats* for repeating macros; *delay before press* for remaps; *auto-release after* for toggle holds.
- **Safe editing**: G-key actions are off while the Settings window is in front or capturing a key, so pressing G1 there never types its macro into a field or a recording. Use *Test in 3 s* to try an action.
- **Profiles**: the default profile is global (every app). For different keys in one app, select the default in the **Profiles** tab and pick the app under *Make a profile for an app...* (or *Browse...* for its .exe if it isn't open). This creates a profile with a copy of the default keys, used only while that app is in front. Click **Edit G-key actions** to change its bindings. Profiles can also be picked from the tray menu (*Profile → name*, or back to *Automatic*) or with a G key (*Switch profile* / *Next profile*).
- Works **alongside iCUE** (reads the shared HID interface) or **without iCUE** (optional software mode).
- Start with Windows, pause from the tray, live key indicators in the editor.

## Build
```powershell
cargo build --release
```
Binaries land in `target\release\`. Keep both `.exe`s in the same folder.

## Use
1. Run `infamous-kb.exe`; a tray icon appears. Click it to open settings.
2. In **G-key actions**, click **Set up G keys** and press G1, G2 … G6 once each, in order (one-time).
3. Pick an action for each key. Changes save and apply automatically, and are also saved when you close the window.

### With iCUE running
By default **iCUE has priority**: while `iCUE.exe` is running, all Infamous KB mappings are off and trigger keys pass through untouched. They come back on within about 2 s of iCUE exiting. The tray tooltip shows "off while iCUE runs". Learning and editing in the settings window still work.

To use both together, open the **Settings** tab and untick **Turn off while iCUE runs**. Then clear the G-key actions in iCUE so they don't fire twice, or set G1–G6 in iCUE to send F13–F18 and learn those keys here (*Swallow trigger keys* stops apps from seeing them).

### Without iCUE
In the **Settings** tab, tick **Software mode when iCUE is closed**. This sends the Corsair "Bragi" software-mode command (`08 01 03 00 02`) every 2 s and restores hardware mode (`… 01`) on exit. A 20-second check asks you to type `ok` with the keyboard. If you don't, it reverts automatically, so you can't get locked out.

## Command line
- `IKB_CONFIG_DIR=<folder>` uses a different settings folder; that copy runs separately from your normal one (handy for testing or a portable setup).
- `infamous-kb.exe --quit` closes the running instance cleanly (releases held keys, restores hardware mode, closes the settings window after saving).
- Set the environment variable `IKB_DEBUG=1` before starting it to log mapped-key events (other keys are never logged) to `%APPDATA%\infamous-kb\debug.log`.

## Files
- Config: `%APPDATA%\infamous-kb\config.json` (if it's unreadable it's kept as `config.json.broken`)
- `src/corsair.rs`: HID discovery, report diffing, software mode
- `src/engine.rs`: profiles and action execution
- `src/keys.rs`: key names, combo parsing, SendInput
- `src/main.rs`: tray daemon. `src/editor.rs`: settings UI (egui)
- `assets/icon.ico`: app icon, embedded into both exes by `build.rs`. Regenerate it with `python tools/make_icon.py` (no dependencies).

## Limits
- Windows 10/11 only (key sending, keyboard hook, tray, app detection and autostart use the Windows API).
- Software mode is implemented for Bragi-protocol boards (usage page `0xFF42`: K95 Platinum XT, K100, …). Older boards (`0xFFC2`) work only while iCUE is running, or through the F13–F24 route.
- Lighting is not controlled.

## License
MIT. See [LICENSE](LICENSE).
