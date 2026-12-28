//! Settings, read from `featherclip.ini` next to the executable.

use std::path::PathBuf;

use crate::util::exe_dir;

#[derive(Clone)]
pub struct Config {
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub clip_seconds: u32,
    /// Output height in pixels; 0 keeps the monitor's resolution.
    pub height: u32,
    /// 0 = primary monitor, 1.. = the Nth monitor.
    pub monitor: u32,
    pub audio: bool,
    pub audio_kbps: u32,
    pub cursor: bool,
    pub sound: bool,
    pub notify: bool,
    pub output_dir: PathBuf,
    pub hotkey_clip: String,
    pub hotkey_record: String,
    /// "auto" or "software".
    pub encoder: String,
}

const TEMPLATE: &str = "\
# Featherclip settings. Restart the app after editing.

# Frames per second to capture.
fps = 60

# Video bitrate in kbit/s. Memory used by the replay buffer is roughly
# bitrate x clip_seconds / 8  (8000 kbit/s x 30 s = about 30 MB).
bitrate_kbps = 8000

# How many seconds the \"save clip\" hotkey reaches back.
clip_seconds = 30

# Output height in pixels (for example 720). 0 keeps the monitor's resolution.
height = 0

# Which monitor to capture: 0 = primary, 1 = first, 2 = second, ...
monitor = 0

# Record what you hear (system audio).
audio = true
audio_kbps = 160

# Draw the mouse cursor into the video.
cursor = true

# Play a sound / show a notification when a clip or recording is saved.
sound = true
notify = true

# Where clips and recordings go. Empty = your Videos\\Featherclip folder.
output_dir =

# Hotkeys. Modifiers: Ctrl, Alt, Shift, Win. Keys: A-Z, 0-9, F1-F24,
# Home, End, Insert, Delete, PageUp, PageDown, Pause, PrintScreen, Space.
hotkey_clip = Ctrl+Shift+F9
hotkey_record = Ctrl+Shift+F10

# auto = GPU encoder (NVENC / Quick Sync / AMF), software = CPU fallback.
encoder = auto
";

impl Default for Config {
    fn default() -> Config {
        Config {
            fps: 60,
            bitrate_kbps: 8000,
            clip_seconds: 30,
            height: 0,
            monitor: 0,
            audio: true,
            audio_kbps: 160,
            cursor: true,
            sound: true,
            notify: true,
            output_dir: default_output_dir(),
            hotkey_clip: "Ctrl+Shift+F9".into(),
            hotkey_record: "Ctrl+Shift+F10".into(),
            encoder: "auto".into(),
        }
    }
}

fn default_output_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(exe_dir);
    home.join("Videos").join("Featherclip")
}

pub fn config_path() -> PathBuf {
    exe_dir().join("featherclip.ini")
}

fn truthy(v: &str) -> bool {
    matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

impl Config {
    /// Loads the settings file, creating it with defaults on first run.
    pub fn load() -> Config {
        let path = config_path();
        match std::fs::read_to_string(&path) {
            Ok(text) => Config::parse(&text),
            Err(_) => {
                let _ = std::fs::write(&path, TEMPLATE);
                Config::default()
            }
        }
    }

    pub fn parse(text: &str) -> Config {
        let mut c = Config::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else { continue };
            let value = value.trim().trim_matches('"');
            let num = value.parse::<u32>().ok();
            match key.trim().to_ascii_lowercase().as_str() {
                "fps" => c.fps = num.unwrap_or(c.fps),
                "bitrate_kbps" => c.bitrate_kbps = num.unwrap_or(c.bitrate_kbps),
                "clip_seconds" => c.clip_seconds = num.unwrap_or(c.clip_seconds),
                "height" => c.height = num.unwrap_or(c.height),
                "monitor" => c.monitor = num.unwrap_or(c.monitor),
                "audio" => c.audio = truthy(value),
                "audio_kbps" => c.audio_kbps = num.unwrap_or(c.audio_kbps),
                "cursor" => c.cursor = truthy(value),
                "sound" => c.sound = truthy(value),
                "notify" => c.notify = truthy(value),
                "output_dir" if !value.is_empty() => c.output_dir = PathBuf::from(value),
                "hotkey_clip" => c.hotkey_clip = value.to_string(),
                "hotkey_record" => c.hotkey_record = value.to_string(),
                "encoder" => c.encoder = value.to_ascii_lowercase(),
                _ => {}
            }
        }
        c.fps = c.fps.clamp(1, 240);
        c.bitrate_kbps = c.bitrate_kbps.clamp(500, 200_000);
        c.clip_seconds = c.clip_seconds.clamp(5, 1200);
        c
    }

    /// Bytes reserved for the video replay buffer.
    pub fn video_ring_bytes(&self) -> usize {
        let per_sec = self.bitrate_kbps as usize * 1000 / 8;
        per_sec * self.clip_seconds as usize * 115 / 100 + (2 << 20)
    }

    /// Bytes reserved for the audio replay buffer.
    pub fn audio_ring_bytes(&self) -> usize {
        self.audio_bitrate() as usize / 8 * (self.clip_seconds as usize + 8) + (64 << 10)
    }

    /// The AAC encoder only accepts 96, 128, 160 or 192 kbit/s.
    pub fn audio_bitrate(&self) -> u32 {
        match self.audio_kbps {
            0..=111 => 96_000,
            112..=143 => 128_000,
            144..=175 => 160_000,
            _ => 192_000,
        }
    }
}

