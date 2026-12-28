//! Clock, logging and small Win32 helpers shared by every module.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX, PROCESS_MEMORY_COUNTERS_EX2};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::GetCurrentProcess;

/// One second in the 100 ns units used for every timestamp in the app.
pub const SEC: i64 = 10_000_000;

static FREQ: AtomicI64 = AtomicI64::new(SEC);
static BASE: AtomicI64 = AtomicI64::new(0);
static LOG: Mutex<Option<File>> = Mutex::new(None);

pub fn init_clock() {
    let mut f = 0i64;
    unsafe {
        let _ = QueryPerformanceFrequency(&mut f);
    }
    if f > 0 {
        FREQ.store(f, Ordering::Relaxed);
    }
    BASE.store(qpc_100ns(), Ordering::Relaxed);
}

/// The performance counter in 100 ns units (the same scale WASAPI reports).
pub fn qpc_100ns() -> i64 {
    let mut c = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
    }
    let f = FREQ.load(Ordering::Relaxed);
    if f == SEC {
        c
    } else {
        ((c as i128) * (SEC as i128) / (f as i128)) as i64
    }
}

/// Time since the app started, in 100 ns units.
pub fn now() -> i64 {
    qpc_100ns() - BASE.load(Ordering::Relaxed)
}

/// Converts a raw 100 ns performance-counter value to app time.
pub fn from_qpc(q: i64) -> i64 {
    q - BASE.load(Ordering::Relaxed)
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The package family name when Featherclip runs as an installed package
/// (the Microsoft Store version); `None` for a plain exe.
pub fn package_family() -> Option<&'static str> {
    static FAMILY: OnceLock<Option<String>> = OnceLock::new();
    FAMILY
        .get_or_init(|| unsafe {
            use windows::Win32::Foundation::ERROR_SUCCESS;
            use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFamilyName;
            let mut name = [0u16; 128];
            let mut len = name.len() as u32;
            if GetCurrentPackageFamilyName(&mut len, Some(windows::core::PWSTR(name.as_mut_ptr()))) != ERROR_SUCCESS {
                return None;
            }
            // `len` counts the terminating null.
            Some(String::from_utf16_lossy(&name[..(len as usize).saturating_sub(1)]))
        })
        .as_deref()
}

/// Where the settings file and the log live. A plain exe keeps them beside
/// itself. An installed package cannot write to its own folder, so it uses
/// the data folder Windows gives it (and removes on uninstall).
pub fn data_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        if let (Some(family), Some(local)) = (package_family(), std::env::var_os("LOCALAPPDATA")) {
            let dir = PathBuf::from(local).join("Packages").join(family).join("LocalState");
            if std::fs::create_dir_all(&dir).is_ok() {
                return dir;
            }
        }
        exe_dir()
    })
    .clone()
}

/// Starts the log file afresh. Only the copy that holds the single-instance
/// lock calls this, so a second launch cannot wipe the first one's log.
pub fn init_log() {
    *LOG.lock().unwrap() = File::create(data_dir().join("featherclip.log")).ok();
}

pub fn log_line(s: &str) {
    let line = format!("[{:9.3}] {}\n", now() as f64 / SEC as f64, s);
    let _ = std::io::stderr().write_all(line.as_bytes());
    if let Some(f) = LOG.lock().unwrap().as_mut() {
        let _ = f.write_all(line.as_bytes());
    }
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::util::log_line(&format!($($arg)*)) };
}

/// Null-terminated UTF-16 copy of `s`.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Local time as `2026-12-28 14-03-22`, safe for file names.
pub fn timestamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}-{:02}-{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

/// How much memory this process is using, three ways.
pub struct Memory {
    /// Everything of ours that is in RAM, including Windows' own code that
    /// other programs share with us.
    pub working_set: usize,
    /// The part of that which is ours alone. This is the "Memory" column of
    /// Task Manager, so it is the figure the app shows.
    pub in_use: usize,
    /// Memory promised to us whether or not it is in RAM ("Commit size").
    pub committed: usize,
}

pub fn memory_usage() -> Memory {
    unsafe {
        // The newer, longer form adds the private working set. A Windows
        // that does not know it turns the size down and gets the older one,
        // which is the same structure cut short.
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX2::default();
        for size in [std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>(), std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>()] {
            pmc = PROCESS_MEMORY_COUNTERS_EX2 { cb: size as u32, ..Default::default() };
            if GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc as *mut _ as *mut PROCESS_MEMORY_COUNTERS, size as u32).is_ok() {
                break;
            }
        }
        let in_use = if pmc.PrivateWorkingSetSize > 0 { pmc.PrivateWorkingSetSize } else { pmc.WorkingSetSize };
        Memory { working_set: pmc.WorkingSetSize, in_use, committed: pmc.PrivateUsage }
    }
}

/// CPU time (kernel + user) this process has used, in seconds.
pub fn cpu_seconds() -> f64 {
    use windows::Win32::Foundation::FILETIME;
    let (mut created, mut exited, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        let _ = windows::Win32::System::Threading::GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user);
    }
    let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
    (ticks(kernel) + ticks(user)) as f64 / SEC as f64
}

pub fn mb(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// File name and base address of the module containing `addr`.
unsafe fn module_of(addr: usize) -> Option<(String, usize)> {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW};
    let mut module = HMODULE::default();
    // FROM_ADDRESS | UNCHANGED_REFCOUNT
    GetModuleHandleExW(4 | 2, windows::core::PCWSTR(addr as *const u16), &mut module).ok()?;
    let mut buf = [0u16; 260];
    let len = GetModuleFileNameW(Some(module), &mut buf) as usize;
    let path = String::from_utf16_lossy(&buf[..len]);
    let name = path.rsplit('\\').next().unwrap_or("").to_string();
    Some((name, module.0 as usize))
}

unsafe extern "system" fn on_crash(info: *const windows::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS) -> i32 {
    let record = &*(*info).ExceptionRecord;
    let addr = record.ExceptionAddress as usize;
    let place = match module_of(addr) {
        Some((name, base)) => format!("{name}+{:#x}", addr - base),
        None => format!("{addr:#x}"),
    };
    log_line(&format!(
        "CRASH: exception {:#010x} at {place} on thread {}",
        record.ExceptionCode.0 as u32,
        windows::Win32::System::Threading::GetCurrentThreadId()
    ));
    // Return addresses still on the stack give a rough idea of the call chain.
    let stack = (*(*info).ContextRecord).Rsp as *const usize;
    let mut shown = 0;
    for i in 0..400 {
        let value = *stack.add(i);
        if let Some((name, base)) = module_of(value) {
            log_line(&format!("  stack: {name}+{:#x}", value - base));
            shown += 1;
            if shown >= 24 {
                break;
            }
        }
    }
    0 // let Windows carry on with its normal crash handling
}

/// Writes details of a crash to the log before the process dies.
pub fn install_crash_logger() {
    unsafe {
        windows::Win32::System::Diagnostics::Debug::SetUnhandledExceptionFilter(Some(on_crash));
    }
}

/// Ends the process immediately, without running library unload code.
pub fn exit(code: u32) -> ! {
    unsafe {
        let _ = windows::Win32::System::Threading::TerminateProcess(GetCurrentProcess(), code);
    }
    std::process::exit(code as i32)
}
