//! The only UI: a tray icon with a menu, plus the global hotkeys.

use std::sync::atomic::{AtomicIsize, Ordering};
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
use crate::config::{config_path, parse_hotkey};
use crate::log;
use crate::util::{exe_dir, mb, memory_usage, wide};

const WM_TRAY: u32 = WM_APP + 1;
const WM_NOTE: u32 = WM_APP + 2;
const HOTKEY_CLIP: i32 = 1;
const HOTKEY_RECORD: i32 = 2;
const CMD_CLIP: usize = 100;
const CMD_RECORD: usize = 101;
const CMD_FOLDER: usize = 102;
const CMD_SETTINGS: usize = 103;
const CMD_LOG: usize = 104;
const CMD_QUIT: usize = 105;
const TIMER_TRIM: usize = 1;
const MOD_NOREPEAT: u32 = 0x4000;

struct Ui {
    shared: Arc<Shared>,
    icon_idle: isize,
    icon_recording: isize,
    taskbar_created: u32,
}

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static NOTES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
static UI: OnceLock<Ui> = OnceLock::new();

/// Shows a notification from any thread (or just logs it when there is no tray).
pub fn post_note(title: &str, text: &str) {
    log!("{title}: {text}");
    let window = WINDOW.load(Ordering::Relaxed);
    if window != 0 {
        NOTES.lock().unwrap().push((title.to_string(), text.to_string()));
        unsafe {
            let _ = PostMessageW(Some(HWND(window as *mut _)), WM_NOTE, WPARAM(0), LPARAM(0));
        }
    }
}