/// Parses "Ctrl+Shift+F9" into (modifier bits, virtual key) for RegisterHotKey.
pub fn parse_hotkey(s: &str) -> Option<(u32, u32)> {
    const MOD_ALT: u32 = 1;
    const MOD_CONTROL: u32 = 2;
    const MOD_SHIFT: u32 = 4;
    const MOD_WIN: u32 = 8;
    let mut mods = 0;
    let mut vk = None;
    for part in s.split('+').map(|p| p.trim().to_ascii_lowercase()) {
        match part.as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "super" => mods |= MOD_WIN,
            "home" => vk = Some(0x24),
            "end" => vk = Some(0x23),
            "insert" | "ins" => vk = Some(0x2D),
            "delete" | "del" => vk = Some(0x2E),
            "pageup" | "pgup" => vk = Some(0x21),
            "pagedown" | "pgdn" => vk = Some(0x22),
            "pause" => vk = Some(0x13),
            "printscreen" | "prtsc" => vk = Some(0x2C),
            "space" => vk = Some(0x20),
            key => {
                let b = key.as_bytes();
                if b.len() == 1 && (b[0].is_ascii_alphanumeric()) {
                    vk = Some(b[0].to_ascii_uppercase() as u32);
                } else if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
                    if (1..=24).contains(&n) {
                        vk = Some(0x70 + n - 1);
                    } else {
                        return None;
                    }
                } else {
                    return None;
                }
            }
        }
    }
    vk.map(|vk| (mods, vk))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_matches_defaults() {
        let parsed = Config::parse(TEMPLATE);
        let d = Config::default();
        assert_eq!(parsed.fps, d.fps);
        assert_eq!(parsed.bitrate_kbps, d.bitrate_kbps);
        assert_eq!(parsed.clip_seconds, d.clip_seconds);
        assert_eq!(parsed.hotkey_clip, d.hotkey_clip);
        assert_eq!(parsed.hotkey_record, d.hotkey_record);
        assert_eq!(parsed.output_dir, d.output_dir);
        assert!(parsed.audio && parsed.cursor && parsed.sound && parsed.notify);
        assert_eq!(parsed.encoder, "auto");
    }

    #[test]
    fn parses_overrides_and_clamps() {
        let c = Config::parse("fps = 999\nheight=720\naudio = no\noutput_dir = \"D:\\Clips\"\n; comment\nbogus line");
        assert_eq!(c.fps, 240);
        assert_eq!(c.height, 720);
        assert!(!c.audio);
        assert_eq!(c.output_dir, PathBuf::from("D:\\Clips"));
    }

    #[test]
    fn hotkeys() {
        assert_eq!(parse_hotkey("Ctrl+Shift+F9"), Some((6, 0x78)));
        assert_eq!(parse_hotkey("alt + f10"), Some((1, 0x79)));
        assert_eq!(parse_hotkey("Win+Alt+G"), Some((9, b'G' as u32)));
        assert_eq!(parse_hotkey("Ctrl+F99"), None);
        assert_eq!(parse_hotkey("Ctrl+Shift"), None);
        assert_eq!(parse_hotkey("Ctrl+Banana"), None);
    }
}
