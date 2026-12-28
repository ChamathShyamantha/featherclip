//! Featherclip: a featherweight game clipper and screen recorder for Windows.
//!
//! Three threads do all the work:
//! * capture (`video.rs`): screen -> GPU colour conversion -> hardware H.264
//! * audio (`audio.rs`): system sound -> AAC
//! * main (`tray.rs`): tray icon, hotkeys, writing clips to disk, and the
//!   two things you can see: the app window (`ui.rs`) and the floating
//!   widget (`overlay.rs`), both drawn with `gfx.rs`

#![windows_subsystem = "windows"]

mod app;
mod audio;
mod capture;
mod config;
mod encoder;
mod gfx;
mod library;
mod mp4;
mod overlay;
mod ring;
mod tray;
mod ui;
mod util;
mod video;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, LPARAM, WPARAM};
use windows::Win32::Media::MediaFoundation::{MFStartup, MFSTARTUP_LITE, MF_VERSION};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, MessageBoxW, PostMessageW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, WM_COMMAND};

use app::Shared;
use util::{mb, memory_usage};

fn message(text: &str, error: bool) {
    log!("{text}");
    let text = util::wide(text);
    unsafe {
        MessageBoxW(None, windows::core::PCWSTR(text.as_ptr()), w!("Featherclip"), MB_OK | if error { MB_ICONERROR } else { MB_ICONINFORMATION });
    }
}

fn report_memory(shared: &Shared, cpu_at_start: f64, frames_at_start: u64) {
    let memory = memory_usage();
    let (video, audio) = (shared.video.lock().unwrap(), shared.audio.lock().unwrap());
    let (packets, buffered) = (video.used() + audio.used(), video.held() + audio.held());
    drop((video, audio));
    let frames = shared.frames.load(Ordering::Relaxed) - frames_at_start;
    let cpu = util::cpu_seconds() - cpu_at_start;
    log!(
        "memory: {:.1} MB in use as Task Manager counts it ({:.1} MB working set, {:.1} MB committed), {:.1} MB of it the replay buffer holding {:.1} MB of video and sound; {} frames, {:.2} s CPU ({:.2} ms per frame)",
        mb(memory.in_use),
        mb(memory.working_set),
        mb(memory.committed),
        mb(buffered),
        mb(packets),
        frames,
        cpu,
        cpu * 1000.0 / frames.max(1) as f64
    );
}

