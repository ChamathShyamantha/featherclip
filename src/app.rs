//! State shared between the capture, audio and UI threads, plus the two
//! user-facing actions: saving a clip and recording to a file.

use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, MAX_PATH};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use crate::config::Config;
use crate::log;
use crate::mp4::{half_audio_frame, write_clip, AudioParams, Mp4Stream, VideoParams};
use crate::ring::Ring;
use crate::util::{now, timestamp, SEC};

/// Seconds between forced key frames; a clip can only start on one.
pub const KEY_INTERVAL: i64 = 2;
/// `Shared::status` while nothing is being captured on purpose.
pub const IDLE: &str = "Capture is off until you record";

pub struct Shared {
    /// The settings capture started with. Changing any of these means
    /// restarting capture, so they never change while the app runs.
    pub cfg: Config,
    /// The settings as last saved. Everything that can change without a
    /// restart (folder, hotkeys, sounds, the widget) is read from here.
    pub live: RwLock<Config>,
    pub stop: AtomicBool,
    pub video: Mutex<Ring>,
    pub audio: Mutex<Ring>,
    pub video_params: Mutex<Option<VideoParams>>,
    pub audio_params: Mutex<Option<AudioParams>>,
    pub recording: Mutex<Option<Recording>>,
    /// Ask the encoder for a key frame on the next frame.
    pub force_key: AtomicBool,
    pub frames: AtomicU64,
    /// One-line description of the running capture, for the log and tray.
    pub status: Mutex<String>,
    /// App time at which the current recording began; 0 when not recording.
    pub recording_since: AtomicI64,
    /// Instant replay is switched on: keep the last seconds in memory.
    replay_on: AtomicBool,
    /// A recording is running or about to start.
    record_wanted: AtomicBool,
    /// The audio thread is capturing sound right now.
    pub audio_live: AtomicBool,
}

impl Shared {
    pub fn new(cfg: Config) -> Shared {
        let window = (cfg.clip_seconds as i64 + 2 * KEY_INTERVAL + 2) * SEC;
        Shared {
            stop: AtomicBool::new(false),
            video: Mutex::new(Ring::new(cfg.video_ring_bytes(), window)),
            audio: Mutex::new(Ring::new(cfg.audio_ring_bytes(), window)),
            video_params: Mutex::new(None),
            audio_params: Mutex::new(None),
            recording: Mutex::new(None),
            force_key: AtomicBool::new(false),
            frames: AtomicU64::new(0),
            status: Mutex::new(String::from(if cfg.replay { "starting" } else { IDLE })),
            recording_since: AtomicI64::new(0),
            replay_on: AtomicBool::new(cfg.replay),
            record_wanted: AtomicBool::new(false),
            audio_live: AtomicBool::new(false),
            live: RwLock::new(cfg.clone()),
            cfg,
        }
    }

    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// A copy of the settings as last saved.
    pub fn settings(&self) -> Config {
        self.live.read().unwrap().clone()
    }

    /// True while instant replay is switched on.
    pub fn replay(&self) -> bool {
        self.replay_on.load(Ordering::Relaxed)
    }

    /// Switches instant replay on or off. Capture follows by itself: see
    /// `wants_capture`.
    pub fn set_replay(&self, on: bool) {
        if on && !self.replay_on.swap(true, Ordering::Relaxed) {
            // The buffer has to begin with a key frame.
            self.force_key.store(true, Ordering::Relaxed);
        } else if !on {
            self.replay_on.store(false, Ordering::Relaxed);
        }
    }

    /// True while something needs frames: the replay buffer or a recording.
    /// When nothing does, the capture and audio threads let go of the
    /// screen, the encoder and the sound device, and wait.
    pub fn wants_capture(&self) -> bool {
        self.replay() || self.record_wanted.load(Ordering::Relaxed)
    }

    /// True between asking for a recording and its first moment: capture
    /// may have to wake up first.
    pub fn recording_pending(&self) -> bool {
        self.record_wanted.load(Ordering::Relaxed) && self.recording_since.load(Ordering::Relaxed) == 0
    }

    /// (seconds of video in the replay buffer, bytes of memory it and the
    /// sound that goes with it take).
    pub fn buffered(&self) -> (f64, usize) {
        let sound = self.audio.lock().unwrap().held();
        let video = self.video.lock().unwrap();
        let span = match (video.idx.front(), video.idx.back()) {
            (Some(first), Some(last)) if self.replay() => (last.pts - first.pts) as f64 / SEC as f64,
            _ => 0.0,
        };
        (span.min(self.cfg.clip_seconds as f64), video.held() + sound)
    }

