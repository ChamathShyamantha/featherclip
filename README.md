# Featherclip

A featherweight game clipper and screen recorder for Windows, written in Rust.

![The Featherclip window: a round vessel of liquid showing 21 of 30 seconds buffered, with switches for instant replay and the floating widget under it, beside buttons to save a clip and start a recording](docs/window.png)

Featherclip sits in the system tray and keeps the last 30 seconds of your screen
in memory as already-compressed video. Press a hotkey and those seconds are
written to an MP4. Press another to record for as long as you like.

It is built around one goal: **use as little RAM as possible.**

- One 700 KB executable. No installer, no runtime, no ffmpeg, no bundled browser.
- The only dependencies are the `windows` crates (bindings to the Windows API).
- Frames never leave the GPU: capture, colour conversion, scaling and H.264
  encoding all happen on the graphics card.
- The replay buffer stores *encoded* video and takes only what that video
  weighs: a few megabytes on a quiet screen, more in a busy game, and never
  more than a ceiling that you choose.
- Instant replay has an off switch. With it off nothing is captured or encoded
  until you record, and Featherclip idles at a few megabytes.
- The window is drawn with Direct2D, not a web view, and exists only while it
  is open. Close it and the recorder carries on in the tray at the same size
  as before.

## Download

Get `featherclip.exe` from the
[latest release](https://github.com/ChamathShyamantha/featherclip/releases/latest)
and run it. There is nothing to install: keep the file wherever you like. It
needs 64-bit Windows 10 (version 2004 or later) or Windows 11.

The exe is not code-signed, so the first time you run it Windows may show
"Windows protected your PC". Choose *More info*, then *Run anyway*.

## What it does that clippers usually do not

- **It shows you that it is working.** The vessel fills as the replay buffer
  fills, so you can see at a glance that the last 30 seconds are there to save.
  It turns warm while a recording is running.
- **It records whatever is on the screen.** Games, the desktop, a browser, a
  file manager: there is no list of supported games and nothing has to be
  launched through it.
- **It works with any graphics card that has an H.264 encoder** (NVIDIA, AMD
  or Intel), and falls back to the CPU when there is none.
- **You choose how much to keep at the moment you save**: all of the buffer,
  or only the last 10, 15, 30 or 60 seconds.
- **A clip goes straight into a chat.** Copy puts the file itself on the
  clipboard, so Ctrl+V in Discord (or any app that takes files) uploads it.
- **It tells you what your settings cost** before you save them: how much
  memory the buffer can take, how big a full clip will be, and how many
  seconds fit under a 10 MB upload limit.
- **The widget never appears in your clips.** Windows is told to leave it out
  of every screen capture, including Featherclip's own.
- **You can switch the parts you do not use off, from the front page.** Not
  everyone wants clipping, and not everyone wants a widget: each has a switch
  under the vessel and in the tray menu, and each acts at once.
- **No account, no ads, nothing sent anywhere.** It never injects anything
  into a game either: it reads the finished picture from Windows.

## The window

Start `featherclip.exe` and the window opens. Closing it leaves Featherclip
running in the tray; click the tray icon to bring it back. Starting it a
second time opens the window of the copy that is already running.

- **Replay** has the vessel, a button to save the buffer (or only the last few
  seconds of it), a button to start and stop a recording, and the newest file
  with buttons to play it, copy it or show it in its folder. Under the vessel
  are two switches, *Instant replay* and *Floating widget*, and the amount of
  memory Featherclip is using, counted the way Task Manager counts it.
- **Clips** lists everything in the clips folder, newest first, with length,
  size and age. Each row can be played, copied, shown in its folder or moved
  to the Recycle Bin.
- **Settings** covers quality, frame rate, picture size, replay length, instant
  replay, sound, the mouse pointer, the widget, notifications, starting with
  Windows, the two shortcuts and the clips folder. It also says who makes
  Featherclip, with a link that opens in your browser. Changes that only affect behaviour apply at
  once; changes to the picture restart capture, and the window says which it
  will be before you save.

Everything works from the keyboard as well: Tab moves between controls, Enter
or Space presses one, Esc closes the window.

## Instant replay, on or off

Instant replay is the clipping half of Featherclip: it captures all the time
so that the last 30 seconds are there when something happens. If you only
ever record, switch it off, on the Replay page, in the tray menu or in
Settings. Featherclip then lets go of the screen, the encoder, the sound
device and the replay buffer, and does nothing at all until you start a
recording. Capture wakes up for the recording (about a tenth of a second on
the test machine) and goes back to sleep when it stops. Switching instant
replay back on starts the buffer filling from empty.

## The widget

![The widget: a small pill showing seconds buffered, the time recorded, or a short message](docs/widget.png)

A small pill that floats above other windows. It shows how many seconds are
buffered, or how long the recording has been running, and confirms each save.
Point at it and three buttons slide out: save a clip, start or stop a
recording, open the window. Drag it anywhere; it remembers where you left it.
It can be switched off on the Replay page, in the tray menu or in Settings.
With instant replay off it reads "Ready" and offers recording only.

## Hotkeys

| Hotkey | Action |
| --- | --- |
| `Ctrl+Shift+F9` | Save the last 30 seconds as a clip |
| `Ctrl+Shift+F10` | Start / stop a recording |

Clips and recordings go to `Videos\Featherclip`, named after the program that
was in the foreground, for example `nightfall clip 2026-12-28 21-04-11.mp4`.

Both shortcuts can be changed in Settings. Right-click the tray icon for a menu
with the same actions, the switches for instant replay and the widget, the
clips folder, the log and the current memory use. The icon turns red while a
recording is running.

## Memory and CPU

"Memory" below is the figure Task Manager shows in its Memory column (the
private working set). Featherclip shows the same figure under the vessel and
in the tray menu, so the two can be checked against each other.

Measured with 0.2.2 on Windows 11 with an RTX 3060 Ti, capturing 1920x1080 at
60 fps with the default settings, with an editor and a browser on the screen:

| | Memory |
| --- | --- |
| Executable | 0.7 MB |
| Instant replay off, in the tray | 2 - 5 MB |
| Instant replay off, window open | 9 - 13 MB |
| Recording, with instant replay off | 36 MB |
| Instant replay on, in the tray, widget off | 19 - 21 MB once settled, 37 MB in the first seconds |
| Instant replay on, window open, widget off | 17 - 20 MB once settled, 46 MB just after it opens |
| Instant replay on, window open, widget on | 27 - 28 MB once settled |
| Instant replay on, never trimmed | 33 - 45 MB |
| The replay buffer, part of the rows above | 2 - 8 MB on that screen, at most 36 MB |
| CPU per captured frame | about 3 ms |
| CPU to draw the window | under 1 ms per frame of the vessel's ripple, 30 times a second, and only while the window is in front |

Some notes on reading these numbers honestly:

- **None of this was measured in a game.** A still desktop compresses to a
  fraction of the bitrate; a busy game uses most of it. The buffer then holds
  about `bitrate x seconds / 8` bytes: 30 MB at the default 8000 kbit/s and 30
  seconds, 120 MB at the Max quality setting. Add that to the rows above in
  place of the 2 - 8 MB. Halve the bitrate or the length and it halves.
- **Settled and never trimmed.** A few seconds after it starts, after its
  window closes and after each save, the tray app asks Windows to take back
  the memory it is not using, and it stays near the settled figure from then
  on. The "never trimmed" row is the self-test (`--test-clip`), which does not
  do that: 45 MB after a minute, 33 MB for the rest of an eight-minute run at
  the Max quality setting.
- **Memory follows the buffer, not its ceiling.** Up to 0.2.1 the buffer was
  one block of its full size, and Windows counted it page by page as the write
  position moved through it. Memory crept up to the ceiling whatever was on
  the screen (to about 150 MB within six minutes at Max quality), and the
  window reported the whole working set, a larger number than Task Manager's.
  Both are fixed in 0.2.2.
- **Committed memory is mostly the graphics driver.** Any program that creates
  a Direct3D device and a hardware encoder loads the vendor's driver
  components into its own process. Committed memory is 110 - 135 MB while
  capturing (about 180 MB with the window open) and 16 MB with instant replay
  off and the window closed.
- **CPU scales with how often the screen changes.** Frames that did not change
  are not encoded at all, so an idle desktop costs close to nothing, and with
  instant replay off nothing is captured at all. At a steady 60 fps expect
  roughly 10 - 20 % of a single core.
- **The window costs nothing when it is closed.** Everything it draws with is
  created when it opens and freed when it closes. The widget is drawn on the
  CPU and redraws once a second.
- The software encoder fallback is far heavier in memory and in CPU (about
  19 ms per 1080p frame). It exists so the app still works without a hardware
  encoder, not because it is a good idea.

## Settings

Everything below can be changed in the Settings page of the window, apart
from `audio_kbps` and `encoder`. The settings are kept in `featherclip.ini`
next to the executable, with comments; if you edit the file by hand, restart
the app afterwards.

| Setting | Default | Meaning |
| --- | --- | --- |
| `fps` | `60` | Frames per second to capture |
| `bitrate_kbps` | `8000` | Video bitrate |
| `clip_seconds` | `30` | How far back the clip hotkey reaches |
| `replay` | `true` | Instant replay. `false` = capture only runs while you record |
| `height` | `0` | Output height (for example `720`); `0` keeps the monitor's resolution |
| `monitor` | `0` | `0` = primary, `1` = first, `2` = second, ... |
| `audio` | `true` | Record what you hear |
| `audio_kbps` | `160` | AAC bitrate: 96, 128, 160 or 192 |
| `cursor` | `true` | Draw the mouse cursor into the video |
| `sound` / `notify` | `true` | Beep / show a notification when something is saved |
| `overlay` | `true` | Show the floating widget |
| `overlay_pos` | *(empty)* | Where the widget was last dragged to, as `x, y` |
| `output_dir` | *(empty)* | Where files go; empty means `Videos\Featherclip` |
| `hotkey_clip` | `Ctrl+Shift+F9` | Save-clip hotkey |
| `hotkey_record` | `Ctrl+Shift+F10` | Record hotkey |
| `encoder` | `auto` | `auto` = GPU encoder, `software` = CPU fallback |

To use the least memory: switch instant replay off if you only record. If
you clip, lower `bitrate_kbps` or shorten `clip_seconds`; both shrink what a
full buffer can hold.

*Start with Windows* in Settings adds Featherclip to your sign-in programs. It
then starts with `--tray`, which keeps the window closed.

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
- **The replay buffer** holds encoded packets end to end in 1 MB blocks. A
  block is taken when the newest packet needs room and given back to Windows
  as soon as the last packet in it has aged out, so the buffer's memory
  follows the video it holds rather than the most it may hold. The oldest
  packets go first, by size and by age. Saving a clip copies out everything
  from the first keyframe inside the window.
- **The MP4 writer** is hand-written (about 600 lines). Clips are written with
  the index first so they start playing instantly when shared; recordings are
  streamed to disk and get their index when they stop.
- **Audio** is captured with WASAPI loopback on the same clock as the video,
  with silence filled in so sound and picture stay in step.

The source is small enough to read in one sitting:

| File | Purpose |
| --- | --- |
| `build.rs` | Puts the icon and the file details into the exe |
| `src/main.rs` | Start-up, single-instance check, threads |
| `src/capture.rs` | Desktop Duplication, cursor, colour conversion |
| `src/encoder.rs` | H.264 encoder (hardware, with software fallback) |
| `src/video.rs` | Frame pacing and the capture loop |
| `src/audio.rs` | WASAPI loopback and AAC |
| `src/ring.rs` | The replay buffer |
| `src/mp4.rs` | MP4 writer |
| `src/app.rs` | Shared state, saving clips, recordings |
| `src/tray.rs` | Tray icon, menu, hotkeys, and every command the user can give |
| `src/gfx.rs` | Direct2D and DirectWrite drawing: colours, text, glass and liquid |
| `src/ui.rs` | The window: Replay, Clips and Settings |
| `src/overlay.rs` | The floating widget |
| `src/library.rs` | The clips folder: listing, lengths, copy, Recycle Bin, start with Windows |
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
icon, widget buttons). A few hidden flags help with development:

- `featherclip.exe --test-clip 10` captures for ten seconds and saves a clip,
  and `--test-rec 10` does the same with a recording, both without the tray.
  Each writes a line with memory and CPU use to `featherclip.log`.
- `featherclip.exe --ui-shot <folder>` draws every page of the window and
  every state of the widget to PNG files with sample data, without opening
  anything. The pictures in this file were made that way.
- `featherclip.exe --icon assets\featherclip.ico` draws the icon the exe
  carries. Run it and build again if the feather changes.
- `featherclip.exe --dev` runs a build beside the copy you use every day.
  Give it its own folder, so it has its own settings, and its own shortcuts.

Other programs can trigger the tray commands by posting `WM_COMMAND` to the
window with class `FeatherclipTray`: `100` saves a clip, `101` starts or stops
a recording, `106` opens the window, `107` switches instant replay and `108`
the widget.

### Microsoft Store package

```powershell
.\store\build.ps1
```

packs the release build into `target\store\Featherclip_<version>_x64.msix`
and draws the listing screenshots. It needs `makeappx.exe` and `makepri.exe`
from the Windows SDK and no certificate, because the Store signs the package.
Run without arguments it makes a test package; for an upload, pass the
`-Identity`, `-Publisher` and `-PublisherName` values from Partner Center's
*Product identity* page. The text for the listing is in
[store/listing.md](store/listing.md) and the privacy policy in
[PRIVACY.md](PRIVACY.md).