/// Developer self-test: `--test-clip N` buffers for N seconds and saves a
/// clip; `--test-rec N` records N seconds to a file. No tray, no hotkeys.
fn self_test(shared: &Arc<Shared>, mode: &str, seconds: u64) -> bool {
    let wait_ready = || {
        for _ in 0..100 {
            if shared.video_params.lock().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    };
    // With instant replay off, capture sleeps until the recording wakes it.
    if shared.replay() && !wait_ready() {
        log!("self-test: capture never started ({})", shared.status.lock().unwrap());
        return false;
    }
    let (cpu_at_start, frames_at_start) = (util::cpu_seconds(), shared.frames.load(Ordering::Relaxed));
    let result = if mode == "--test-rec" {
        app::start_recording(shared).and_then(|_| {
            std::thread::sleep(Duration::from_secs(seconds));
            app::stop_recording(shared)
        })
    } else {
        std::thread::sleep(Duration::from_secs(seconds));
        app::save_clip(shared, None)
    };
    report_memory(shared, cpu_at_start, frames_at_start);
    match result {
        Ok(saved) => {
            log!("self-test: wrote {} ({:.2} s, {:.2} MB)", saved.path.display(), saved.seconds, mb(saved.bytes as usize));
            true
        }
        Err(e) => {
            log!("self-test failed: {e}");
            false
        }
    }
}

/// Takes the single-instance lock, which is then held until exit: a second
/// copy would fight the first over the hotkeys. `patient` waits for a copy
/// that is on its way out (it restarted us to apply new settings).
unsafe fn only_instance(patient: bool) -> bool {
    for _ in 0..if patient { 150 } else { 1 } {
        let lock: HANDLE = CreateMutexW(None, false, w!("Local\\Featherclip.SingleInstance")).unwrap_or_default();
        if GetLastError() != ERROR_ALREADY_EXISTS {
            return true;
        }
        let _ = CloseHandle(lock);
        if patient {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    false
}

/// Asks the copy that is already running to show its window.
unsafe fn show_running_copy() -> bool {
    let Ok(tray) = FindWindowW(w!("FeatherclipTray"), None) else { return false };
    let mut process = 0;
    GetWindowThreadProcessId(tray, Some(&mut process));
    let _ = AllowSetForegroundWindow(process);
    PostMessageW(Some(tray), WM_COMMAND, WPARAM(tray::CMD_OPEN), LPARAM(0)).is_ok()
}

fn main() {
    util::init_clock();
    util::install_crash_logger();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let test = match args.as_slice() {
        [mode, seconds] if mode == "--test-clip" || mode == "--test-rec" => Some((mode.clone(), seconds.parse::<u64>().unwrap_or(5))),
        _ => None,
    };
    let has = |flag: &str| args.iter().any(|a| a == flag);
    // `--tray` (used when starting with Windows) keeps the window closed.
    let page = match args.iter().position(|a| a == "--page").and_then(|i| args.get(i + 1)).map(String::as_str) {
        Some("settings") => Some(ui::Page::Settings),
        Some("clips") => Some(ui::Page::Clips),
        _ if has("--tray") => None,
        _ => Some(ui::Page::Replay),
    };

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        // Developer tools: draw every screen, the Store icons or the exe's
        // own icon to files and leave.
        if let [flag, dir] = args.as_slice() {
            let dir = std::path::Path::new(dir);
            let result = match flag.as_str() {
                "--ui-shot" => Some(ui::screenshots(dir)),
                "--store-art" => Some(ui::store_art(dir)),
                "--icon" => Some(ui::icon_file(dir)),
                _ => None,
            };
            if let Some(result) = result {
                if let Err(e) = &result {
                    log!("drawing failed: {e}");
                }
                util::exit(result.is_err() as u32);
            }
        }
        // `--dev` lets a build under test run beside the copy in daily use.
        if test.is_none() && !has("--dev") && !only_instance(has("--restart")) {
            if !show_running_copy() {
                message("Featherclip is already running. Look for its icon in the system tray.", false);
            }
            return;
        }
        // Only now: a second launch must not wipe the running copy's log.
        util::init_log();
        if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
            message(&format!("Media Foundation is not available on this PC: {e}"), true);
            return;
        }
    }

    let cfg = config::Config::load();
    log!(
        "featherclip {} - {} fps, {} kbit/s, {}",
        env!("CARGO_PKG_VERSION"),
        cfg.fps,
        cfg.bitrate_kbps,
        if cfg.replay {
            format!("{} s replay buffer (at most {:.0} MB)", cfg.clip_seconds, mb(cfg.video_ring_bytes() + cfg.audio_ring_bytes()))
        } else {
            "instant replay off".to_string()
        }
    );
    let with_audio = cfg.audio;
    let shared = Arc::new(Shared::new(cfg));

    let spawn = |name: &str, f: fn(Arc<Shared>)| {
        let shared = shared.clone();
        std::thread::Builder::new().name(name.into()).stack_size(512 * 1024).spawn(move || f(shared)).ok()
    };
    let video_thread = spawn("capture", video::run);
    let audio_thread = if with_audio { spawn("audio", audio::run) } else { None };

    let ok = match &test {
        Some((mode, seconds)) => self_test(&shared, mode, *seconds),
        None => {
            tray::run(shared.clone(), page);
            true
        }
    };

    shared.stop.store(true, Ordering::Relaxed);
    for thread in [video_thread, audio_thread].into_iter().flatten() {
        let _ = thread.join();
    }
    if app::is_recording(&shared) {
        match app::stop_recording(&shared) {
            Ok(saved) => log!("recording saved on exit: {} ({:.0} s)", saved.path.display(), saved.seconds),
            Err(e) => log!("recording lost on exit: {e}"),
        }
    }
    // Everything of ours is on disk. Leave without unloading the GPU and
    // media libraries, which is where exit-time crashes come from.
    util::exit(if ok { 0 } else { 1 });
}