    /// Seconds the current recording has been running, if there is one.
    pub fn recording_seconds(&self) -> Option<f64> {
        match self.recording_since.load(Ordering::Relaxed) {
            0 => None,
            since => Some((now() - since).max(0) as f64 / SEC as f64),
        }
    }
}

/// Pushes packets into a ring without ever blocking the producer: while a
/// clip is being saved the ring is locked, so packets queue here briefly.
#[derive(Default)]
pub struct Feeder {
    pending: Vec<(i64, bool, Vec<u8>)>,
}

impl Feeder {
    pub fn push(&mut self, ring: &Mutex<Ring>, pts: i64, key: bool, data: &[u8]) {
        match ring.try_lock() {
            Ok(mut ring) => {
                for (pts, key, data) in self.pending.drain(..) {
                    ring.push(pts, key, &data);
                }
                ring.push(pts, key, data);
            }
            Err(_) => self.pending.push((pts, key, data.to_vec())),
        }
    }
}

// --------------------------------------------------------------- recording

pub struct Recording {
    mp4: Mp4Stream,
    pub path: PathBuf,
    started: bool,
    base: i64,
    half_audio: i64,
    /// Audio is written in half-second batches to keep the file's index small.
    audio_data: Vec<u8>,
    audio_meta: Vec<(i64, u32)>,
    error: Option<io::Error>,
}

impl Recording {
    /// Called by the capture thread for every encoded frame.
    pub fn video(&mut self, pts: i64, key: bool, data: &[u8]) {
        if !self.started {
            if !key {
                return;
            }
            self.started = true;
            self.base = pts;
            self.mp4.set_base(pts);
        }
        if self.error.is_none() {
            if let Err(e) = self.mp4.video(pts, key, data) {
                log!("recording failed: {e}");
                self.error = Some(e);
            }
        }
    }

    /// Called by the audio thread for every encoded audio frame.
    pub fn audio(&mut self, pts: i64, data: &[u8]) {
        if !self.started || pts + self.half_audio < self.base {
            return;
        }
        self.audio_meta.push((pts, data.len() as u32));
        self.audio_data.extend_from_slice(data);
        if self.audio_meta.len() >= 24 {
            self.flush_audio();
        }
    }

    fn flush_audio(&mut self) {
        let mut at = 0usize;
        for (pts, len) in self.audio_meta.drain(..) {
            let end = at + len as usize;
            if self.error.is_none() {
                if let Err(e) = self.mp4.audio(pts, &self.audio_data[at..end]) {
                    log!("recording failed: {e}");
                    self.error = Some(e);
                }
            }
            at = end;
        }
        self.audio_data.clear();
    }

    fn finish(mut self) -> io::Result<Saved> {
        self.flush_audio();
        if let Some(e) = self.error.take() {
            return Err(e);
        }
        if !self.started {
            drop(self.mp4);
            let _ = std::fs::remove_file(&self.path);
            return Err(io::Error::new(io::ErrorKind::Other, "nothing was captured"));
        }
        let seconds = self.mp4.duration() as f64 / SEC as f64;
        let bytes = self.mp4.finish()?;
        Ok(Saved { path: self.path, bytes, seconds })
    }
}

pub struct Saved {
    pub path: PathBuf,
    pub bytes: u64,
    pub seconds: f64,
}

// ------------------------------------------------------------------ naming

/// Name of the program in the foreground ("valorant"), used in file names.
fn foreground_name() -> Option<String> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; MAX_PATH as usize];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_FORMAT(0), windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        if !ok {
            return None;
        }
        let path = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
        let stem = path.file_stem()?.to_string_lossy().to_string();
        let clean: String = stem.chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.')).collect();
        let clean = clean.trim().to_string();
        if clean.is_empty() || clean.eq_ignore_ascii_case("explorer") || clean.eq_ignore_ascii_case("featherclip") {
            None
        } else {
            Some(clean)
        }
    }
}

