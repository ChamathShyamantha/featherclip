//! The tray icon, the global hotkeys and the message loop. Everything the
//! user can ask for arrives here as a `Command`, whether it came from a
//! hotkey, the tray menu, the app window or the overlay widget.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{self, Shared};
use crate::config::{parse_hotkey, Config};
use crate::library::{self, fmt_length};
use crate::log;
use crate::overlay;
use crate::ui::{self, Page};
use crate::util::{data_dir, mb, memory_usage, wide};

const WM_TRAY: u32 = WM_APP + 1;
const WM_NOTE: u32 = WM_APP + 2;
const WM_STARTED: u32 = WM_APP + 3;
const HOTKEY_CLIP: i32 = 1;
const HOTKEY_RECORD: i32 = 2;
// Menu items. Other programs can post these to the "FeatherclipTray"
// window as WM_COMMAND to drive the app.
const CMD_CLIP: usize = 100;
const CMD_RECORD: usize = 101;
const CMD_FOLDER: usize = 102;
const CMD_LOG: usize = 104;
const CMD_QUIT: usize = 105;
pub const CMD_OPEN: usize = 106;
const CMD_REPLAY: usize = 107;
const CMD_WIDGET: usize = 108;
const TIMER_TRIM: usize = 1;
const MOD_NOREPEAT: u32 = 0x4000;

/// Something the user asked for.
pub enum Command {
    /// Save the last N seconds, or the whole replay buffer.
    SaveClip(Option<u32>),
    ToggleRecording,
    OpenWindow,
    /// Switch instant replay on or off, straight away.
    SetReplay(bool),
    /// Show or hide the floating widget, straight away.
    SetWidget(bool),
    /// Take new settings into use without interrupting capture.
    ApplyLive(Config),
    /// Save new settings and start the app again with them.
    Restart(Config),
    Quit,
}

struct Tray {
    shared: Arc<Shared>,
    icon_idle: isize,
    icon_recording: isize,
    /// The icon for the app window, at the size Windows uses for taskbar
    /// buttons and Alt+Tab.
    icon_window: isize,
    taskbar_created: u32,
}

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static NOTES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
static TRAY: OnceLock<Tray> = OnceLock::new();
static HINTED: AtomicBool = AtomicBool::new(false);
/// A recording is waiting for capture to wake up, and how that went.
static STARTING: AtomicBool = AtomicBool::new(false);
static STARTED: Mutex<Option<Result<(), String>>> = Mutex::new(None);

fn window() -> Option<HWND> {
    match WINDOW.load(Ordering::Relaxed) {
        0 => None,
        handle => Some(HWND(handle as *mut _)),
    }
}

/// Shows a notification from any thread (or just logs it when there is no tray).
pub fn post_note(title: &str, text: &str) {
    log!("{title}: {text}");
    if let Some(hwnd) = window() {
        NOTES.lock().unwrap().push((title.to_string(), text.to_string()));
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_NOTE, WPARAM(0), LPARAM(0));
        }
    }
}

/// The app's icon for its window: the large one for the taskbar button and
/// Alt+Tab, the small one for everything else.
pub fn app_icon(large: bool) -> isize {
    TRAY.get().map(|t| if large { t.icon_window } else { t.icon_idle }).unwrap_or(0)
}

/// The feather, from the icon the exe carries (see build.rs), `size` pixels
/// square. 0 when this build carries none, as the unit tests do.
fn feather_icon(size: i32) -> isize {
    unsafe {
        let module: HINSTANCE = GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
        LoadImageW(Some(module), PCWSTR(1 as *const u16), IMAGE_ICON, size, size, LR_DEFAULTCOLOR).map(|icon| icon.0 as isize).unwrap_or(0)
    }
}

