# Featherclip

A featherweight game clipper and screen recorder for Windows, written in Rust.

Featherclip sits in the system tray and keeps the last 30 seconds of your screen
in memory as already-compressed video. Press a hotkey and those seconds are
written to an MP4. Press another to record for as long as you like.

It is built around one goal: **use as little RAM as possible.**

- One 390 KB executable. No installer, no runtime, no ffmpeg, no bundled browser.
- The only dependency is the `windows` crate (bindings to the Windows API).
- Frames never leave the GPU: capture, colour conversion, scaling and H.264
  encoding all happen on the graphics card.
- The replay buffer stores *encoded* video in a fixed-size ring, so its memory
  use has a hard ceiling that you choose.

## Hotkeys

| Hotkey | Action |
| --- | --- |
| `Ctrl+Shift+F9` | Save the last 30 seconds as a clip |
| `Ctrl+Shift+F10` | Start / stop a recording |

Clips and recordings go to `Videos\Featherclip`, named after the program that
was in the foreground, for example `eldenring clip 2026-12-28 21-04-11.mp4`.

Left- or right-click the tray icon for a menu with the same actions, the clips
folder, the settings file, the log and the current memory use. The icon turns
red while a recording is running.

## Memory and CPU

Measured on Windows 11 with an RTX 3060 Ti, capturing 1920x1080 at 60 fps with
the default settings:

| | |
| --- | --- |
| Executable | 0.39 MB |
| Working set shortly after start | about 10 MB |
| Working set after the buffer has filled (quiet desktop) | 18 - 25 MB |
| Replay buffer, worst case | 30 MB (8000 kbit/s x 30 s) |
| Committed memory | about 145 MB |
| CPU per captured frame | 1 - 3 ms |

Some notes on reading these numbers honestly:

- **The replay buffer is the part you control.** It needs about
  `bitrate x seconds / 8` bytes once the picture is busy enough to use the full
  bitrate, which a game will be. Halve the bitrate or the length and the buffer
  halves. A quiet desktop uses a fraction of it.
- **Committed memory is mostly the graphics driver.** Any program that creates
  a Direct3D device and a hardware encoder loads the vendor's driver components
  into its own process, and no amount of application code can remove them. On
  the test machine 36 MB of the 145 MB is the reserved replay buffer and most
  of the rest is the driver.
- **CPU scales with how often the screen changes.** Frames that did not change
  are not encoded at all, so an idle desktop costs close to nothing. At a
  steady 60 fps expect roughly 10 - 20 % of a single core.
- The software encoder fallback is far heavier (about 140 MB and 19 ms of CPU
  per 1080p frame). It exists so the app still works without a hardware
  encoder, not because it is a good idea.

## Settings

Settings live in `featherclip.ini` next to the executable. The file is created
with comments on first run; restart the app after editing it.

| Setting | Default | Meaning |
| --- | --- | --- |
| `fps` | `60` | Frames per second to capture |
| `bitrate_kbps` | `8000` | Video bitrate |
| `clip_seconds` | `30` | How far back the clip hotkey reaches |
| `height` | `0` | Output height (for example `720`); `0` keeps the monitor's resolution |
| `monitor` | `0` | `0` = primary, `1` = first, `2` = second, ... |
| `audio` | `true` | Record what you hear |
| `audio_kbps` | `160` | AAC bitrate: 96, 128, 160 or 192 |
| `cursor` | `true` | Draw the mouse cursor into the video |
| `sound` / `notify` | `true` | Beep / show a notification when something is saved |
| `output_dir` | *(empty)* | Where files go; empty means `Videos\Featherclip` |
| `hotkey_clip` | `Ctrl+Shift+F9` | Save-clip hotkey |
| `hotkey_record` | `Ctrl+Shift+F10` | Record hotkey |
| `encoder` | `auto` | `auto` = GPU encoder, `software` = CPU fallback |

To use the least memory: lower `bitrate_kbps`, shorten `clip_seconds`, or set
`height = 720`.

To start Featherclip with Windows, put a shortcut to `featherclip.exe` in the
folder that opens when you run `shell:startup`.

## How it works