fn new_path(shared: &Shared, kind: &str) -> io::Result<PathBuf> {
    let dir = &shared.live.read().unwrap().output_dir.clone();
    std::fs::create_dir_all(dir)?;
    let name = foreground_name().unwrap_or_else(|| "Desktop".into());
    let stem = format!("{name} {kind} {}", timestamp());
    let mut path = dir.join(format!("{stem}.mp4"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{stem} ({n}).mp4"));
        n += 1;
    }
    Ok(path)
}

// ----------------------------------------------------------------- actions

/// Writes the end of the replay buffer to a new file: the last `seconds`,
/// or everything the buffer is set to hold when `seconds` is `None`.
pub fn save_clip(shared: &Shared, seconds: Option<u32>) -> Result<Saved, String> {
    if !shared.replay() {
        return Err("instant replay is switched off".into());
    }
    let vp = shared.video_params.lock().unwrap().clone().ok_or("nothing has been captured yet")?;
    let ap = *shared.audio_params.lock().unwrap();
    // Producers queue their packets while these are held; see `Feeder`.
    let video = shared.video.lock().unwrap();
    let audio = shared.audio.lock().unwrap();

    let newest = video.idx.back().ok_or("nothing has been captured yet")?.pts;
    let want = newest - seconds.unwrap_or(shared.cfg.clip_seconds).min(shared.cfg.clip_seconds) as i64 * SEC;
    // Start on the last key frame at or before the wanted time, or failing
    // that the oldest key frame we still have.
    let mut start = None;
    for (i, e) in video.idx.iter().enumerate() {
        if e.key {
            if e.pts <= want || start.is_none() {
                start = Some(i);
            }
            if e.pts > want {
                break;
            }
        }
    }
    let start = start.ok_or("nothing has been captured yet")?;

    let path = new_path(shared, "clip").map_err(|e| format!("cannot create the clips folder: {e}"))?;
    let mut file = File::create(&path).map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    let audio_part = ap.as_ref().filter(|_| !audio.idx.is_empty()).map(|ap| (ap, &*audio));
    match write_clip(&mut file, &vp, &video, start, audio_part) {
        Ok(info) => Ok(Saved { path, bytes: info.bytes, seconds: info.duration as f64 / SEC as f64 }),
        Err(e) => {
            drop(file);
            let _ = std::fs::remove_file(&path);
            Err(format!("could not write the clip: {e}"))
        }
    }
}

pub fn is_recording(shared: &Shared) -> bool {
    shared.recording.lock().unwrap().is_some()
}

/// Polls `get` until it answers, `limit` has passed or the app is closing.
fn wait_for<T>(shared: &Shared, limit: Duration, get: impl Fn() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(value) = get() {
            return Some(value);
        }
        if Instant::now() >= deadline || shared.stopping() {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Starts writing a new recording; it begins at the next key frame. With
/// instant replay off this is also what starts capture, so it can take a
/// moment while the encoder comes up.
pub fn start_recording(shared: &Shared) -> Result<PathBuf, String> {
    if is_recording(shared) {
        return Err("already recording".into());
    }
    shared.record_wanted.store(true, Ordering::Relaxed);
    let started = begin_recording(shared);
    if started.is_err() {
        shared.record_wanted.store(false, Ordering::Relaxed);
    }
    started
}

fn begin_recording(shared: &Shared) -> Result<PathBuf, String> {
    let video = || shared.video_params.lock().unwrap().clone();
    let was_idle = video().is_none();
    let vp = wait_for(shared, Duration::from_secs(8), video).ok_or_else(|| {
        let status = shared.status.lock().unwrap().clone();
        if status.starts_with("not capturing") {
            status
        } else {
            "capture did not start".to_string()
        }
    })?;
    // Sound wakes up alongside the picture. The file's sound has to begin
    // with its first frame, so give it a moment to get going.
    if was_idle && shared.cfg.audio {
        wait_for(shared, Duration::from_millis(1500), || shared.audio_live.load(Ordering::Relaxed).then_some(()));
    }
    let ap = *shared.audio_params.lock().unwrap();
    let mut slot = shared.recording.lock().unwrap();
    if slot.is_some() {
        return Err("already recording".into());
    }
    let path = new_path(shared, "rec").map_err(|e| format!("cannot create the output folder: {e}"))?;
    let file = File::create(&path).map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    let half_audio = ap.map(|a| half_audio_frame(a.sample_rate)).unwrap_or(0);
    let mp4 = Mp4Stream::new(file, vp, ap, 0).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    *slot = Some(Recording {
        mp4,
        path: path.clone(),
        started: false,
        base: 0,
        half_audio,
        audio_data: Vec::new(),
        audio_meta: Vec::new(),
        error: None,
    });
    shared.force_key.store(true, Ordering::Relaxed);
    shared.recording_since.store(now().max(1), Ordering::Relaxed);
    Ok(path)
}

/// Stops the recording and finishes the file.
pub fn stop_recording(shared: &Shared) -> Result<Saved, String> {
    let recording = shared.recording.lock().unwrap().take().ok_or("not recording")?;
    shared.recording_since.store(0, Ordering::Relaxed);
    shared.record_wanted.store(false, Ordering::Relaxed);
    recording.finish().map_err(|e| format!("could not finish the recording: {e}"))
}