/// A 32x32 round icon drawn in code: the red one that says "recording",
/// and a stand-in for the feather where the exe carries no icon.
fn make_icon(recording: bool) -> isize {
    const N: usize = 32;
    // Colours are B, G, R.
    let (disc, dot, ring) = if recording {
        ([0x30u8, 0x30, 0xE8], [0xFFu8, 0xFF, 0xFF], [0xFFu8, 0xFF, 0xFF])
    } else {
        ([0x33u8, 0x2A, 0x24], [0x50u8, 0x50, 0xF0], [0xE0u8, 0xDC, 0xD8])
    };
    let mut res = Vec::with_capacity(40 + N * N * 4 + N * 4);
    res.extend_from_slice(&40u32.to_le_bytes());
    res.extend_from_slice(&(N as i32).to_le_bytes());
    res.extend_from_slice(&(N as i32 * 2).to_le_bytes());
    res.extend_from_slice(&1u16.to_le_bytes());
    res.extend_from_slice(&32u16.to_le_bytes());
    res.extend_from_slice(&[0u8; 24]);
    let mix = |a: [u8; 3], b: [u8; 3], t: f32| -> [u8; 3] {
        let f = |i: usize| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t).round() as u8;
        [f(0), f(1), f(2)]
    };
    for y in (0..N).rev() {
        for x in 0..N {
            let (dx, dy) = (x as f32 + 0.5 - 16.0, y as f32 + 0.5 - 16.0);
            let d = (dx * dx + dy * dy).sqrt();
            let cover = |r: f32| (r - d + 0.5).clamp(0.0, 1.0);
            let colour = mix(mix(ring, disc, cover(13.0)), dot, cover(6.5));
            res.extend_from_slice(&[colour[0], colour[1], colour[2], (cover(15.5) * 255.0) as u8]);
        }
    }
    res.extend_from_slice(&[0u8; N * 4]);
    unsafe { CreateIconFromResourceEx(&res, true, 0x0003_0000, N as i32, N as i32, LR_DEFAULTCOLOR).map(|i| i.0 as isize).unwrap_or(0) }
}

fn copy_text(dst: &mut [u16], text: &str) {
    let mut n = 0;
    for unit in text.encode_utf16().take(dst.len() - 1) {
        dst[n] = unit;
        n += 1;
    }
    dst[n] = 0;
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
}

/// Adds or refreshes the tray icon to match the recording state.
unsafe fn show_icon(hwnd: HWND, tray: &Tray, add: bool) {
    let recording = app::is_recording(&tray.shared);
    let live = tray.shared.settings();
    let mut data = icon_data(hwnd);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = WM_TRAY;
    data.hIcon = HICON((if recording { tray.icon_recording } else { tray.icon_idle }) as *mut _);
    let tip = if recording {
        format!("Featherclip - recording ({} to stop)", live.hotkey_record)
    } else if !live.replay {
        format!("Featherclip - instant replay is off, {} records", live.hotkey_record)
    } else {
        format!("Featherclip - {} saves the last {}", live.hotkey_clip, fmt_length(tray.shared.cfg.clip_seconds as f64))
    };
    copy_text(&mut data.szTip, &tip);
    if !Shell_NotifyIconW(if add { NIM_ADD } else { NIM_MODIFY }, &data).as_bool() && add {
        log!("the tray icon could not be added; the hotkeys still work");
    }
}

unsafe fn balloon(hwnd: HWND, title: &str, text: &str) {
    let mut data = icon_data(hwnd);
    data.uFlags = NIF_INFO;
    copy_text(&mut data.szInfoTitle, title);
    copy_text(&mut data.szInfo, text);
    data.dwInfoFlags = NIIF_NOSOUND | NIIF_RESPECT_QUIET_TIME;
    let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
}

