//! The clips folder and the things Windows can do with a file in it:
//! play it, show it in Explorer, put it on the clipboard, recycle it.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use windows::core::{w, BOOL, HSTRING, PCWSTR};
use windows::ApplicationModel::{StartupTask, StartupTaskState};
use windows::Win32::Foundation::{GlobalFree, ERROR_SUCCESS, HANDLE, HWND, POINT};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GHND};
use windows::Win32::System::Ole::CF_HDROP;
use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::log;
use crate::util::{package_family, wide};

pub struct Clip {
    pub path: PathBuf,
    pub name: String,
    pub bytes: u64,
    pub modified: SystemTime,
    pub seconds: Option<f64>,
    /// A start/stop recording rather than a clip from the replay buffer.
    pub recording: bool,
}

/// Durations already read from disk, keyed by path and file size.
pub type DurationCache = HashMap<PathBuf, (u64, Option<f64>)>;

/// Every MP4 in `dir`, newest first.
pub fn list(dir: &Path, cache: &mut DurationCache) -> Vec<Clip> {
    let mut clips = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return clips };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.extension().map(|e| e.eq_ignore_ascii_case("mp4")).unwrap_or(false) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let bytes = meta.len();
        let seconds = match cache.get(&path) {
            Some((size, seconds)) if *size == bytes => *seconds,
            _ => {
                let seconds = probe_seconds(&path);
                cache.insert(path.clone(), (bytes, seconds));
                seconds
            }
        };
        let name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        clips.push(Clip { recording: name.contains(" rec "), name, bytes, modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), seconds, path });
    }
    clips.sort_by(|a, b| b.modified.cmp(&a.modified));
    cache.retain(|path, _| clips.iter().any(|c| &c.path == path));
    clips
}

/// Length of an MP4 in seconds, read from its `mvhd` box. Only a few small
/// reads: the boxes in between are skipped, never loaded.
pub fn probe_seconds(path: &Path) -> Option<f64> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let moov = find_box(&mut f, 0, len, b"moov")?;
    let mvhd = find_box(&mut f, moov.0, moov.1, b"mvhd")?;
    let mut body = [0u8; 32];
    f.seek(SeekFrom::Start(mvhd.0)).ok()?;
    f.read_exact(&mut body).ok()?;
    let be32 = |at: usize| u32::from_be_bytes(body[at..at + 4].try_into().unwrap()) as u64;
    let (timescale, duration) = if body[0] == 1 { (be32(20), (be32(24) << 32) | be32(28)) } else { (be32(12), be32(16)) };
    if timescale == 0 {
        return None;
    }
    Some(duration as f64 / timescale as f64)
}

/// Finds a box of the given type between `start` and `end`; returns the
/// range of its contents.
fn find_box(f: &mut File, start: u64, end: u64, kind: &[u8; 4]) -> Option<(u64, u64)> {
    let mut pos = start;
    let mut head = [0u8; 16];
    while pos + 8 <= end {
        f.seek(SeekFrom::Start(pos)).ok()?;
        f.read_exact(&mut head[..8]).ok()?;
        let mut size = u32::from_be_bytes(head[..4].try_into().unwrap()) as u64;
        let mut header = 8;
        if size == 1 {
            f.read_exact(&mut head[8..]).ok()?;
            size = u64::from_be_bytes(head[8..].try_into().unwrap());
            header = 16;
        } else if size == 0 {
            size = end - pos;
        }
        if size < header || pos + size > end {
            return None;
        }
        if &head[4..8] == kind {
            return Some((pos + header, pos + size));
        }
        pos += size;
    }
    None
}

// ------------------------------------------------------------- formatting

pub fn fmt_size(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1000.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else if mb >= 100.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{mb:.1} MB")
    }
}

/// "45 s", "2 min 05 s", "1 h 12 min".
pub fn fmt_length(seconds: f64) -> String {
    let s = seconds.round() as u64;
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min {:02} s", s / 60, s % 60)
    } else {
        format!("{} h {:02} min", s / 3600, s % 3600 / 60)
    }
}

/// "0:28", "12:05", "1:02:33".
pub fn fmt_clock(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s < 3600 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
    }
}

pub fn fmt_age(modified: SystemTime) -> String {
    let s = SystemTime::now().duration_since(modified).map(|d| d.as_secs()).unwrap_or(0);
    match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86_399 => format!("{} h ago", s / 3600),
        86_400..=172_799 => "yesterday".into(),
        172_800..=1_209_599 => format!("{} days ago", s / 86_400),
        1_209_600..=5_183_999 => format!("{} weeks ago", s / 604_800),
        _ => format!("{} months ago", s / 2_592_000),
    }
}

// ------------------------------------------------------------ file actions

