//! Featherclip: a featherweight game clipper and screen recorder for Windows.
//!
//! Three threads do all the work:
//! * capture (`video.rs`): screen -> GPU colour conversion -> hardware H.264
//! * audio (`audio.rs`): system sound -> AAC
//! * main (`tray.rs`): tray icon, hotkeys, writing clips to disk

#![windows_subsystem = "windows"]

mod app;
mod audio;
mod capture;
mod config;
mod encoder;
mod mp4;
mod ring;
mod tray;
mod util;
mod video;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::Media::MediaFoundation::{MFStartup, MFSTARTUP_LITE, MF_VERSION};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK};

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
    let (working_set, private) = memory_usage();
    let buffered = shared.video.lock().unwrap().used() + shared.audio.lock().unwrap().used();
    let frames = shared.frames.load(Ordering::Relaxed) - frames_at_start;
    let cpu = util::cpu_seconds() - cpu_at_start;
    log!(
        "memory: {:.1} MB working set, {:.1} MB committed ({:.1} MB of it is buffered video); {} frames, {:.2} s CPU ({:.2} ms per frame)",
        mb(working_set),
        mb(private),
        mb(buffered),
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
    if !wait_ready() {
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
        app::save_clip(shared)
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

fn main() {
    util::init_clock();
    util::init_log();
    util::install_crash_logger();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let test = match args.as_slice() {
        [mode, seconds] if mode == "--test-clip" || mode == "--test-rec" => Some((mode.clone(), seconds.parse::<u64>().unwrap_or(5))),
        _ => None,
    };

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if test.is_none() {
            // Held until exit; a second copy would fight over the hotkeys.
            let _instance = CreateMutexW(None, false, w!("Local\\Featherclip.SingleInstance"));
            if GetLastError() == ERROR_ALREADY_EXISTS {
                message("Featherclip is already running. Look for its icon in the system tray.", false);
                return;
            }
        }
        if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
            message(&format!("Media Foundation is not available on this PC: {e}"), true);
            return;
        }
    }

    let cfg = config::Config::load();
    log!(
        "featherclip {} - {} fps, {} kbit/s, {} s replay buffer ({:.0} MB reserved)",
        env!("CARGO_PKG_VERSION"),
        cfg.fps,
        cfg.bitrate_kbps,
        cfg.clip_seconds,
        mb(cfg.video_ring_bytes() + cfg.audio_ring_bytes())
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
            tray::run(shared.clone());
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