fn sentence(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Tells the user how something went: in the overlay widget and the app
/// window when they are on screen, as a Windows notification when not.
unsafe fn announce(hwnd: HWND, tray: &Tray, ok: bool, title: &str, detail: &str, short: &str) {
    log!("{title}: {}", detail.replace('\n', " | "));
    let live = tray.shared.settings();
    if live.sound {
        let _ = MessageBeep(if ok { MB_OK } else { MB_ICONERROR });
    }
    let on_screen = overlay::is_shown() || ui::is_open();
    overlay::toast(ok, short);
    ui::saved(ok, short);
    trim_soon();
    if !on_screen && (live.notify || !ok) {
        balloon(hwnd, title, detail);
    }
}

fn describe(saved: &app::Saved) -> String {
    let name = saved.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    format!("{:.0} s, {:.1} MB\n{}", saved.seconds, mb(saved.bytes as usize), name)
}

unsafe fn save_clip(hwnd: HWND, tray: &Tray, seconds: Option<u32>) {
    match app::save_clip(&tray.shared, seconds) {
        Ok(saved) => announce(hwnd, tray, true, "Clip saved", &describe(&saved), &ui::saved_text(&saved, false)),
        Err(e) => announce(hwnd, tray, false, "Could not save clip", &e, &sentence(&e)),
    }
}

unsafe fn toggle_recording(hwnd: HWND, tray: &Tray) {
    if STARTING.load(Ordering::Relaxed) {
        // One is already on its way.
        return;
    }
    if app::is_recording(&tray.shared) {
        match app::stop_recording(&tray.shared) {
            Ok(saved) => announce(hwnd, tray, true, "Recording saved", &describe(&saved), &ui::saved_text(&saved, true)),
            Err(e) => announce(hwnd, tray, false, "Recording failed", &e, &sentence(&e)),
        }
    } else if tray.shared.video_params.lock().unwrap().is_some() {
        recording_started(hwnd, tray, app::start_recording(&tray.shared).map(|_| ()));
    } else {
        // Capture is asleep (instant replay is off) and takes a moment to
        // wake. Wait for it on another thread so nothing on screen freezes.
        STARTING.store(true, Ordering::Relaxed);
        let shared = tray.shared.clone();
        let waiting = std::thread::Builder::new().name("start".into()).spawn(move || {
            let result = app::start_recording(&shared).map(|_| ());
            *STARTED.lock().unwrap() = Some(result);
            if let Some(hwnd) = window() {
                let _ = PostMessageW(Some(hwnd), WM_STARTED, WPARAM(0), LPARAM(0));
            }
        });
        if waiting.is_err() {
            STARTING.store(false, Ordering::Relaxed);
            recording_started(hwnd, tray, Err("could not start the recording".into()));
        }
    }
    show_icon(hwnd, tray, false);
    overlay::refresh();
    ui::refresh();
}

unsafe fn recording_started(hwnd: HWND, tray: &Tray, result: Result<(), String>) {
    match result {
        Ok(()) => {
            let stop = format!("Press {} to stop.", tray.shared.settings().hotkey_record);
            announce(hwnd, tray, true, "Recording started", &stop, "Recording started");
        }
        Err(e) => announce(hwnd, tray, false, "Could not start recording", &e, &sentence(&e)),
    }
}

/// Writes one changed setting to the settings file, leaving the rest as
/// they are. Used by the switches that act straight away.
unsafe fn save_setting(tray: &Tray, change: impl FnOnce(&mut Config)) -> bool {
    let mut live = tray.shared.live.write().unwrap();
    change(&mut live);
    match live.save() {
        Ok(()) => true,
        Err(e) => {
            log!("could not write the settings file: {e}");
            false
        }
    }
}

unsafe fn set_replay(hwnd: HWND, tray: &Tray, on: bool) {
    let written = save_setting(tray, |live| live.replay = on);
    tray.shared.set_replay(on);
    log!("instant replay switched {}", if on { "on" } else { "off" });
    show_icon(hwnd, tray, false);
    overlay::refresh();
    ui::quick_setting(|draft| draft.replay = on);
    let text = match (written, on) {
        (false, _) => "The settings file could not be written",
        (true, true) => "Instant replay is on",
        (true, false) => "Instant replay is off. Nothing is captured until you record",
    };
    ui::note(written, text);
    // Whatever the buffer and the encoder held goes back to Windows.
    trim_soon();
}

unsafe fn set_widget(tray: &Tray, on: bool) {
    let written = save_setting(tray, |live| live.overlay = on);
    if on {
        overlay::show(&tray.shared);
    } else {
        overlay::hide();
    }
    ui::quick_setting(|draft| draft.overlay = on);
    let text = match (written, on) {
        (false, _) => "The settings file could not be written",
        (true, true) => "The floating widget is showing",
        (true, false) => "The floating widget is hidden",
    };
    ui::note(written, text);
}

/// Registers both hotkeys; returns the ones Windows refused.
unsafe fn register_hotkeys(hwnd: HWND, live: &Config) -> Vec<String> {
    let mut failed = Vec::new();
    for (id, combo) in [(HOTKEY_CLIP, &live.hotkey_clip), (HOTKEY_RECORD, &live.hotkey_record)] {
        let registered = match parse_hotkey(combo) {
            Some((mods, vk)) => RegisterHotKey(Some(hwnd), id, HOT_KEY_MODIFIERS(mods | MOD_NOREPEAT), vk).is_ok(),
            None => false,
        };
        if !registered {
            failed.push(combo.clone());
        }
    }
    failed
}

unsafe fn unregister_hotkeys(hwnd: HWND) {
    let _ = UnregisterHotKey(Some(hwnd), HOTKEY_CLIP);
    let _ = UnregisterHotKey(Some(hwnd), HOTKEY_RECORD);
}

unsafe fn apply_live(hwnd: HWND, tray: &Tray, new: Config) {
    unregister_hotkeys(hwnd);
    *tray.shared.live.write().unwrap() = new.clone();
    tray.shared.set_replay(new.replay);
    let written = new.save();
    let failed = register_hotkeys(hwnd, &new);
    if new.overlay {
        overlay::show(&tray.shared);
    } else {
        overlay::hide();
    }
    show_icon(hwnd, tray, false);
    overlay::refresh();
    ui::settings_applied();
    if let Err(e) = written {
        log!("could not write the settings file: {e}");
        ui::note(false, "The settings file could not be written");
    } else if !failed.is_empty() {
        log!("hotkey problem: {} could not be registered", failed.join(" and "));
        ui::note(false, &format!("{} is taken by another program", failed.join(" and ")));
    } else {
        ui::note(true, "Settings saved");
    }
}

unsafe fn restart(hwnd: HWND, new: Config) {
    if let Err(e) = new.save() {
        log!("could not write the settings file: {e}");
        ui::note(false, "The settings file could not be written");
        return;
    }
    let started = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(["--restart", "--page", "settings"]).spawn());
    match started {
        Ok(_) => {
            log!("restarting to apply new settings");
            let _ = DestroyWindow(hwnd);
        }
        Err(e) => {
            log!("could not restart: {e}");
            ui::note(false, "Saved. Quit and reopen Featherclip to apply");
        }
    }
}