/// Opens a file or folder the way a double-click in Explorer would.
pub fn open(path: &Path) {
    let target = wide(&path.to_string_lossy());
    unsafe {
        ShellExecuteW(None, w!("open"), PCWSTR(target.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

/// Opens a web address in the user's own browser. Featherclip itself never
/// goes online: this hands the address to Windows and nothing else.
pub fn open_link(address: &str) {
    let target = wide(address);
    unsafe {
        ShellExecuteW(None, w!("open"), PCWSTR(target.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

/// Opens the folder holding `path` with the file selected.
pub fn reveal(path: &Path) {
    let args = wide(&format!("/select,\"{}\"", path.display()));
    unsafe {
        ShellExecuteW(None, w!("open"), w!("explorer.exe"), PCWSTR(args.as_ptr()), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

/// Moves a file to the Recycle Bin, where it can still be restored.
pub fn recycle(path: &Path) -> bool {
    // The list of paths ends with an extra null.
    let mut from = wide(&path.to_string_lossy());
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    unsafe { SHFileOperationW(&mut op) == 0 && !op.fAnyOperationsAborted.as_bool() }
}

/// Puts the file itself on the clipboard, so Ctrl+V in a chat app or a
/// folder pastes the video.
pub fn copy_file(owner: HWND, path: &Path) -> bool {
    let mut path16 = wide(&path.to_string_lossy());
    path16.push(0);
    let header = std::mem::size_of::<DROPFILES>();
    unsafe {
        let Ok(mem) = GlobalAlloc(GHND, header + path16.len() * 2) else { return false };
        let ptr = GlobalLock(mem) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(mem));
            return false;
        }
        ptr.cast::<DROPFILES>().write_unaligned(DROPFILES { pFiles: header as u32, pt: POINT::default(), fNC: BOOL(0), fWide: BOOL(1) });
        std::ptr::copy_nonoverlapping(path16.as_ptr() as *const u8, ptr.add(header), path16.len() * 2);
        let _ = GlobalUnlock(mem);
        if OpenClipboard(Some(owner)).is_err() {
            let _ = GlobalFree(Some(mem));
            return false;
        }
        let _ = EmptyClipboard();
        // On success the clipboard owns the memory.
        let ok = SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(mem.0))).is_ok();
        if !ok {
            let _ = GlobalFree(Some(mem));
        }
        let _ = CloseClipboard();
        ok
    }
}

/// Shows the system folder picker. Blocks until the user chooses or cancels.
pub fn pick_folder(owner: HWND) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog.SetOptions(options | FOS_PICKFOLDERS).ok()?;
        let _ = dialog.SetTitle(w!("Choose where clips are saved"));
        dialog.Show(Some(owner)).ok()?;
        let name = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path.map(PathBuf::from)
    }
}

// --------------------------------------------------- starting with Windows

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = w!("Featherclip");

/// The Store version cannot use the registry (Windows keeps a private copy
/// of it for each package), so it asks for the start-up task declared in
/// its package manifest instead.
const STARTUP_TASK: &str = "FeatherclipStartup";

fn startup_task() -> Option<StartupTask> {
    match StartupTask::GetAsync(&HSTRING::from(STARTUP_TASK)).and_then(|found| found.join()) {
        Ok(task) => Some(task),
        Err(e) => {
            log!("the start-up task is not available: {e}");
            None
        }
    }
}

fn task_is_on(state: StartupTaskState) -> bool {
    state == StartupTaskState::Enabled || state == StartupTaskState::EnabledByPolicy
}

pub fn starts_with_windows() -> bool {
    if package_family().is_some() {
        return startup_task().and_then(|task| task.State().ok()).is_some_and(task_is_on);
    }
    let mut size = 0u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, RRF_RT_REG_SZ, None, None, Some(&mut size)) == ERROR_SUCCESS }
}

pub fn set_starts_with_windows(on: bool) -> bool {
    if package_family().is_some() {
        let Some(task) = startup_task() else { return false };
        if !on {
            return task.Disable().is_ok();
        }
        return match task.RequestEnableAsync().and_then(|asked| asked.join()) {
            Ok(state) => {
                log!("start with Windows: Windows answered with state {}", state.0);
                task_is_on(state)
            }
            Err(e) => {
                log!("start with Windows: {e}");
                false
            }
        };
    }
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return false };
            let command = wide(&format!("\"{}\" --tray", exe.display()));
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, REG_SZ.0, Some(command.as_ptr() as *const _), (command.len() * 2) as u32) == ERROR_SUCCESS
        } else {
            let result = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE);
            result == ERROR_SUCCESS || !starts_with_windows()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(fmt_size(6 * 1024 * 1024 + 30_000), "6.0 MB");
        assert_eq!(fmt_size(312 * 1024 * 1024), "312 MB");
        assert_eq!(fmt_size(2_400 * 1024 * 1024), "2.3 GB");
        assert_eq!(fmt_length(29.6), "30 s");
        assert_eq!(fmt_length(125.0), "2 min 05 s");
        assert_eq!(fmt_length(4320.0), "1 h 12 min");
        assert_eq!(fmt_clock(28.9), "0:28");
        assert_eq!(fmt_clock(725.0), "12:05");
        assert_eq!(fmt_clock(3753.0), "1:02:33");
    }
}