The same exe runs both ways. Installed as a package it differs in two places:

- Windows does not let a package write to its own folder, so the settings and
  the log live in the package's data folder
  (`%LOCALAPPDATA%\Packages\<package>\LocalState`) and go when the app is
  uninstalled.
- *Start with Windows* switches on the start-up task declared in
  [store/AppxManifest.xml](store/AppxManifest.xml) instead of writing to the
  registry. The app draws its own package icons
  (`featherclip.exe --store-art <folder>`).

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
- The widget is an ordinary always-on-top window. A game in exclusive
  fullscreen covers it; in borderless or windowed mode it stays visible.
- Saving "only the last 10 s" starts at the key frame before that point, so
  the clip can be up to two seconds longer than asked.
- There is no trimming or re-compressing yet: to get a clip under an upload
  limit, save a shorter one or lower the quality beforehand.
- The window has one size and does not resize.
- Protected video (DRM) and the secure desktop (UAC prompts, lock screen)
  cannot be captured.
- Clips larger than 4 GB are refused.
- Each time capture starts again (instant replay switched on, or a recording
  started while it is off) the process is left holding about four more
  handles. They appear to belong to the graphics driver's encoder. Memory does
  not grow with them, and they go when Featherclip is restarted.

## Roadmap

- Trim a clip and export it to fit under a size limit
- Separate audio tracks: game, voice chat, microphone
- Crash-safe recordings
- Thumbnails in the clip list
- Window capture
- HEVC / AV1

## Made by

[Psy Labs](https://www.chamathshyamantha.online/). The same link is on the
Settings page of the app.

## License

MIT. See [LICENSE](LICENSE).