/// A 32x32 round icon drawn in code, so the exe needs no resource file.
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
unsafe fn show_icon(hwnd: HWND, ui: &Ui, add: bool) {
    let recording = app::is_recording(&ui.shared);
    let mut data = icon_data(hwnd);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = WM_TRAY;
    data.hIcon = HICON((if recording { ui.icon_recording } else { ui.icon_idle }) as *mut _);
    let tip = if recording {
        format!("Featherclip - recording ({} to stop)", ui.shared.cfg.hotkey_record)
    } else {
        format!("Featherclip - {} saves the last {} s", ui.shared.cfg.hotkey_clip, ui.shared.cfg.clip_seconds)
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

unsafe fn feedback(hwnd: HWND, ui: &Ui, ok: bool, title: &str, text: &str) {
    log!("{title}: {}", text.replace('\n', " | "));
    if ui.shared.cfg.sound {
        let _ = MessageBeep(if ok { MB_OK } else { MB_ICONERROR });
    }
    if ui.shared.cfg.notify || !ok {
        balloon(hwnd, title, text);
    }
}

fn describe(saved: &app::Saved) -> String {
    let name = saved.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    format!("{:.0} s, {:.1} MB\n{}", saved.seconds, mb(saved.bytes as usize), name)
}

unsafe fn save_clip(hwnd: HWND, ui: &Ui) {
    match app::save_clip(&ui.shared) {
        Ok(saved) => feedback(hwnd, ui, true, "Clip saved", &describe(&saved)),
        Err(e) => feedback(hwnd, ui, false, "Could not save clip", &e),
    }
}

unsafe fn toggle_recording(hwnd: HWND, ui: &Ui) {
    if app::is_recording(&ui.shared) {
        match app::stop_recording(&ui.shared) {
            Ok(saved) => feedback(hwnd, ui, true, "Recording saved", &describe(&saved)),
            Err(e) => feedback(hwnd, ui, false, "Recording failed", &e),
        }
    } else {
        match app::start_recording(&ui.shared) {
            Ok(_) => feedback(hwnd, ui, true, "Recording started", &format!("Press {} to stop.", ui.shared.cfg.hotkey_record)),
            Err(e) => feedback(hwnd, ui, false, "Could not start recording", &e),
        }
    }
    show_icon(hwnd, ui, false);
}

unsafe fn open(path: &std::path::Path) {
    let _ = std::fs::create_dir_all(if path.extension().is_some() { path.parent().unwrap_or(path) } else { path });
    let target = wide(&path.to_string_lossy());
    ShellExecuteW(None, w!("open"), PCWSTR(target.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
}

unsafe fn show_menu(hwnd: HWND, ui: &Ui) {
    let Ok(menu) = CreatePopupMenu() else { return };
    let cfg = &ui.shared.cfg;
    let item = |flags: MENU_ITEM_FLAGS, id: usize, text: &str| {
        let text = wide(text);
        let _ = AppendMenuW(menu, flags, id, PCWSTR(text.as_ptr()));
    };
    item(MF_STRING, CMD_CLIP, &format!("Save last {} seconds\t{}", cfg.clip_seconds, cfg.hotkey_clip));
    let record = if app::is_recording(&ui.shared) { "Stop recording" } else { "Start recording" };
    item(MF_STRING, CMD_RECORD, &format!("{record}\t{}", cfg.hotkey_record));
    item(MF_SEPARATOR, 0, "");
    item(MF_STRING, CMD_FOLDER, "Open clips folder");
    item(MF_STRING, CMD_SETTINGS, "Settings (restart to apply)");
    item(MF_STRING, CMD_LOG, "Show log");
    item(MF_SEPARATOR, 0, "");
    let (working_set, _) = memory_usage();
    let buffered = ui.shared.video.lock().map(|r| r.used()).unwrap_or(0);
    item(MF_GRAYED, 0, &format!("Using {:.0} MB RAM ({:.0} MB is the replay buffer)", mb(working_set), mb(buffered)));
    item(MF_GRAYED, 0, &ui.shared.status.lock().unwrap());
    item(MF_SEPARATOR, 0, "");
    item(MF_STRING, CMD_QUIT, "Quit");

    let mut at = POINT::default();
    let _ = GetCursorPos(&mut at);
    let _ = SetForegroundWindow(hwnd);
    let choice = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, None, hwnd, None).0 as usize;
    let _ = DestroyMenu(menu);
    command(hwnd, ui, choice);
}

/// Runs a menu command. Other programs can trigger the same commands by
/// posting WM_COMMAND to the "FeatherclipTray" window.
unsafe fn command(hwnd: HWND, ui: &Ui, id: usize) {
    match id {
        CMD_CLIP => save_clip(hwnd, ui),
        CMD_RECORD => toggle_recording(hwnd, ui),
        CMD_FOLDER => open(&ui.shared.cfg.output_dir),
        CMD_SETTINGS => open(&config_path()),
        CMD_LOG => open(&exe_dir().join("featherclip.log")),
        CMD_QUIT => {
            let _ = DestroyWindow(hwnd);
        }
        _ => {}
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(ui) = UI.get() else { return DefWindowProcW(hwnd, msg, wparam, lparam) };
    match msg {
        WM_HOTKEY => {
            match wparam.0 as i32 {
                HOTKEY_CLIP => save_clip(hwnd, ui),
                HOTKEY_RECORD => toggle_recording(hwnd, ui),
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            command(hwnd, ui, wparam.0 & 0xFFFF);
            LRESULT(0)
        }
        WM_ENDSESSION => {
            // Windows is shutting down or signing out: a recording only
            // becomes playable once its index is written, so finish it now.
            if wparam.0 != 0 && app::is_recording(&ui.shared) {
                match app::stop_recording(&ui.shared) {
                    Ok(saved) => log!("Recording saved at shutdown: {}", describe(&saved).replace('\n', " | ")),
                    Err(e) => log!("Recording failed at shutdown: {e}"),
                }
            }
            LRESULT(0)
        }
        WM_TRAY => {
            match lparam.0 as u32 {
                WM_RBUTTONUP | WM_LBUTTONUP => show_menu(hwnd, ui),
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
        WM_TIMER if wparam.0 == TIMER_TRIM => {
            // Start-up touches a lot of memory that is never needed again;
            // hand it back to Windows once things have settled.
            let _ = KillTimer(Some(hwnd), TIMER_TRIM);
            let _ = EmptyWorkingSet(GetCurrentProcess());
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd));
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ if msg == ui.taskbar_created && msg != 0 => {
            show_icon(hwnd, ui, true);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Runs the tray icon and hotkeys until the user quits.
pub fn run(shared: Arc<Shared>) {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
        let class = w!("FeatherclipTray");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance, lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let ui = UI.get_or_init(|| Ui {
            shared: shared.clone(),
            icon_idle: make_icon(false),
            icon_recording: make_icon(true),
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
        });
        let hwnd = match CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("Featherclip"), WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(instance), None) {
            Ok(hwnd) => hwnd,
            Err(e) => {
                log!("could not create the tray window: {e}");
                return;
            }
        };
        WINDOW.store(hwnd.0 as isize, Ordering::Relaxed);
        show_icon(hwnd, ui, true);

        let mut failed = Vec::new();
        for (id, combo) in [(HOTKEY_CLIP, &shared.cfg.hotkey_clip), (HOTKEY_RECORD, &shared.cfg.hotkey_record)] {
            let registered = match parse_hotkey(combo) {
                Some((mods, vk)) => RegisterHotKey(Some(hwnd), id, HOT_KEY_MODIFIERS(mods | MOD_NOREPEAT), vk).is_ok(),
                None => false,
            };
            if !registered {
                failed.push(combo.clone());
            }
        }
        if failed.is_empty() {
            log!("hotkeys: {} saves a clip, {} starts/stops recording", shared.cfg.hotkey_clip, shared.cfg.hotkey_record);
        } else {
            let text = format!("{} could not be registered (already used by another program?). Change it in Settings.", failed.join(" and "));
            log!("hotkey problem: {text}");
            balloon(hwnd, "Featherclip hotkey unavailable", &text);
        }
        SetTimer(Some(hwnd), TIMER_TRIM, 8000, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_CLIP);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_RECORD);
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