/// Carries out a command. Call on the main thread only.
pub fn command(command: Command) {
    let (Some(hwnd), Some(tray)) = (window(), TRAY.get()) else { return };
    unsafe {
        match command {
            Command::SaveClip(seconds) => save_clip(hwnd, tray, seconds),
            Command::ToggleRecording => toggle_recording(hwnd, tray),
            Command::OpenWindow => ui::open(&tray.shared, None),
            Command::SetReplay(on) => set_replay(hwnd, tray, on),
            Command::SetWidget(on) => set_widget(tray, on),
            Command::ApplyLive(new) => apply_live(hwnd, tray, new),
            Command::Restart(new) => restart(hwnd, new),
            Command::Quit => {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

/// Hands memory that was only needed for a moment back to Windows, a few
/// seconds from now. Saving a clip and anything that goes through the
/// Windows shell (the Recycle Bin, the folder picker) leave a lot behind.
pub fn trim_soon() {
    if let Some(hwnd) = window() {
        unsafe {
            SetTimer(Some(hwnd), TIMER_TRIM, 5000, None);
        }
    }
}

/// Called when the app window has closed: hand the memory it used back.
pub fn window_closed() {
    let (Some(hwnd), Some(tray)) = (window(), TRAY.get()) else { return };
    unsafe {
        SetTimer(Some(hwnd), TIMER_TRIM, 3000, None);
        if !HINTED.swap(true, Ordering::Relaxed) && !overlay::is_shown() && tray.shared.settings().notify {
            balloon(hwnd, "Featherclip is still running", "It keeps the replay buffer going from the tray. Right-click the icon to quit.");
        }
    }
}

unsafe fn show_menu(hwnd: HWND, tray: &Tray) {
    let Ok(menu) = CreatePopupMenu() else { return };
    let live = tray.shared.settings();
    let item = |flags: MENU_ITEM_FLAGS, id: usize, text: &str| {
        let text = wide(text);
        let _ = AppendMenuW(menu, flags, id, PCWSTR(text.as_ptr()));
    };
    item(MF_STRING, CMD_OPEN, "Open Featherclip");
    let _ = SetMenuDefaultItem(menu, CMD_OPEN as u32, 0);
    item(MF_SEPARATOR, 0, "");
    let checked = |on: bool| if on { MF_STRING | MF_CHECKED } else { MF_STRING };
    item(if live.replay { MF_STRING } else { MF_GRAYED }, CMD_CLIP, &format!("Save the last {}\t{}", fmt_length(tray.shared.cfg.clip_seconds as f64), live.hotkey_clip));
    let record = if app::is_recording(&tray.shared) { "Stop recording" } else { "Start recording" };
    item(MF_STRING, CMD_RECORD, &format!("{record}\t{}", live.hotkey_record));
    item(MF_SEPARATOR, 0, "");
    item(checked(live.replay), CMD_REPLAY, "Instant replay (clipping)");
    item(checked(live.overlay), CMD_WIDGET, "Floating widget");
    item(MF_SEPARATOR, 0, "");
    item(MF_STRING, CMD_FOLDER, "Open clips folder");
    item(MF_STRING, CMD_LOG, "Show log");
    item(MF_SEPARATOR, 0, "");
    let (_, buffered) = tray.shared.buffered();
    let memory = if buffered > 0 {
        format!("Using {:.0} MB of memory ({:.0} MB is the replay buffer)", mb(memory_usage().in_use), mb(buffered))
    } else {
        format!("Using {:.0} MB of memory", mb(memory_usage().in_use))
    };
    item(MF_GRAYED, 0, &memory);
    item(MF_GRAYED, 0, &tray.shared.status.lock().unwrap());
    item(MF_SEPARATOR, 0, "");
    item(MF_STRING, CMD_QUIT, "Quit");

    let mut at = POINT::default();
    let _ = GetCursorPos(&mut at);
    let _ = SetForegroundWindow(hwnd);
    let choice = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, None, hwnd, None).0 as usize;
    let _ = DestroyMenu(menu);
    menu_command(tray, choice);
}

/// Runs a menu item, or the same id posted by another program.
unsafe fn menu_command(tray: &Tray, id: usize) {
    match id {
        CMD_OPEN => command(Command::OpenWindow),
        CMD_CLIP => command(Command::SaveClip(None)),
        CMD_RECORD => command(Command::ToggleRecording),
        CMD_REPLAY => command(Command::SetReplay(!tray.shared.replay())),
        CMD_WIDGET => command(Command::SetWidget(!overlay::is_shown())),
        CMD_FOLDER => {
            let dir = tray.shared.settings().output_dir;
            let _ = std::fs::create_dir_all(&dir);
            library::open(&dir);
        }
        CMD_LOG => library::open(&data_dir().join("featherclip.log")),
        CMD_QUIT => command(Command::Quit),
        _ => {}
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(tray) = TRAY.get() else { return DefWindowProcW(hwnd, msg, wparam, lparam) };
    match msg {
        WM_HOTKEY => {
            if ui::is_binding() {
                // The user is choosing a new shortcut and pressed a current one.
                ui::note(false, "That shortcut is already in use");
            } else {
                match wparam.0 as i32 {
                    HOTKEY_CLIP => command(Command::SaveClip(None)),
                    HOTKEY_RECORD => command(Command::ToggleRecording),
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            menu_command(tray, wparam.0 & 0xFFFF);
            LRESULT(0)
        }
        WM_ENDSESSION => {
            // Windows is shutting down or signing out: a recording only
            // becomes playable once its index is written, so finish it now.
            if wparam.0 != 0 && app::is_recording(&tray.shared) {
                match app::stop_recording(&tray.shared) {
                    Ok(saved) => log!("Recording saved at shutdown: {}", describe(&saved).replace('\n', " | ")),
                    Err(e) => log!("Recording failed at shutdown: {e}"),
                }
            }
            LRESULT(0)
        }
        WM_TRAY => {
            match lparam.0 as u32 {
                WM_LBUTTONUP => command(Command::OpenWindow),
                WM_RBUTTONUP => show_menu(hwnd, tray),
                _ => {}
            }
            LRESULT(0)
        }
        WM_NOTE => {
            let notes: Vec<_> = NOTES.lock().unwrap().drain(..).collect();
            if let Some((title, text)) = notes.last() {
                balloon(hwnd, title, text);
            }
            LRESULT(0)
        }
        WM_STARTED => {
            STARTING.store(false, Ordering::Relaxed);
            if let Some(result) = STARTED.lock().unwrap().take() {
                recording_started(hwnd, tray, result);
                show_icon(hwnd, tray, false);
                overlay::refresh();
                ui::refresh();
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_TRIM => {
            // Start-up, and the app window once it has closed, leave a lot
            // of memory touched that is not needed again; hand it back to
            // Windows. Whatever is still in use comes straight back.
            let _ = KillTimer(Some(hwnd), TIMER_TRIM);
            let _ = EmptyWorkingSet(GetCurrentProcess());
            LRESULT(0)
        }
        WM_DESTROY => {
            overlay::hide();
            ui::close();
            let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd));
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ if msg == tray.taskbar_created && msg != 0 => {
            show_icon(hwnd, tray, true);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Runs the tray icon, hotkeys and windows until the user quits. `open`
/// is the page to show straight away, if the app window should open.
pub fn run(shared: Arc<Shared>, open: Option<Page>) {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
        let class = w!("FeatherclipTray");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance, lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let tray = TRAY.get_or_init(|| {
            let or_disc = |icon: isize| if icon != 0 { icon } else { make_icon(false) };
            Tray {
                shared: shared.clone(),
                icon_idle: or_disc(feather_icon(GetSystemMetrics(SM_CXSMICON))),
                icon_recording: make_icon(true),
                icon_window: or_disc(feather_icon(GetSystemMetrics(SM_CXICON))),
                taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            }
        });
        let hwnd = match CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("Featherclip"), WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(instance), None) {
            Ok(hwnd) => hwnd,
            Err(e) => {
                log!("could not create the tray window: {e}");
                return;
            }
        };
        WINDOW.store(hwnd.0 as isize, Ordering::Relaxed);
        show_icon(hwnd, tray, true);

        let live = shared.settings();
        let failed = register_hotkeys(hwnd, &live);
        if failed.is_empty() {
            log!("hotkeys: {} saves a clip, {} starts/stops recording", live.hotkey_clip, live.hotkey_record);
        } else {
            let text = format!("{} could not be registered (already used by another program?). Change it in Settings.", failed.join(" and "));
            log!("hotkey problem: {text}");
            balloon(hwnd, "Featherclip hotkey unavailable", &text);
        }
        if live.overlay {
            overlay::show(&shared);
        }
        if let Some(page) = open {
            ui::open(&shared, Some(page));
        }
        SetTimer(Some(hwnd), TIMER_TRIM, 8000, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        unregister_hotkeys(hwnd);
        WINDOW.store(0, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::*;

    /// Draws an icon over magenta and returns the 32x32 result as B, G, R, A rows, top first.
    fn render(icon: isize) -> Vec<[u8; 4]> {
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut info = BITMAPINFO::default();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: 32,
                biHeight: -32,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let pixels = std::slice::from_raw_parts_mut(bits as *mut [u8; 4], 32 * 32);
            pixels.fill([0xFF, 0x00, 0xFF, 0x00]);
            let old = SelectObject(dc, bitmap.into());
            DrawIconEx(dc, 0, 0, HICON(icon as *mut _), 32, 32, 0, None, DI_NORMAL).unwrap();
            let _ = GdiFlush();
            let out = pixels.to_vec();
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            out
        }
    }

    fn near(pixel: [u8; 4], bgr: [u8; 3]) -> bool {
        (0..3).all(|i| (pixel[i] as i32 - bgr[i] as i32).abs() <= 6)
    }

    #[test]
    fn icons_draw_as_a_dot_in_a_ringed_disc() {
        for (recording, disc, dot, ring) in [
            (false, [0x33, 0x2A, 0x24], [0x50, 0x50, 0xF0], [0xE0, 0xDC, 0xD8]),
            (true, [0x30, 0x30, 0xE8], [0xFF, 0xFF, 0xFF], [0xFF, 0xFF, 0xFF]),
        ] {
            let icon = make_icon(recording);
            assert_ne!(icon, 0, "icon creation failed");
            let image = render(icon);
            let at = |x: usize, y: usize| image[y * 32 + x];
            assert!(near(at(16, 16), dot), "centre {:?}", at(16, 16));
            assert!(near(at(16, 6), disc), "disc {:?}", at(16, 6));
            assert!(near(at(26, 16), disc), "disc {:?}", at(26, 16));
            assert!(near(at(16, 1), ring), "ring {:?}", at(16, 1));
            assert!(near(at(1, 16), ring), "ring {:?}", at(1, 16));
            for (x, y) in [(0, 0), (31, 0), (0, 31), (31, 31)] {
                assert!(near(at(x, y), [0xFF, 0x00, 0xFF]), "corner {:?}", at(x, y));
            }
        }
    }
}