```
Desktop Duplication ──> D3D11 video processor ──> hardware H.264 encoder ──┐
   (GPU texture)         (BGRA -> NV12, scale)     (NVENC / QSV / AMF)     │
                                                                           ├──> ring buffer ──> MP4 clip
WASAPI loopback ──────────────────────────────────> AAC encoder ───────────┤
   (system audio)                                                          └──> MP4 recording
```

- **Capture** uses DXGI Desktop Duplication. Windows hands over the desktop as
  a GPU texture and reports when nothing changed, so idle frames are skipped.
- **Conversion** to NV12 (BT.709), with optional scaling and letterboxing, runs
  in the D3D11 video processor.
- **Encoding** uses the Media Foundation hardware H.264 encoder for whichever
  GPU drives the monitor, set up for low latency, no B-frames and a keyframe
  every two seconds.
- **The ring buffer** holds encoded packets in one fixed allocation and evicts
  the oldest by size and by age. Saving a clip copies out everything from the
  first keyframe inside the window.
- **The MP4 writer** is hand-written (about 600 lines). Clips are written with
  the index first so they start playing instantly when shared; recordings are
  streamed to disk and get their index when they stop.
- **Audio** is captured with WASAPI loopback on the same clock as the video,
  with silence filled in so sound and picture stay in step.

The source is small enough to read in one sitting:

| File | Purpose |
| --- | --- |
| `src/main.rs` | Start-up, single-instance check, threads |
| `src/capture.rs` | Desktop Duplication, cursor, colour conversion |
| `src/encoder.rs` | H.264 encoder (hardware, with software fallback) |
| `src/video.rs` | Frame pacing and the capture loop |
| `src/audio.rs` | WASAPI loopback and AAC |
| `src/ring.rs` | The replay buffer |
| `src/mp4.rs` | MP4 writer |
| `src/app.rs` | Shared state, saving clips, recordings |
| `src/tray.rs` | Tray icon, menu, hotkeys |
| `src/config.rs` | Settings file |
| `src/util.rs` | Clock, log, crash logger |

## Building

You need:

- [Rust](https://rustup.rs) (stable, `x86_64-pc-windows-msvc`)
- Visual Studio Build Tools with the *Desktop development with C++* workload
  (the MSVC linker and the Windows SDK)

```powershell
cargo build --release
```

The result is `target\release\featherclip.exe`. It is statically linked, so it
can be copied to any Windows 10 or 11 PC on its own.

If the build fails with `link.exe not found`, run it from the *x64 Native Tools
Command Prompt*, which puts the linker on the path.

```powershell
cargo test --release
```

runs the unit tests (ring buffer, MP4 layout, H.264 parsing, settings, tray
icon). Two hidden flags exercise the real pipeline without the tray:
`featherclip.exe --test-clip 10` captures for ten seconds and saves a clip, and
`--test-rec 10` does the same with a recording. Both write a line with memory
and CPU use to `featherclip.log`.

Other programs can trigger the tray commands by posting `WM_COMMAND` to the
window with class `FeatherclipTray`: `100` saves a clip, `101` starts or stops
a recording.

## Limitations

- Windows 10 and 11, 64-bit only.
- Captures one whole monitor. There is no window or region capture yet.
- Tested on an NVIDIA card at 1080p on the desktop. It has not yet been tested
  across a range of games, on AMD or Intel encoders, or with several monitors.
  If a game in exclusive fullscreen gives a black clip, switch it to borderless.
- HDR displays are captured as SDR and may look washed out.
- Files have a variable frame rate, because unchanged frames are skipped. Most
  players and sites are fine with that; some editors prefer constant frame rate.
- A recording only becomes playable once it is stopped. If the app is killed or
  the PC loses power mid-recording, that file is lost. (Clips are not affected,
  and a normal Windows shutdown finishes the recording first.)
- Audio is everything you hear. There is no microphone or per-app audio yet.
- Protected video (DRM) and the secure desktop (UAC prompts, lock screen)
  cannot be captured.
- Clips larger than 4 GB are refused.

## Roadmap

- In-game overlay
- Microphone and per-application audio
- Window capture
- HEVC / AV1
- A settings window
- Crash-safe recordings

## License

MIT. See [LICENSE](LICENSE).
