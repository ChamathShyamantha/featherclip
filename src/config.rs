//! Settings, read from `featherclip.ini` next to the executable (or, for the
//! Microsoft Store version, in the app's data folder).

use std::path::PathBuf;

use crate::util::{data_dir, exe_dir};

#[derive(Clone, PartialEq)]
pub struct Config {
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub clip_seconds: u32,
    /// Instant replay: keep the last `clip_seconds` ready to save. When
    /// off, nothing is captured until a recording starts.
    pub replay: bool,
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
    /// Show the small always-on-top status widget.
    pub overlay: bool,
    /// Where the widget was last dragged to, in screen pixels.
    pub overlay_pos: Option<(i32, i32)>,
}

impl Config {
    /// The settings file for these values, with a comment on every setting.
    pub fn render(&self) -> String {
        let yes = |b: bool| if b { "true" } else { "false" };
        let default_dir = self.output_dir == default_output_dir();
        format!(
            "\
# Featherclip settings. The app writes this file; edit it only while the app
# is closed.

# Frames per second to capture.
fps = {fps}

# Video bitrate in kbit/s. A full replay buffer holds at most about
# bitrate x clip_seconds / 8  (8000 kbit/s x 30 s = about 30 MB); a quiet
# screen needs far less.
bitrate_kbps = {bitrate}

# Instant replay: keep the last clip_seconds in memory, ready to save.
# false = capture only runs while you record, which costs the least.
replay = {replay}

# How many seconds the \"save clip\" hotkey reaches back.
clip_seconds = {seconds}

# Output height in pixels (for example 720). 0 keeps the monitor's resolution.
height = {height}

# Which monitor to capture: 0 = primary, 1 = first, 2 = second, ...
monitor = {monitor}

# Record what you hear (system audio).
audio = {audio}
audio_kbps = {audio_kbps}

# Draw the mouse cursor into the video.
cursor = {cursor}

# Play a sound / show a notification when a clip or recording is saved.
sound = {sound}
notify = {notify}

# Where clips and recordings go. Empty = your Videos\\Featherclip folder.
output_dir = {dir}

# Hotkeys. Modifiers: Ctrl, Alt, Shift, Win. Keys: A-Z, 0-9, F1-F24,
# Home, End, Insert, Delete, PageUp, PageDown, Pause, PrintScreen, Space.
hotkey_clip = {hotkey_clip}
hotkey_record = {hotkey_record}

# auto = GPU encoder (NVENC / Quick Sync / AMF), software = CPU fallback.
encoder = {encoder}

# The small status widget that floats above other windows. It is never
# captured, so it does not appear in clips.
overlay = {overlay}
overlay_pos = {overlay_pos}
",
            fps = self.fps,
            bitrate = self.bitrate_kbps,
            seconds = self.clip_seconds,
            replay = yes(self.replay),
            height = self.height,
            monitor = self.monitor,
            audio = yes(self.audio),
            audio_kbps = self.audio_kbps,
            cursor = yes(self.cursor),
            sound = yes(self.sound),
            notify = yes(self.notify),
            dir = if default_dir { String::new() } else { self.output_dir.to_string_lossy().to_string() },
            hotkey_clip = self.hotkey_clip,
            hotkey_record = self.hotkey_record,
            encoder = self.encoder,
            overlay = yes(self.overlay),
            overlay_pos = self.overlay_pos.map(|(x, y)| format!("{x}, {y}")).unwrap_or_default(),
        )
    }

    /// Writes the settings file next to the executable.
    pub fn save(&self) -> std::io::Result<()> {
        std::fs::write(config_path(), self.render())
    }
}

impl Default for Config {
    fn default() -> Config {
        Config {
            fps: 60,
            bitrate_kbps: 8000,
            clip_seconds: 30,
            replay: true,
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
            overlay: true,
            overlay_pos: None,
        }
    }
}

fn default_output_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(exe_dir);
    home.join("Videos").join("Featherclip")
}

pub fn config_path() -> PathBuf {
    data_dir().join("featherclip.ini")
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
                let cfg = Config::default();
                let _ = cfg.save();
                cfg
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
                "replay" => c.replay = truthy(value),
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
                "overlay" => c.overlay = truthy(value),
                "overlay_pos" => {
                    c.overlay_pos = value.split_once(',').and_then(|(x, y)| Some((x.trim().parse().ok()?, y.trim().parse().ok()?)));
                }
                _ => {}
            }
        }
        c.fps = c.fps.clamp(1, 240);
        c.bitrate_kbps = c.bitrate_kbps.clamp(500, 200_000);
        c.clip_seconds = c.clip_seconds.clamp(5, 1200);
        c
    }

    /// The most the video replay buffer may hold, in bytes.
    pub fn video_ring_bytes(&self) -> usize {
        let per_sec = self.bitrate_kbps as usize * 1000 / 8;
        per_sec * self.clip_seconds as usize * 115 / 100 + (2 << 20)
    }

    /// The most the audio replay buffer may hold, in bytes.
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
    fn default_file_matches_defaults() {
        let d = Config::default();
        assert!(Config::parse(&d.render()) == d);
    }

    #[test]
    fn saved_settings_read_back_the_same() {
        let c = Config {
            fps: 120,
            bitrate_kbps: 16000,
            clip_seconds: 120,
            replay: false,
            height: 720,
            monitor: 2,
            audio: false,
            audio_kbps: 96,
            cursor: false,
            sound: false,
            notify: false,
            output_dir: PathBuf::from("D:\\Clips\\My games"),
            hotkey_clip: "Alt+F1".into(),
            hotkey_record: "Ctrl+Alt+R".into(),
            encoder: "software".into(),
            overlay: false,
            overlay_pos: Some((-1200, 40)),
        };
        assert!(Config::parse(&c.render()) == c);
    }

    #[test]
    fn parses_overrides_and_clamps() {
        let c = Config::parse("fps = 999\nheight=720\naudio = no\noutput_dir = \"D:\\Clips\"\n; comment\nbogus line");
        assert!(c.replay, "a file from an older version keeps instant replay on");
        assert!(!Config::parse("replay = off").replay);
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
