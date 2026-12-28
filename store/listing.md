# Microsoft Store listing

Everything Partner Center asks for when submitting Featherclip, ready to
paste. The Store name is "Featherclip Recorder"; the app calls itself
Featherclip everywhere else. Build the package and the screenshots with
`store\build.ps1`, passing the identity values from Partner Center's
*Product identity* page and `-DisplayName "Featherclip Recorder"`.

## Product setup

| Field | Value |
| --- | --- |
| Product type | MSIX or PWA app |
| Name to reserve | Featherclip Recorder |
| Price | Free |
| Markets | All |
| Category | Utilities & tools |
| Privacy policy URL | https://github.com/ChamathShyamantha/featherclip/blob/main/PRIVACY.md (the repository must be public for this address to open) |
| Website | https://github.com/ChamathShyamantha/featherclip |
| Developed by (Store listing, optional) | Psy Labs |
| Support contact | https://github.com/ChamathShyamantha/featherclip/issues |

## Age rating questionnaire

App type: utility. It contains no violence, sexual content, gambling,
profanity, drug references or user-to-user communication, does not share the
user's location, and has no purchases. Expected rating: suitable for all ages.

## Package

Upload `target\store\Featherclip_<version>_x64.msix`. Device family: Windows
desktop. Minimum Windows version: Windows 10, version 2004 (build 19041).

## Restricted capability: runFullTrust

Partner Center asks why the package uses `runFullTrust`:

> Featherclip is a classic Win32 desktop application written in Rust and
> packaged as MSIX. It needs full trust to capture the screen with DXGI
> Desktop Duplication, capture system sound with WASAPI loopback, encode
> video with the Media Foundation hardware encoder, register global
> hotkeys, show a notification area icon and write MP4 files to the folder
> the user chooses. It makes no network connections.

## Notes for certification

> No account or sign-in is needed. Start Featherclip and its window opens on
> the Replay page while a small widget appears at the right edge of the
> screen. Wait a few seconds, then choose "Save the last 30 s" (or press
> Ctrl+Shift+F9): a clip is written to Videos\Featherclip and listed on the
> Clips page. "Start recording" (Ctrl+Shift+F10) records until it is chosen
> again. The two switches under the round gauge turn instant replay and the
> widget on and off; with instant replay off, "Save" is replaced by "Turn on
> instant replay" and recording still works. Closing the window leaves
> Featherclip running in the notification area; right-click its icon and
> choose Quit to end it. Featherclip uses the graphics card's H.264 encoder
> when there is one and a software encoder otherwise, so it also works in a
> virtual machine.

## Store listing (English)

**Short description**

Save the last 30 seconds of your game or screen with one key, using very
little memory.

**Description**

Featherclip is a game clipper and screen recorder built to stay out of your
way. It keeps the last 30 seconds of your screen in memory, and one key
press turns them into an MP4 you can share. Nothing is written to your disk
until you ask.

It is a small native app written in Rust: a download of well under a
megabyte and a few percent of one processor core, because your graphics card
does the encoding. Its memory follows what the replay buffer holds: a few
tens of megabytes plus the buffer, which is at most 36 MB at the default
settings. If you only record, switch instant replay off and Featherclip
idles at a few megabytes until you press record.

What you get

- Save the last 30 seconds with Ctrl+Shift+F9, or only the last 10 or 15.
- Record for as long as you like with Ctrl+Shift+F10. Recordings go straight
  to disk, so length costs no memory.
- A floating widget shows that the replay buffer is running and gives you
  save and record buttons. It never appears in your clips.
- Instant replay and the widget each have a switch on the front page and in
  the tray menu, so you only run the parts you use.
- The window shows how much memory Featherclip is using, the same figure
  Task Manager shows.
- A Clips page lists everything you saved, with play, copy, show in folder
  and delete. Copy puts the file on the clipboard, ready to paste into a chat.
- Settings show what each choice costs in memory and file size before you
  save it, including how many seconds fit under a 10 MB upload limit.
- Records whatever is on your screen: any game, windowed or borderless, and
  the desktop.
- Game sound and everything else your PC plays is recorded with the picture.

What it does not do

- No account, no sign-in, no ads.
- No internet connection at all. Your clips stay on your PC.
- Nothing is injected into your games.

Good to know

- Games in exclusive fullscreen cover the widget. The hotkeys still work.
- Featherclip uses your graphics card's H.264 encoder when it has one and
  falls back to a software encoder when it does not.
- It records one screen at a time; choose which in Settings.

**What's new in this version**

First release on the Microsoft Store.

**Product features** (one per line in Partner Center)

- Save the last 30 seconds with one key
- Record until you stop, straight to disk
- Floating widget that never appears in your clips
- Switch instant replay off and it idles at a few megabytes
- Hardware H.264 encoding with a software fallback
- Copy a clip to the clipboard and paste it into a chat
- See the memory and file size cost of every setting
- No account, no ads, no internet connection

**Search terms** (up to seven)

screen recorder, game clips, instant replay, clipping, gameplay recorder,
replay buffer, record screen

**Screenshots** (from `target\store\listing`)

1. `replay.png`: Save what just happened
2. `replay-recording.png`: Record until you stop
   (`replay-off.png` shows instant replay switched off, if a fifth is wanted)
3. `clips.png`: Everything you saved, ready to share
4. `settings.png`: See what each setting costs before you save it

**System requirements**

| | Minimum | Recommended |
| --- | --- | --- |
| Windows | Windows 10 version 2004, 64-bit | Windows 11 |
| Graphics | DirectX 11 | A graphics card with an H.264 encoder |
| Memory | 4 GB | 8 GB |
