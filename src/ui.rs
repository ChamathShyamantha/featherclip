//! The app window: the replay vessel, the clip list and the settings.
//!
//! It is drawn from scratch every frame with Direct2D. Nothing here exists
//! while the window is closed: opening it builds everything, closing it
//! frees everything, and the recorder carries on in the tray either way.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use windows::core::{w, Interface, BOOL, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D_SIZE_F, D2D_SIZE_U};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{Saved, Shared, IDLE};
use crate::config::{parse_hotkey, Config};
use crate::gfx::*;
use crate::library::{self, fmt_age, fmt_clock, fmt_length, fmt_size, Clip, DurationCache};
use crate::overlay;
use crate::tray::{self, Command};
use crate::util::{data_dir, memory_usage, now, package_family, wide, SEC};

const WIDTH: f32 = 980.0;
const HEIGHT: f32 = 640.0;
const BAR: f32 = 70.0;
/// Where the vessel sits on the Replay page: centre x, centre y, radius.
const VESSEL_AT: (f32, f32, f32) = (236.0, 296.0, 150.0);
const VESSEL: Rect = rect(VESSEL_AT.0 - VESSEL_AT.2, VESSEL_AT.1 - VESSEL_AT.2, 2.0 * VESSEL_AT.2, 2.0 * VESSEL_AT.2);
const TIMER_ANIMATE: usize = 1;
const TIMER_TICK: usize = 2;
const WM_MOUSELEAVE: u32 = 0x02A3;

const TITLE: Font = display(23.0, 600);
const HEADING: Font = display(19.0, 600);
const LABEL: Font = text(14.0, 500);
const BODY: Font = text(13.5, 400);
const SMALL: Font = text(12.5, 400);

// Widget ids. The top byte is left free for animation channels.
const NAV: u32 = 0x100;
const WIN_MINIMIZE: u32 = 0x200;
const WIN_CLOSE: u32 = 0x201;
const SAVE: u32 = 0x300;
const SAVE_SHORT: u32 = 0x310;
const RECORD: u32 = 0x320;
const LATEST: u32 = 0x330;
const QUICK_REPLAY: u32 = 0x340;
const QUICK_WIDGET: u32 = 0x350;
const REPLAY_ON: u32 = 0x360;
const OPEN_FOLDER: u32 = 0x400;
const SET_QUALITY: u32 = 0x500;
const SET_FPS: u32 = 0x520;
const SET_SIZE: u32 = 0x540;
const SET_LENGTH: u32 = 0x560;
const SET_SCREEN: u32 = 0x580;
const SET_TOGGLE: u32 = 0x5A0;
const SET_HOTKEY: u32 = 0x5C0;
const SET_FOLDER: u32 = 0x5D0;
const SET_APPLY: u32 = 0x5E0;
const SET_DISCARD: u32 = 0x5E1;
const SET_LOG: u32 = 0x5E2;
const SET_SITE: u32 = 0x5E3;

/// Who makes Featherclip, and where to find them.
const MAKER: &str = "Psy Labs";
const MAKER_SITE: &str = "https://www.chamathshyamantha.online/";
/// The address as the button shows it, so it is plain where the link goes.
const MAKER_SITE_LABEL: &str = "chamathshyamantha.online";
const ROW: u32 = 0x1_0000;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Page {
    Replay,
    Clips,
    Settings,
}

/// What the recorder is doing, sampled once per frame.
#[derive(Clone, Default)]
struct Snapshot {
    buffered: f64,
    recording: Option<f64>,
    capturing: bool,
    /// "1920 x 1080 at 60 fps", or what went wrong.
    picture: String,
    memory: usize,
    buffer_bytes: usize,
    /// Instant replay is switched on.
    replay: bool,
    /// Nothing is being captured, and that is as asked.
    quiet: bool,
    /// A recording has been asked for and capture is waking up for it.
    pending: bool,
    /// The floating widget is switched on.
    widget: bool,
}

/// Things that have to happen after the frame, once nothing is borrowed:
/// most of them make Windows send this window more messages.
enum After {
    Command(Command),
    Close,
    Minimize,
    PickFolder,
    Play(PathBuf),
    Reveal(PathBuf),
    Copy(PathBuf),
    Recycle(PathBuf),
    OpenPath(PathBuf),
    /// Opens a web page in the user's browser.
    OpenLink(&'static str),
    Autostart(bool),
}

#[derive(Clone, Copy)]
enum Kind {
    /// The liquid: the one thing on a page the user is most likely to want.
    Primary,
    /// Stops a recording.
    Stop,
    Glass,
}

struct Touch {
    hot: bool,
    clicked: bool,
    focused: bool,
    /// Eased 0..1 while the pointer is over the control.
    glow: f32,
    /// Eased 0..1 while it is held down.
    press: f32,
}

pub struct Ui {
    hwnd: HWND,
    shared: Arc<Shared>,
    gfx: Rc<Gfx>,
    target: Option<ID2D1HwndRenderTarget>,
    painter: Option<Painter>,
    /// The next frame has to redraw everything, not just the vessel.
    full: bool,
    /// The vessel's surface is the only thing in motion.
    rippling: bool,
    scale: f32,
    /// True when Windows is drawing blurred glass behind the window.
    see_through: bool,
    demo: bool,

    mouse: (f32, f32),
    inside: bool,
    down: bool,
    pressed: bool,
    released: bool,
    wheel: f32,
    active: u32,
    focus: u32,
    keyboard: bool,
    activate: bool,
    order: Vec<u32>,
    hits: Vec<Rect>,
    clip_to: Option<Rect>,

    values: HashMap<u32, f32>,
    moving: bool,
    last_frame: i64,
    dt: f32,
    time: f32,
    still: bool,
    foreground: bool,

    page: Page,
    snap: Snapshot,
    level: f32,
    splash: f32,
    clips: Vec<Clip>,
    cache: DurationCache,
    clips_at: i64,
    scroll: f32,
    draft: Config,
    autostart: bool,
    /// Which shortcut is waiting for a key press: 0 = save, 1 = record.
    binding: Option<usize>,
    message: Option<(bool, String, i64)>,
    tip: Option<(String, Rect)>,
    hover: (u32, i64),
    after: Vec<After>,
}

thread_local! {
    static STATE: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

fn key(id: u32, channel: u32) -> u32 {
    id | (channel << 24)
}

impl Ui {
    fn new(hwnd: HWND, shared: Arc<Shared>, gfx: Rc<Gfx>, page: Page) -> Ui {
        let draft = shared.settings();
        Ui {
            hwnd,
            shared,
            gfx,
            target: None,
            painter: None,
            full: true,
            rippling: false,
            scale: 1.0,
            see_through: false,
            demo: false,
            mouse: (0.0, 0.0),
            inside: false,
            down: false,
            pressed: false,
            released: false,
            wheel: 0.0,
            active: 0,
            focus: 0,
            keyboard: false,
            activate: false,
            order: Vec::new(),
            hits: Vec::new(),
            clip_to: None,
            values: HashMap::new(),
            moving: false,
            last_frame: 0,
            dt: 0.0,
            time: 0.0,
            still: false,
            foreground: true,
            page,
            snap: Snapshot::default(),
            level: -1.0,
            splash: 0.0,
            clips: Vec::new(),
            cache: DurationCache::new(),
            clips_at: i64::MIN,
            scroll: 0.0,
            draft,
            autostart: library::starts_with_windows(),
            binding: None,
            message: None,
            tip: None,
            hover: (0, 0),
            after: Vec::new(),
        }
    }

    // ------------------------------------------------------------ plumbing

    fn ease(&mut self, key: u32, target: f32, speed: f32) -> f32 {
        let dt = if self.still { 1.0 } else { self.dt };
        let value = self.values.entry(key).or_insert(target);
        let next = *value + (target - *value) * (1.0 - (-dt * speed).exp());
        if (target - next).abs() < 0.003 {
            *value = target;
        } else {
            *value = next;
            self.moving = true;
        }
        *value
    }

    /// Registers a control for this frame and reports what the pointer and
    /// keyboard are doing to it.
    fn touch(&mut self, id: u32, r: Rect) -> Touch {
        self.hits.push(r);
        self.order.push(id);
        let (x, y) = self.mouse;
        let visible = self.clip_to.map(|c| c.contains(x, y)).unwrap_or(true);
        let over = self.inside && visible && self.binding.is_none() && r.contains(x, y);
        let hot = over && (self.active == 0 || self.active == id);
        if hot && self.pressed {
            self.active = id;
            self.focus = id;
            self.keyboard = false;
        }
        let mut clicked = self.released && self.active == id && over;
        if self.activate && self.focus == id {
            self.activate = false;
            clicked = true;
        }
        let held = self.active == id && self.down && over;
        Touch { hot, clicked, focused: self.keyboard && self.focus == id, glow: self.ease(key(id, 1), hot as u8 as f32, 16.0), press: self.ease(key(id, 2), held as u8 as f32, 34.0) }
    }

    fn focus_ring(&self, p: &Painter, r: Rect, radius: f32) {
        p.round_stroke(r.inset(-3.5), radius + 3.5, AQUA, 2.0);
    }

    fn say(&mut self, ok: bool, text: &str) {
        self.message = Some((ok, text.to_string(), now() + 3 * SEC));
    }

    fn refresh(&mut self) {
        if self.demo {
            return;
        }
        let shared = &self.shared;
        let (buffered, buffer_bytes) = shared.buffered();
        let params = shared.video_params.lock().unwrap().clone();
        let picture = match &params {
            Some(v) => format!("Capturing {} \u{00D7} {} at {} fps", v.width, v.height, v.fps),
            None => {
                let status = shared.status.lock().unwrap().clone();
                if status == "starting" {
                    "Starting capture".to_string()
                } else {
                    status
                }
            }
        };
        self.snap = Snapshot {
            buffered,
            recording: shared.recording_seconds(),
            capturing: params.is_some(),
            quiet: params.is_none() && picture == IDLE,
            picture,
            memory: memory_usage().in_use,
            buffer_bytes,
            replay: shared.replay(),
            pending: shared.recording_pending(),
            widget: shared.live.read().unwrap().overlay,
        };
        if now() - self.clips_at > 2 * SEC {
            self.reload_clips();
        }
    }

    fn reload_clips(&mut self) {
        let dir = self.shared.live.read().unwrap().output_dir.clone();
        self.clips = library::list(&dir, &mut self.cache);
        self.clips_at = now();
    }

    // ------------------------------------------------------------- widgets

    fn button(&mut self, p: &Painter, id: u32, r: Rect, label: &str, kind: Kind, hint: Option<&str>) -> bool {
        let t = self.touch(id, r);
        let body = r.inset(t.press * 1.5);
        let radius = body.h / 2.0;
        let ink = match kind {
            Kind::Primary | Kind::Stop => {
                let (c0, c1) = if matches!(kind, Kind::Primary) { (AQUA, PERI) } else { (SUNSET, EMBER) };
                p.round(body.inset(-3.0 * t.glow), radius + 3.0, c0.a(0.16 * t.glow));
                p.liquid(body, radius, c0.mix(FOAM, 0.14 * t.glow), c1.mix(FOAM, 0.10 * t.glow), t.glow);
                if t.glow > 0.01 {
                    // Light follows the pointer across the surface.
                    p.mask_round(body, radius, 1.0);
                    p.glow(self.mouse.0, self.mouse.1, 110.0, 110.0, FOAM.a(0.34 * t.glow));
                    p.unmask();
                }
                ABYSS
            }
            Kind::Glass => {
                p.glass(body, radius, 1.0 + 1.4 * t.glow);
                FOAM
            }
        };
        let font = if body.h >= 46.0 { display(16.0, 600) } else { text(13.5, 600) };
        match hint {
            Some(hint) => {
                p.text(label, rect(body.x + 24.0, body.y, body.w - 48.0, body.h), font, ink, Align::Left);
                let hint_font = display(12.5, 500);
                let w = p.measure(hint, hint_font) + 20.0;
                let chip = rect(body.right() - w - 12.0, body.cy() - 13.0, w, 26.0);
                p.round(chip, 13.0, if matches!(kind, Kind::Glass) { FOAM.a(0.10) } else { ABYSS.a(0.20) });
                p.text(hint, chip, hint_font, ink.a(0.86), Align::Center);
            }
            None => p.text(label, body, font, ink, Align::Center),
        }
        if t.focused {
            self.focus_ring(p, r, r.h / 2.0);
        }
        t.clicked
    }

    fn icon_button(&mut self, p: &Painter, id: u32, r: Rect, glyph: &str, tip: &str, tint: Rgba) -> bool {
        let t = self.touch(id, r);
        p.round(r, r.h / 2.0, tint.a(0.05 + 0.15 * t.glow));
        p.round_stroke(r.inset(0.5), r.h / 2.0, FOAM.a(0.10 + 0.16 * t.glow), 1.0);
        p.text(glyph, r, icon(r.h * 0.40), tint.a(0.72 + 0.28 * t.glow), Align::Center);
        if t.focused {
            self.focus_ring(p, r, r.h / 2.0);
        }
        self.hint(id, t.hot, tip, r);
        t.clicked
    }

    /// Shows `tip` once the pointer has rested on control `id` for a moment.
    fn hint(&mut self, id: u32, hot: bool, tip: &str, r: Rect) {
        if hot {
            let time = now();
            if self.hover.0 != id {
                self.hover = (id, time);
            }
            if time - self.hover.1 > SEC / 2 {
                self.tip = Some((tip.to_string(), r));
            } else {
                self.moving = true;
            }
        } else if self.hover.0 == id {
            self.hover = (0, 0);
        }
    }

    /// A row of choices with a drop of glass that slides to the chosen one,
    /// stretching as it goes.
    fn segmented(&mut self, p: &Painter, id: u32, r: Rect, labels: &[String], selected: usize) -> Option<usize> {
        let radius = r.h / 2.0;
        p.round(r, radius, ABYSS.a(0.46));
        p.round_stroke_grad(r.inset(0.5), radius, FOAM.a(0.04), FOAM.a(0.20), (0.0, 0.0), (0.0, 1.0), 1.0);
        let step = (r.w - 6.0) / labels.len() as f32;
        let lead = self.ease(key(id, 3), selected as f32, 26.0);
        let trail = self.ease(key(id, 4), selected as f32, 12.0);
        let drop = rect(r.x + 3.0 + lead.min(trail) * step, r.y + 3.0, ((lead - trail).abs() + 1.0) * step, r.h - 6.0);
        p.round(drop, drop.h / 2.0, FOAM.a(0.15));
        p.round_grad(drop, drop.h / 2.0, FOAM.a(0.16), FOAM.a(0.0), (0.0, 0.0), (0.0, 0.7));
        p.round_stroke_grad(drop.inset(0.5), drop.h / 2.0, FOAM.a(0.50), FOAM.a(0.08), (0.0, 0.0), (0.8, 1.0), 1.0);
        let mut picked = None;
        for (i, label) in labels.iter().enumerate() {
            let cell = rect(r.x + 3.0 + i as f32 * step, r.y, step, r.h);
            let t = self.touch(id + 1 + i as u32, cell);
            let weight = if i == selected { 600 } else { 500 };
            p.text(label, cell, text(13.0, weight), FOAM.a(if i == selected { 1.0 } else { 0.58 + 0.34 * t.glow }), Align::Center);
            if t.focused {
                self.focus_ring(p, cell.inset(4.0), radius);
            }
            if t.clicked {
                picked = Some(i);
            }
        }
        picked
    }

    /// `segmented` over named values; a value that matches none of them
    /// (set by hand in the settings file) shows up as "Custom".
    fn choice(&mut self, p: &Painter, id: u32, r: Rect, options: &[(&str, u32)], value: u32) -> Option<u32> {
        let mut labels: Vec<String> = options.iter().map(|o| o.0.to_string()).collect();
        let mut values: Vec<u32> = options.iter().map(|o| o.1).collect();
        if !values.contains(&value) {
            labels.push("Custom".into());
            values.push(value);
        }
        let selected = values.iter().position(|v| *v == value).unwrap_or(0);
        self.segmented(p, id, r, &labels, selected).map(|i| values[i])
    }

    fn toggle(&mut self, p: &Painter, id: u32, r: Rect, on: bool) -> bool {
        let t = self.touch(id, r);
        self.toggle_art(p, id, r, on, t.glow);
        if t.focused {
            self.focus_ring(p, r, r.h / 2.0);
        }
        t.clicked
    }

    /// An on/off switch with its name beside it, for the ones that act the
    /// moment they are clicked. The whole pill is the target.
    fn switch(&mut self, p: &Painter, id: u32, r: Rect, label: &str, on: bool, tip: &str) -> bool {
        let t = self.touch(id, r);
        let lit = self.ease(key(id, 5), on as u8 as f32, 14.0);
        let body = r.inset(t.press * 1.5);
        p.glass(body, body.h / 2.0, 0.9 + 1.2 * t.glow);
        p.text(label, rect(body.x + 20.0, body.y, body.w - 86.0, body.h), LABEL, FOAM.a(0.60 + 0.34 * lit), Align::Left);
        self.toggle_art(p, id, rect(body.right() - 13.0 - 46.0, body.cy() - 13.0, 46.0, 26.0), on, t.glow);
        if t.focused {
            self.focus_ring(p, r, r.h / 2.0);
        }
        self.hint(id, t.hot, tip, r);
        t.clicked
    }

    fn toggle_art(&mut self, p: &Painter, id: u32, r: Rect, on: bool, glow: f32) {
        let lead = self.ease(key(id, 3), on as u8 as f32, 26.0);
        let trail = self.ease(key(id, 4), on as u8 as f32, 12.0);
        let radius = r.h / 2.0;
        p.round(r, radius, FOAM.a(0.10 + 0.05 * glow));
        let fill = lead.max(trail);
        if fill > 0.0 {
            p.round_grad(r, radius, AQUA.a(fill), PERI.a(fill), (0.0, 0.0), (1.0, 1.0));
        }
        p.round_stroke_grad(r.inset(0.5), radius, FOAM.a(0.34), FOAM.a(0.08), (0.0, 0.0), (0.8, 1.0), 1.0);
        let knob = r.h - 6.0;
        let travel = r.w - 6.0 - knob;
        let thumb = rect(r.x + 3.0 + lead.min(trail) * travel, r.y + 3.0, (lead - trail).abs() * travel + knob, knob);
        p.round(thumb, knob / 2.0, FOAM);
    }

    // -------------------------------------------------------------- frame

    /// Draws the window and consumes the input that arrived since the last
    /// frame. With `only` set, nothing outside that rectangle is touched:
    /// the vessel's surface moves all the time, the rest of the window
    /// almost never, and redrawing all of it for a ripple would waste CPU.
    fn frame(&mut self, p: &Painter, only: Option<Rect>) {
        let time = now();
        self.dt = if self.last_frame == 0 { 0.0 } else { ((time - self.last_frame) as f32 / SEC as f32).clamp(0.0, 0.05) };
        self.last_frame = time;
        self.time += self.dt;
        self.rippling = false;
        if let Some(only) = only {
            // Nothing but the surface has changed since the last full frame.
            let warm = self.values.get(&key(1, 5)).copied().unwrap_or(0.0);
            p.clip(only);
            self.backdrop(p, warm);
            self.vessel(p, warm);
            p.unclip();
            return;
        }
        self.moving = false;
        self.tip = None;
        self.hits.clear();
        let previous = std::mem::take(&mut self.order);
        self.refresh();

        let warm = self.ease(key(1, 5), self.snap.recording.is_some() as u8 as f32, 5.0);
        self.backdrop(p, warm);

        self.top_bar(p);
        match self.page {
            Page::Replay => self.replay(p, warm),
            Page::Clips => self.clip_list(p),
            Page::Settings => self.settings(p),
        }
        self.layers(p);

        if self.released {
            self.active = 0;
        }
        (self.pressed, self.released, self.activate, self.wheel) = (false, false, false, 0.0);
        // If the focused control is gone (another page), start over.
        if self.focus != 0 && !self.order.contains(&self.focus) && !previous.is_empty() {
            self.focus = 0;
        }
    }

    fn backdrop(&self, p: &Painter, warm: f32) {
        p.clear(ABYSS.a(if self.see_through { 0.70 } else { 1.0 }));
        // Two currents of colour moving under the glass.
        p.glow(120.0, 600.0, 560.0, 460.0, AQUA.mix(EMBER, warm).a(0.24));
        p.glow(920.0, 30.0, 560.0, 400.0, PERI.mix(SUNSET, warm * 0.6).a(0.26));
    }

    fn top_bar(&mut self, p: &Painter) {
        feather(p, 30.0, 20.0, 1.0);
        p.text("Featherclip", rect(70.0, 16.0, 150.0, 38.0), display(19.0, 600), FOAM, Align::Left);

        let pages = [Page::Replay, Page::Clips, Page::Settings];
        let labels = ["Replay".to_string(), "Clips".to_string(), "Settings".to_string()];
        let selected = pages.iter().position(|page| *page == self.page).unwrap_or(0);
        if let Some(i) = self.segmented(p, NAV, rect(WIDTH / 2.0 - 156.0, 16.0, 312.0, 38.0), &labels, selected) {
            self.page = pages[i];
            self.scroll = 0.0;
            self.binding = None;
        }

        if self.icon_button(p, WIN_MINIMIZE, rect(WIDTH - 104.0, 17.0, 36.0, 36.0), IC_MINIMIZE, "Minimize", FOAM) {
            self.after.push(After::Minimize);
        }
        if self.icon_button(p, WIN_CLOSE, rect(WIDTH - 60.0, 17.0, 36.0, 36.0), IC_CLOSE, "Close the window. Featherclip keeps running in the tray", FOAM) {
            self.after.push(After::Close);
        }
    }

    /// Message pill and tooltip, drawn over everything else.
    fn layers(&mut self, p: &Painter) {
        if let Some((ok, text_, until)) = self.message.clone() {
            let left = (until - now()) as f32 / SEC as f32;
            if left <= 0.0 {
                self.message = None;
            } else {
                self.moving = true;
                let fade = (left / 0.35).min(1.0).min(((3.0 - left) / 0.2).max(0.0));
                let font = text(13.5, 500);
                let w = p.measure(&text_, font) + 62.0;
                let r = rect((WIDTH - w) / 2.0, HEIGHT - 52.0 + (1.0 - fade) * 10.0, w, 40.0);
                let tint = if ok { AQUA } else { AMBER };
                p.round(r.inset(-2.0), 22.0, rgb(0).a(0.20 * fade));
                p.round(r, 20.0, ABYSS.a(0.94 * fade));
                p.round_grad(r, 20.0, tint.a(0.22 * fade), tint.a(0.0), (0.0, 0.0), (0.6, 0.0));
                p.round_stroke_grad(r.inset(0.5), 20.0, FOAM.a(0.40 * fade), FOAM.a(0.08 * fade), (0.0, 0.0), (0.9, 1.0), 1.0);
                p.text(if ok { IC_CHECK } else { IC_WARNING }, rect(r.x + 14.0, r.y, 22.0, r.h), icon(14.0), tint.a(fade), Align::Center);
                p.text(&text_, rect(r.x + 42.0, r.y, r.w - 52.0, r.h), font, FOAM.a(fade), Align::Left);
            }
        }
        if let Some((tip, at)) = self.tip.take() {
            let w = p.measure(&tip, SMALL) + 22.0;
            let x = (at.cx() - w / 2.0).clamp(10.0, WIDTH - w - 10.0);
            let y = if at.bottom() + 40.0 > HEIGHT { at.y - 36.0 } else { at.bottom() + 8.0 };
            let r = rect(x, y, w, 28.0);
            p.round(r, 9.0, ABYSS.a(0.96));
            p.round_stroke(r.inset(0.5), 9.0, FOAM.a(0.22), 1.0);
            p.text(&tip, r, SMALL, FOAM.a(0.92), Align::Center);
        }
    }

    // -------------------------------------------------------------- replay

    fn vessel(&mut self, p: &Painter, warm: f32) {
        let (cx, cy, r) = VESSEL_AT;
        let capacity = self.shared.cfg.clip_seconds as f32;
        let target = (self.snap.buffered as f32 / capacity.max(1.0)).clamp(0.0, 1.0);
        if self.level < 0.0 {
            self.level = target;
        }
        self.level += (target - self.level) * (1.0 - (-self.dt * 3.0).exp());
        if (target - self.level).abs() > 0.002 {
            self.rippling = true;
        }
        if self.splash > 0.004 {
            self.splash *= (-self.dt * 2.4).exp();
            self.moving = true;
        } else {
            self.splash = 0.0;
        }
        // The surface only moves while the window is in front, so an open
        // window on a second monitor costs nothing while you play.
        if self.foreground && !self.still && self.level > 0.01 {
            self.rippling = true;
        }
        let (top, bottom) = (AQUA.mix(SUNSET, warm), PERI.mix(EMBER, warm));

        p.glow(cx, cy + r * 0.25, r * 1.55, r * 1.45, top.a(0.15));
        if self.splash > 0.0 {
            p.circle_stroke(cx, cy, r + (1.0 - self.splash) * 46.0, top.a(self.splash * 0.55), 2.0);
        }
        p.circle(cx, cy, r, ABYSS.a(0.52));

        let surface = cy + r - 2.0 * r * self.level;
        let swell = if self.level > 0.01 { 4.5 + 16.0 * self.splash } else { 0.0 };
        let t = self.time;
        // The liquid is the part of the circle under a wavy line. Walking
        // round the upper half of the rim and pulling each point down to
        // the surface gives its outline without any masking.
        const STEPS: usize = 72;
        let edge = |f: &dyn Fn(f32) -> f32| -> Vec<(f32, f32, bool)> {
            (0..=STEPS)
                .map(|i| {
                    let angle = std::f32::consts::PI * (1.0 - i as f32 / STEPS as f32);
                    let (x, half) = (cx + r * angle.cos(), r * angle.sin());
                    let y = surface + f(x);
                    (x, y.clamp(cy - half, cy + half), y > cy - half && y < cy + half)
                })
                .collect()
        };
        let body = |edge: &[(f32, f32, bool)]| {
            p.path(|sink| unsafe {
                sink.BeginFigure(v2(edge[0].0, edge[0].1), D2D1_FIGURE_BEGIN_FILLED);
                for point in &edge[1..] {
                    sink.AddLine(v2(point.0, point.1));
                }
                // Back along the bottom of the rim.
                sink.AddArc(&D2D1_ARC_SEGMENT { point: v2(cx - r, cy), size: D2D_SIZE_F { width: r, height: r }, rotationAngle: 0.0, sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE, arcSize: D2D1_ARC_SIZE_SMALL });
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            })
        };
        let back = edge(&|x| swell * 0.8 * (x * 0.021 + t * 1.25 + 1.7).sin() + swell * 0.4 * (x * 0.043 - t * 0.8).sin() - 5.0);
        let front = edge(&|x| swell * (x * 0.017 - t * 1.5).sin() + swell * 0.35 * (x * 0.052 + t * 1.1).sin());
        // An empty vessel is empty: no film of liquid along the bottom.
        let wet = self.level > 0.004;
        if let Some(back) = body(&back).filter(|_| wet) {
            p.fill_path(&back, bottom.a(0.42));
        }
        if let (Some(liquid), Some(brush)) = (body(&front).filter(|_| wet), p.linear(&[(0.0, top), (1.0, bottom)], (cx, surface - 6.0), (cx, cy + r))) {
            p.fill_path_with(&liquid, &brush);
        }
        // A bright line where the liquid meets the air (not along the glass).
        if let Some(line) = p.path(|sink| unsafe {
            let mut drawing = false;
            for pair in front.windows(2) {
                let free = pair[0].2 || pair[1].2;
                if free && !drawing {
                    sink.BeginFigure(v2(pair[0].0, pair[0].1), D2D1_FIGURE_BEGIN_HOLLOW);
                }
                if free {
                    sink.AddLine(v2(pair[1].0, pair[1].1));
                } else if drawing {
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                }
                drawing = free;
            }
            if drawing {
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
            }
        }) {
            if wet {
                p.stroke_path(&line, FOAM.a(0.55), 1.2);
            }
        }
        // Depth at the bottom, daylight at the top.
        p.glow_in_circle((cx, cy, r), cx, cy + r * 1.15, r * 1.25, r * 0.85, ABYSS.a(0.50));
        p.glow_in_circle((cx, cy, r), cx - r * 0.2, cy - r * 1.02, r * 0.95, r * 0.62, FOAM.a(0.17));

        let ring = rect(cx - r, cy - r, 2.0 * r, 2.0 * r);
        p.round_stroke_grad(ring.inset(0.75), r, FOAM.a(0.62), FOAM.a(0.07), (0.15, 0.0), (0.8, 1.0), 1.5);
        let arc = |from: f32, to: f32, radius: f32| {
            let at = |deg: f32| v2(cx + radius * deg.to_radians().cos(), cy + radius * deg.to_radians().sin());
            p.path(|sink| unsafe {
                sink.BeginFigure(at(from), D2D1_FIGURE_BEGIN_HOLLOW);
                sink.AddArc(&D2D1_ARC_SEGMENT { point: at(to), size: D2D_SIZE_F { width: radius, height: radius }, rotationAngle: 0.0, sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE, arcSize: D2D1_ARC_SIZE_SMALL });
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
            })
        };
        if let Some(shine) = arc(205.0, 248.0, r - 11.0) {
            p.stroke_path(&shine, FOAM.a(0.50), 3.2);
        }
        if let Some(shine) = arc(256.0, 262.0, r - 11.0) {
            p.stroke_path(&shine, FOAM.a(0.38), 3.2);
        }

        // The reading. Above the surface it is light on dark; below, dark
        // on the liquid, so it stays legible at any level.
        let (big, caption) = match (self.snap.recording, self.snap.capturing) {
            (Some(seconds), _) => (fmt_clock(seconds), "recording".to_string()),
            (None, _) if self.snap.pending => ("0:00".to_string(), "starting the recording".to_string()),
            (None, _) if !self.snap.replay => ("Off".to_string(), "instant replay".to_string()),
            (None, true) => (fmt_clock(self.snap.buffered), if self.level > 0.97 { "ready to save".to_string() } else { "buffered so far".to_string() }),
            (None, false) => ("0:00".to_string(), "not capturing yet".to_string()),
        };
        let reading = |ink: Rgba, soft: f32| {
            p.text(&big, rect(cx - r, cy - 58.0, 2.0 * r, 76.0), display(68.0, 300), ink, Align::Center);
            p.text(&caption, rect(cx - r, cy + 22.0, 2.0 * r, 24.0), text(14.5, 500), ink.a(soft), Align::Center);
        };
        p.clip(rect(cx - r, cy - r, 2.0 * r, (surface - (cy - r)).max(0.0)));
        reading(FOAM, 0.74);
        p.unclip();
        p.clip(rect(cx - r, surface, 2.0 * r, (cy + r - surface).max(0.0)));
        reading(ABYSS, 0.80);
        p.unclip();
    }

    fn replay(&mut self, p: &Painter, warm: f32) {
        let live = self.shared.settings();
        let capacity = self.shared.cfg.clip_seconds;
        let (cx, cy, r) = VESSEL_AT;
        self.vessel(p, warm);
        let calm = self.snap.capturing || self.snap.quiet;
        p.text(&self.snap.picture, rect(cx - 210.0, cy + r + 22.0, 420.0, 22.0), text(14.0, 500), if calm { FOAM.a(0.88) } else { AMBER }, Align::Center);
        // The figure Task Manager shows for Featherclip, so the two agree.
        let memory = if self.snap.buffer_bytes > 0 {
            format!("{} of memory in use, {} of it the replay buffer", fmt_size(self.snap.memory as u64), fmt_size(self.snap.buffer_bytes as u64))
        } else {
            format!("{} of memory in use", fmt_size(self.snap.memory as u64))
        };
        p.text(&memory, rect(cx - 210.0, cy + r + 45.0, 420.0, 20.0), SMALL, FOAM.a(0.56), Align::Center);

        // The two things people most want to switch off, one click from
        // the front page. Both act at once.
        let y = cy + r + 88.0;
        let (replay, widget) = (self.snap.replay, self.snap.widget);
        let tip = format!("Keeps the last {} ready to save as a clip. Off, nothing is captured until you record", fmt_length(capacity as f64));
        if self.switch(p, QUICK_REPLAY, rect(cx - 210.0, y, 204.0, 46.0), "Instant replay", replay, &tip) {
            self.after.push(After::Command(Command::SetReplay(!replay)));
        }
        if self.switch(p, QUICK_WIDGET, rect(cx + 6.0, y, 204.0, 46.0), "Floating widget", widget, "The small pill that floats over your game. It never shows up in clips") {
            self.after.push(After::Command(Command::SetWidget(!widget)));
        }

        // Save a clip.
        let card = rect(476.0, 90.0, 472.0, 224.0);
        p.glass(card, 26.0, 1.0);
        let inner = rect(card.x + 26.0, card.y, card.w - 52.0, card.h);
        let mut shorter: Vec<u32> = [10, 15, 30, 60, 120].into_iter().filter(|s| *s < capacity).collect();
        shorter.drain(..shorter.len().saturating_sub(3));
        if !replay {
            p.text("Instant replay is off", rect(inner.x, card.y + 20.0, inner.w, 32.0), TITLE, FOAM, Align::Left);
            p.text("Nothing is captured until you record, so Featherclip sits idle.", rect(inner.x, card.y + 54.0, inner.w, 22.0), BODY, FOAM.a(0.62), Align::Left);
            if self.button(p, REPLAY_ON, rect(inner.x, card.y + 92.0, inner.w, 56.0), "Turn on instant replay", Kind::Primary, None) {
                self.after.push(After::Command(Command::SetReplay(true)));
            }
            p.text(&format!("Then {} saves the last {} at any moment.", live.hotkey_clip, fmt_length(capacity as f64)), rect(inner.x, card.y + 166.0, inner.w, 34.0), BODY, FOAM.a(0.62), Align::Left);
            shorter.clear();
        } else {
            p.text("Save what just happened", rect(inner.x, card.y + 20.0, inner.w, 32.0), TITLE, FOAM, Align::Left);
            p.text(&format!("The last {} go to your clips folder as an MP4.", fmt_length(capacity as f64)), rect(inner.x, card.y + 54.0, inner.w, 22.0), BODY, FOAM.a(0.62), Align::Left);
            if self.button(p, SAVE, rect(inner.x, card.y + 92.0, inner.w, 56.0), &format!("Save the last {}", fmt_length(capacity as f64)), Kind::Primary, Some(&live.hotkey_clip)) {
                self.after.push(After::Command(Command::SaveClip(None)));
            }
        }
        if !shorter.is_empty() {
            p.text("Or only the last", rect(inner.x, card.y + 166.0, 118.0, 34.0), BODY, FOAM.a(0.62), Align::Left);
            let mut x = inner.x + 116.0;
            for (i, seconds) in shorter.iter().enumerate() {
                if self.button(p, SAVE_SHORT + i as u32, rect(x, card.y + 166.0, 82.0, 34.0), &fmt_length(*seconds as f64), Kind::Glass, None) {
                    self.after.push(After::Command(Command::SaveClip(Some(*seconds))));
                }
                x += 90.0;
            }
        }

        // Record.
        let card = rect(476.0, 330.0, 472.0, 150.0);
        p.glass(card, 26.0, 1.0);
        let inner = rect(card.x + 26.0, card.y, card.w - 52.0, card.h);
        p.text("Record until you stop", rect(inner.x, card.y + 18.0, inner.w, 28.0), HEADING, FOAM, Align::Left);
        p.text("Written straight to disk, so length costs no memory.", rect(inner.x, card.y + 46.0, inner.w, 22.0), BODY, FOAM.a(0.62), Align::Left);
        let clicked = match self.snap.recording {
            Some(seconds) => self.button(p, RECORD, rect(inner.x, card.y + 84.0, inner.w, 48.0), "Stop recording", Kind::Stop, Some(&fmt_clock(seconds))),
            None if self.snap.pending => self.button(p, RECORD, rect(inner.x, card.y + 84.0, inner.w, 48.0), "Starting the recording", Kind::Glass, None) && false,
            None => self.button(p, RECORD, rect(inner.x, card.y + 84.0, inner.w, 48.0), "Start recording", Kind::Glass, Some(&live.hotkey_record)),
        };
        if clicked {
            self.after.push(After::Command(Command::ToggleRecording));
        }

        // The newest file.
        let card = rect(476.0, 496.0, 472.0, 112.0);
        p.glass(card, 26.0, 0.8);
        let recording = self.snap.recording.is_some();
        match self.clips.first().map(|c| (c.path.clone(), c.name.clone(), describe(c, recording), c.recording)) {
            Some((path, name, about, recording)) => {
                p.text("Latest", rect(card.x + 26.0, card.y + 14.0, 200.0, 20.0), SMALL, FOAM.a(0.56), Align::Left);
                file_tile(p, rect(card.x + 26.0, card.y + 44.0, 46.0, 46.0), recording);
                p.text(&name, rect(card.x + 86.0, card.y + 42.0, 226.0, 24.0), text(14.5, 600), FOAM, Align::Left);
                p.text(&about, rect(card.x + 86.0, card.y + 66.0, 226.0, 22.0), SMALL, FOAM.a(0.60), Align::Left);
                self.file_buttons(p, LATEST, card.right() - 22.0, card.y + 49.0, &path, false);
            }
            None => {
                p.text("Nothing saved yet", rect(card.x + 26.0, card.y + 30.0, 400.0, 24.0), text(14.5, 600), FOAM.a(0.9), Align::Left);
                p.text("Your newest clip will wait here, ready to copy into a chat.", rect(card.x + 26.0, card.y + 56.0, 420.0, 22.0), BODY, FOAM.a(0.60), Align::Left);
            }
        }
    }

    /// Play / copy / show / delete buttons, laid out leftwards from `right`.
    fn file_buttons(&mut self, p: &Painter, id: u32, right: f32, y: f32, path: &Path, with_delete: bool) {
        let mut x = right - 36.0;
        if with_delete {
            if self.icon_button(p, id + 3, rect(x, y, 36.0, 36.0), IC_DELETE, "Move to the Recycle Bin", FOAM) {
                self.after.push(After::Recycle(path.to_path_buf()));
            }
            x -= 42.0;
        }
        if self.icon_button(p, id + 2, rect(x, y, 36.0, 36.0), IC_FOLDER, "Show in folder", FOAM) {
            self.after.push(After::Reveal(path.to_path_buf()));
        }
        x -= 42.0;
        if self.icon_button(p, id + 1, rect(x, y, 36.0, 36.0), IC_COPY, "Copy, then paste into Discord or any chat", FOAM) {
            self.after.push(After::Copy(path.to_path_buf()));
        }
        x -= 42.0;
        if self.icon_button(p, id, rect(x, y, 36.0, 36.0), IC_PLAY, "Play", AQUA) {
            self.after.push(After::Play(path.to_path_buf()));
        }
    }

    // --------------------------------------------------------------- clips

    fn clip_list(&mut self, p: &Painter) {
        let dir = self.shared.live.read().unwrap().output_dir.clone();
        let total: u64 = self.clips.iter().map(|c| c.bytes).sum();
        let title = match self.clips.len() {
            0 => "No clips yet".to_string(),
            1 => format!("1 clip, {}", fmt_size(total)),
            n => format!("{n} clips, {}", fmt_size(total)),
        };
        p.text(&title, rect(36.0, 84.0, 600.0, 34.0), TITLE, FOAM, Align::Left);
        p.text(&dir.to_string_lossy(), rect(36.0, 118.0, 680.0, 22.0), BODY, FOAM.a(0.58), Align::Left);
        if self.button(p, OPEN_FOLDER, rect(WIDTH - 36.0 - 148.0, 92.0, 148.0, 40.0), "Open folder", Kind::Glass, None) {
            self.after.push(After::OpenPath(dir));
        }

        let card = rect(28.0, 158.0, WIDTH - 56.0, HEIGHT - 158.0 - 28.0);
        p.glass(card, 26.0, 0.9);
        if self.clips.is_empty() {
            let live = self.shared.settings();
            p.text("This is where your clips will line up", rect(card.x, card.cy() - 34.0, card.w, 30.0), HEADING, FOAM.a(0.92), Align::Center);
            p.text(&format!("Press {} when something worth keeping happens.", live.hotkey_clip), rect(card.x, card.cy() + 2.0, card.w, 24.0), BODY, FOAM.a(0.60), Align::Center);
            return;
        }
        let view = card.inset(8.0);
        let row_height = 62.0;
        let content = self.clips.len() as f32 * row_height;
        let limit = (content - view.h).max(0.0);
        if self.inside && view.contains(self.mouse.0, self.mouse.1) {
            self.scroll -= self.wheel * 62.0;
        }
        self.scroll = self.scroll.clamp(0.0, limit);
        let scroll = self.ease(key(ROW, 5), self.scroll, 22.0);

        p.mask_round(view, 20.0, 1.0);
        self.clip_to = Some(view);
        let first = (scroll / row_height).floor() as usize;
        let rows: Vec<(usize, PathBuf, String, String, bool)> =
            self.clips.iter().enumerate().skip(first).take((view.h / row_height) as usize + 2).map(|(i, c)| (i, c.path.clone(), c.name.clone(), describe(c, i == 0 && self.snap.recording.is_some()), c.recording)).collect();
        for (i, path, name, about, recording) in rows {
            let row = rect(view.x, view.y + i as f32 * row_height - scroll, view.w - if limit > 0.0 { 12.0 } else { 0.0 }, row_height - 4.0);
            let id = ROW + 8 + i as u32 * 8;
            let over = self.inside && view.contains(self.mouse.0, self.mouse.1) && row.contains(self.mouse.0, self.mouse.1) && self.binding.is_none();
            let lit = self.ease(key(id + 7, 1), over as u8 as f32, 18.0);
            p.round(row, 18.0, FOAM.a(0.06 * lit));
            file_tile(p, rect(row.x + 10.0, row.y + 7.0, 44.0, 44.0), recording);
            p.text(&name, rect(row.x + 68.0, row.y + 8.0, row.w - 270.0, 24.0), text(14.5, 600), FOAM, Align::Left);
            p.text(&about, rect(row.x + 68.0, row.y + 31.0, row.w - 270.0, 20.0), SMALL, FOAM.a(0.60), Align::Left);
            self.file_buttons(p, id, row.right() - 10.0, row.y + 11.0, &path, true);
        }
        self.clip_to = None;
        p.unmask();

        if limit > 0.0 {
            let track = rect(view.right() - 6.0, view.y + 6.0, 4.0, view.h - 12.0);
            let size = (view.h / content * track.h).max(36.0);
            p.round(track, 2.0, FOAM.a(0.06));
            p.round(rect(track.x, track.y + (track.h - size) * (scroll / limit), 4.0, size), 2.0, FOAM.a(0.34));
        }
    }

    // ------------------------------------------------------------ settings

    fn settings(&mut self, p: &Painter) {
        let live = self.shared.settings();
        self.draft.overlay_pos = live.overlay_pos;
        let label = |p: &Painter, s: &str, x: f32, y: f32, h: f32| p.text(s, rect(x, y, 200.0, h), LABEL, FOAM.a(0.90), Align::Left);

        // Picture.
        let card = rect(28.0, 84.0, 456.0, 356.0);
        p.glass(card, 26.0, 1.0);
        let control = |row: usize| rect(card.right() - 22.0 - 276.0, card.y + 18.0 + row as f32 * 52.0, 276.0, 36.0);
        let screens = unsafe { GetSystemMetrics(SM_CMONITORS) }.max(1) as u32;
        let mut row = 0;
        label(p, "Quality", card.x + 24.0, control(row).y, 36.0);
        if let Some(v) = self.choice(p, SET_QUALITY, control(row), &[("Light", 4000), ("Balanced", 8000), ("High", 16000), ("Max", 32000)], self.draft.bitrate_kbps) {
            self.draft.bitrate_kbps = v;
        }
        row += 1;
        label(p, "Frames per second", card.x + 24.0, control(row).y, 36.0);
        if let Some(v) = self.choice(p, SET_FPS, control(row), &[("30", 30), ("60", 60), ("120", 120)], self.draft.fps) {
            self.draft.fps = v;
        }
        row += 1;
        label(p, "Picture size", card.x + 24.0, control(row).y, 36.0);
        if let Some(v) = self.choice(p, SET_SIZE, control(row), &[("Native", 0), ("1080p", 1080), ("720p", 720)], self.draft.height) {
            self.draft.height = v;
        }
        row += 1;
        label(p, "Replay length", card.x + 24.0, control(row).y, 36.0);
        if let Some(v) = self.choice(p, SET_LENGTH, control(row), &[("15 s", 15), ("30 s", 30), ("1 min", 60), ("2 min", 120), ("5 min", 300)], self.draft.clip_seconds) {
            self.draft.clip_seconds = v;
        }
        row += 1;
        if screens > 1 {
            label(p, "Screen", card.x + 24.0, control(row).y, 36.0);
            let options: Vec<(String, u32)> = std::iter::once(("Main".to_string(), 0)).chain((1..=screens.min(4)).map(|n| (n.to_string(), n))).collect();
            let options: Vec<(&str, u32)> = options.iter().map(|(s, n)| (s.as_str(), *n)).collect();
            if let Some(v) = self.choice(p, SET_SCREEN, control(row), &options, self.draft.monitor) {
                self.draft.monitor = v;
            }
            row += 1;
        }
        // What those choices cost, in plain numbers.
        let note = rect(card.x + 16.0, control(row).y + 4.0, card.w - 32.0, card.bottom() - control(row).y - 20.0);
        p.round(note, 18.0, ABYSS.a(0.34));
        let rate = (self.draft.bitrate_kbps + if self.draft.audio { self.draft.audio_bitrate() / 1000 } else { 0 }) as f64 * 1000.0 / 8.0;
        let buffer = (self.draft.video_ring_bytes() + self.draft.audio_ring_bytes()) as u64;
        let lines = [
            if self.draft.replay {
                format!("The replay buffer takes at most {} of memory.", fmt_size(buffer))
            } else {
                "Instant replay is off, so no replay buffer is kept.".to_string()
            },
            format!("A full clip is about {}.", fmt_size((rate * self.draft.clip_seconds as f64) as u64)),
            format!("About {} fits under a 10 MB upload limit.", fmt_length((10.0 * 1024.0 * 1024.0 / rate).floor().max(1.0))),
        ];
        let step = ((note.h - 16.0) / lines.len() as f32).min(24.0);
        let top = note.cy() - step * lines.len() as f32 / 2.0;
        for (i, line) in lines.iter().enumerate() {
            p.text(line, rect(note.x + 16.0, top + i as f32 * step, note.w - 32.0, step), BODY, FOAM.a(if i == 0 { 0.90 } else { 0.64 }), Align::Left);
        }

        // Shortcuts and folder.
        let card = rect(28.0, 454.0, 456.0, 158.0);
        p.glass(card, 26.0, 1.0);
        let names = ["Save a clip", "Start or stop recording"];
        for which in 0..2 {
            let y = card.y + 16.0 + which as f32 * 44.0;
            label(p, names[which], card.x + 24.0, y, 34.0);
            let field = rect(card.right() - 22.0 - 200.0, y, 200.0, 34.0);
            let waiting = self.binding == Some(which);
            let t = self.touch(SET_HOTKEY + which as u32, field);
            p.round(field, 12.0, ABYSS.a(0.46));
            p.round_stroke(field.inset(0.5), 12.0, if waiting { AQUA } else { FOAM.a(0.14 + 0.22 * t.glow) }, 1.0);
            let value = if which == 0 { &self.draft.hotkey_clip } else { &self.draft.hotkey_record };
            let shown = if waiting { "Press the new keys" } else { value.as_str() };
            p.text(shown, field, display(13.5, 500), if waiting { AQUA } else { FOAM }, Align::Center);
            if t.focused {
                self.focus_ring(p, field, 12.0);
            }
            if t.clicked {
                self.binding = Some(which);
            }
        }
        let y = card.y + 16.0 + 88.0;
        label(p, "Clips folder", card.x + 24.0, y, 34.0);
        p.text(&self.draft.output_dir.to_string_lossy(), rect(card.x + 124.0, y, card.w - 124.0 - 122.0, 34.0), SMALL, FOAM.a(0.60), Align::Right);
        if self.button(p, SET_FOLDER, rect(card.right() - 22.0 - 88.0, y, 88.0, 34.0), "Change", Kind::Glass, None) {
            self.after.push(After::PickFolder);
        }

        // Sound and behaviour.
        let card = rect(498.0, 84.0, 454.0, 318.0);
        p.glass(card, 26.0, 1.0);
        let rows: [(&str, bool); 7] = [
            ("Instant replay, the last moments ready to clip", self.draft.replay),
            ("Record what you hear", self.draft.audio),
            ("Show the mouse pointer in clips", self.draft.cursor),
            ("Floating widget, never shown in clips", self.draft.overlay),
            ("Play a sound when something is saved", self.draft.sound),
            ("Show a notification when something is saved", self.draft.notify),
            ("Start with Windows", self.autostart),
        ];
        for (i, (name, on)) in rows.iter().enumerate() {
            let y = card.y + 13.0 + i as f32 * 42.0;
            p.text(name, rect(card.x + 24.0, y, card.w - 110.0, 38.0), LABEL, FOAM.a(0.90), Align::Left);
            if self.toggle(p, SET_TOGGLE + i as u32, rect(card.right() - 24.0 - 48.0, y + 6.0, 48.0, 26.0), *on) {
                match i {
                    0 => self.draft.replay = !on,
                    1 => self.draft.audio = !on,
                    2 => self.draft.cursor = !on,
                    3 => self.draft.overlay = !on,
                    4 => self.draft.sound = !on,
                    5 => self.draft.notify = !on,
                    _ => self.after.push(After::Autostart(!on)),
                }
            }
        }

        // Saving.
        let card = rect(498.0, 416.0, 454.0, 196.0);
        let changed = self.draft != live;
        let restart = changed && needs_restart(&self.draft, &self.shared.cfg);
        let lift = self.ease(key(SET_APPLY, 5), changed as u8 as f32, 12.0);
        p.glass(card, 26.0, 0.8 + 0.5 * lift);
        if changed {
            p.text("You have changes to save", rect(card.x + 24.0, card.y + 18.0, card.w - 48.0, 28.0), HEADING, FOAM, Align::Left);
            let (first, second) = if self.snap.recording.is_some() && restart {
                ("Stop the recording first.", "These settings restart capture, which would cut it off.")
            } else if restart {
                ("Capture restarts to apply these.", "The replay buffer starts filling again from empty.")
            } else {
                ("These apply straight away.", "Nothing is interrupted.")
            };
            p.text(first, rect(card.x + 24.0, card.y + 52.0, card.w - 48.0, 22.0), BODY, FOAM.a(0.86), Align::Left);
            p.text(second, rect(card.x + 24.0, card.y + 74.0, card.w - 48.0, 22.0), BODY, FOAM.a(0.60), Align::Left);
            if self.button(p, SET_DISCARD, rect(card.x + 24.0, card.bottom() - 68.0, 130.0, 46.0), "Discard", Kind::Glass, None) {
                self.draft = live.clone();
                self.binding = None;
            }
            let blocked = self.snap.recording.is_some() && restart;
            let label = if restart { "Save and restart capture" } else { "Save changes" };
            if self.button(p, SET_APPLY, rect(card.x + 166.0, card.bottom() - 68.0, card.w - 190.0, 46.0), label, Kind::Primary, None) && !blocked {
                let command = if restart { Command::Restart(self.draft.clone()) } else { Command::ApplyLive(self.draft.clone()) };
                self.after.push(After::Command(command));
            }
        } else {
            p.text(concat!("Featherclip ", env!("CARGO_PKG_VERSION")), rect(card.x + 24.0, card.y + 18.0, card.w - 48.0, 28.0), HEADING, FOAM, Align::Left);
            p.text("No account, no ads, nothing sent anywhere.", rect(card.x + 24.0, card.y + 52.0, card.w - 48.0, 22.0), BODY, FOAM.a(0.86), Align::Left);
            p.text("Settings are kept in featherclip.ini on this PC.", rect(card.x + 24.0, card.y + 74.0, card.w - 48.0, 22.0), BODY, FOAM.a(0.60), Align::Left);
            p.text(&format!("Made by {MAKER}."), rect(card.x + 24.0, card.y + 96.0, card.w - 48.0, 22.0), BODY, FOAM.a(0.60), Align::Left);
            if self.button(p, SET_LOG, rect(card.x + 24.0, card.bottom() - 62.0, 130.0, 40.0), "Show log", Kind::Glass, None) {
                self.after.push(After::OpenPath(data_dir().join("featherclip.log")));
            }
            if self.button(p, SET_SITE, rect(card.x + 166.0, card.bottom() - 62.0, card.w - 190.0, 40.0), MAKER_SITE_LABEL, Kind::Glass, None) {
                self.after.push(After::OpenLink(MAKER_SITE));
            }
        }
    }

    // --------------------------------------------------------------- input

    unsafe fn paint(&mut self) {
        if self.target.is_none() {
            let mut client = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut client);
            let props = Gfx::target_props(D2D1_RENDER_TARGET_TYPE_DEFAULT, 96.0 * self.scale);
            let window = D2D1_HWND_RENDER_TARGET_PROPERTIES { hwnd: self.hwnd, pixelSize: D2D_SIZE_U { width: client.right.max(1) as u32, height: client.bottom.max(1) as u32 }, presentOptions: D2D1_PRESENT_OPTIONS_RETAIN_CONTENTS };
            self.target = self.gfx.d2d.CreateHwndRenderTarget(&props, &window).ok();
            self.painter = self.target.as_ref().and_then(|t| t.cast::<ID2D1RenderTarget>().ok()).and_then(|rt| Painter::new(self.gfx.clone(), rt).ok());
            self.full = true;
        }
        let Some(p) = self.painter.take() else { return };
        // A ripple only needs the vessel; anything else redraws the lot.
        let only = if self.full || self.page != Page::Replay { None } else { Some(VESSEL.inset(-4.0)) };
        self.full = false;
        p.rt.BeginDraw();
        self.frame(&p, only);
        let ended = p.rt.EndDraw(None, None);
        if ended.is_ok() {
            self.painter = Some(p);
        } else {
            // The drawing surface went away (driver update, sleep). Start again.
            self.target = None;
            self.moving = true;
        }
        let _ = ValidateRect(Some(self.hwnd), None);
        if self.moving {
            SetTimer(Some(self.hwnd), TIMER_ANIMATE, 16, None);
        } else if self.rippling {
            // Windows rounds timers up to its own 15.6 ms tick: this gives 32 a second.
            SetTimer(Some(self.hwnd), TIMER_ANIMATE, 30, None);
        } else {
            let _ = KillTimer(Some(self.hwnd), TIMER_ANIMATE);
        }
    }

    /// Asks for the whole window to be drawn again.
    unsafe fn invalidate(&mut self) {
        self.full = true;
        let _ = InvalidateRect(Some(self.hwnd), None, false);
    }

    fn bind(&mut self, vk: u32) {
        let Some(which) = self.binding else { return };
        let held = |vk: i32| unsafe { GetKeyState(vk) } < 0;
        let name = match vk {
            0x1B => {
                self.binding = None;
                return;
            }
            // Modifiers on their own are not a shortcut yet.
            0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0..=0xA5 => return,
            0x41..=0x5A | 0x30..=0x39 => (vk as u8 as char).to_string(),
            0x70..=0x87 => format!("F{}", vk - 0x6F),
            0x24 => "Home".into(),
            0x23 => "End".into(),
            0x2D => "Insert".into(),
            0x2E => "Delete".into(),
            0x21 => "PageUp".into(),
            0x22 => "PageDown".into(),
            0x13 => "Pause".into(),
            0x2C => "PrintScreen".into(),
            0x20 => "Space".into(),
            _ => {
                self.say(false, "That key cannot be used in a shortcut");
                return;
            }
        };
        let mut combo = String::new();
        for (vk, text) in [(0x11, "Ctrl+"), (0x12, "Alt+"), (0x10, "Shift+"), (0x5B, "Win+")] {
            if held(vk) {
                combo.push_str(text);
            }
        }
        let plain = combo.is_empty() && !(0x70..=0x87).contains(&vk);
        combo.push_str(&name);
        if plain || parse_hotkey(&combo).is_none() {
            self.say(false, "Hold Ctrl, Alt or Shift as well, so typing does not trigger it");
            return;
        }
        let other = if which == 0 { &self.draft.hotkey_record } else { &self.draft.hotkey_clip };
        if other.eq_ignore_ascii_case(&combo) {
            self.say(false, "The other shortcut already uses those keys");
            return;
        }
        if which == 0 {
            self.draft.hotkey_clip = combo;
        } else {
            self.draft.hotkey_record = combo;
        }
        self.binding = None;
    }

    unsafe fn message(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        let point = |ui: &Ui| ((lparam.0 & 0xFFFF) as i16 as f32 / ui.scale, ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / ui.scale);
        match msg {
            WM_PAINT => self.paint(),
            // Windows wants the picture again (it was covered, or restored).
            WM_SHOWWINDOW | WM_WINDOWPOSCHANGED => {
                self.full = true;
                return None;
            }
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_TIMER if wparam.0 == TIMER_ANIMATE && !self.moving => {
                // Only the surface is moving.
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
            WM_TIMER => self.invalidate(),
            WM_NCCALCSIZE if wparam.0 != 0 => {}
            WM_GETMINMAXINFO => {
                // One size only, so snapping to a screen edge cannot stretch it.
                let info = &mut *(lparam.0 as *mut MINMAXINFO);
                let size = POINT { x: (WIDTH * self.scale) as i32, y: (HEIGHT * self.scale) as i32 };
                (info.ptMinTrackSize, info.ptMaxTrackSize, info.ptMaxSize) = (size, size, size);
            }
            WM_NCHITTEST => {
                let mut r = RECT::default();
                let _ = GetWindowRect(self.hwnd, &mut r);
                let (x, y) = (((lparam.0 & 0xFFFF) as i16 as i32 - r.left) as f32 / self.scale, (((lparam.0 >> 16) & 0xFFFF) as i16 as i32 - r.top) as f32 / self.scale);
                let on_control = self.hits.iter().any(|h| h.contains(x, y));
                return Some(LRESULT(if y < BAR && !on_control { HTCAPTION } else { HTCLIENT } as isize));
            }
            WM_MOUSEMOVE => {
                if !self.inside {
                    self.inside = true;
                    let mut track = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut track);
                }
                self.mouse = point(self);
                self.invalidate();
            }
            WM_MOUSELEAVE => {
                self.inside = false;
                self.invalidate();
            }
            WM_LBUTTONDOWN => {
                self.mouse = point(self);
                (self.inside, self.down, self.pressed, self.binding) = (true, true, true, None);
                SetCapture(self.hwnd);
                self.full = true;
                self.paint();
            }
            WM_LBUTTONUP => {
                self.mouse = point(self);
                (self.down, self.released) = (false, true);
                let _ = ReleaseCapture();
                self.full = true;
                self.paint();
            }
            WM_MOUSEWHEEL => {
                self.wheel += ((wparam.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
                self.invalidate();
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = wparam.0 as u32;
                if self.binding.is_some() {
                    self.bind(vk);
                } else {
                    match vk {
                        0x09 if !self.order.is_empty() => {
                            let at = self.order.iter().position(|id| *id == self.focus);
                            let n = self.order.len();
                            let next = match (at, GetKeyState(0x10) < 0) {
                                (Some(i), false) => (i + 1) % n,
                                (Some(i), true) => (i + n - 1) % n,
                                (None, false) => 0,
                                (None, true) => n - 1,
                            };
                            (self.focus, self.keyboard) = (self.order[next], true);
                        }
                        0x0D | 0x20 if self.focus != 0 => self.activate = true,
                        0x1B => self.after.push(After::Close),
                        // Let Alt+F4 and the system menu through.
                        _ if msg == WM_SYSKEYDOWN => return None,
                        _ => {}
                    }
                }
                self.full = true;
                self.paint();
            }
            WM_ACTIVATE => {
                self.foreground = (wparam.0 & 0xFFFF) != 0;
                self.invalidate();
                return None;
            }
            WM_SIZE => {
                if let Some(target) = &self.target {
                    let size = D2D_SIZE_U { width: (lparam.0 & 0xFFFF) as u32, height: ((lparam.0 >> 16) & 0xFFFF) as u32 };
                    if size.width > 0 && target.Resize(&size).is_err() {
                        (self.target, self.painter) = (None, None);
                    }
                }
                self.invalidate();
            }
            WM_DPICHANGED => {
                self.scale = (wparam.0 & 0xFFFF) as f32 / 96.0;
                (self.target, self.painter) = (None, None);
                let suggested = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(self.hwnd, None, suggested.left, suggested.top, (WIDTH * self.scale) as i32, (HEIGHT * self.scale) as i32, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

fn needs_restart(draft: &Config, running: &Config) -> bool {
    draft.fps != running.fps
        || draft.bitrate_kbps != running.bitrate_kbps
        || draft.clip_seconds != running.clip_seconds
        || draft.height != running.height
        || draft.monitor != running.monitor
        || draft.audio != running.audio
        || draft.audio_kbps != running.audio_kbps
        || draft.cursor != running.cursor
        || draft.encoder != running.encoder
}

/// The line under a file's name. `recording_now` marks the file that is
/// still being written, which has no length yet.
fn describe(c: &Clip, recording_now: bool) -> String {
    if recording_now && c.recording && c.seconds.is_none() {
        return "Recording now".to_string();
    }
    match c.seconds {
        Some(seconds) => format!("{}, {}, {}", fmt_length(seconds), fmt_size(c.bytes), fmt_age(c.modified)),
        None => format!("{}, {}", fmt_size(c.bytes), fmt_age(c.modified)),
    }
}

/// The square at the start of a file row: scissors for a clip, a dot for
/// a recording.
fn file_tile(p: &Painter, r: Rect, recording: bool) {
    let tint = if recording { EMBER } else { AQUA };
    p.round(r, 14.0, tint.a(0.14));
    p.round_stroke_grad(r.inset(0.5), 14.0, tint.a(0.55), tint.a(0.08), (0.0, 0.0), (1.0, 1.0), 1.0);
    if recording {
        p.circle(r.cx(), r.cy(), 6.5, EMBER);
    } else {
        p.text(IC_CUT, r, icon(17.0), AQUA, Align::Center);
    }
}

// ------------------------------------------------------------------ window

fn with<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    STATE.with(|state| state.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

unsafe fn run(hwnd: HWND, after: After) {
    // Anything that goes through the Windows shell drags a lot of code into
    // memory; give it back once the action is over.
    let shell = !matches!(after, After::Command(_) | After::Close | After::Minimize);
    match after {
        After::Command(command) => tray::command(command),
        After::Close => {
            let _ = DestroyWindow(hwnd);
        }
        After::Minimize => {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
        After::PickFolder => {
            if let Some(path) = library::pick_folder(hwnd) {
                with(|ui| ui.draft.output_dir = path);
            }
        }
        After::Play(path) | After::OpenPath(path) => {
            if path.extension().is_none() {
                let _ = std::fs::create_dir_all(&path);
            }
            library::open(&path);
        }
        After::OpenLink(address) => library::open_link(address),
        After::Reveal(path) => library::reveal(&path),
        After::Copy(path) => {
            let ok = library::copy_file(hwnd, &path);
            with(|ui| ui.say(ok, if ok { "Copied. Paste it into a chat with Ctrl+V" } else { "The clipboard is busy, try again" }));
        }
        After::Recycle(path) => {
            let ok = library::recycle(&path);
            with(|ui| {
                ui.reload_clips();
                ui.say(ok, if ok { "Moved to the Recycle Bin" } else { "That file could not be removed" });
            });
        }
        After::Autostart(on) => {
            let ok = library::set_starts_with_windows(on);
            with(|ui| {
                ui.autostart = library::starts_with_windows();
                if !ok {
                    // Someone who switched the Store version off in Task
                    // Manager or Settings has to switch it back on there.
                    let why = if on && package_family().is_some() { "Windows has this switched off. Allow it in Settings, Apps, Startup" } else { "Windows did not accept that change" };
                    ui.say(false, why);
                }
            });
        }
    }
    if shell {
        tray::trim_soon();
    }
    with(|ui| ui.invalidate());
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_DESTROY {
        // Everything the window owned goes with it.
        let ui = STATE.with(|state| state.try_borrow_mut().ok().and_then(|mut s| s.take()));
        drop(ui);
        tray::window_closed();
        return LRESULT(0);
    }
    // Messages that arrive while one is being handled take the default path.
    let (handled, after) = STATE.with(|state| match state.try_borrow_mut() {
        Ok(mut state) => match state.as_mut() {
            Some(ui) if ui.hwnd == hwnd => (ui.message(msg, wparam, lparam), std::mem::take(&mut ui.after)),
            _ => (None, Vec::new()),
        },
        Err(_) => (None, Vec::new()),
    });
    for action in after {
        run(hwnd, action);
    }
    handled.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam))
}

pub fn is_open() -> bool {
    STATE.with(|state| state.try_borrow().map(|s| s.is_some()).unwrap_or(true))
}

/// Opens the window, or brings it to the front if it is already open.
pub fn open(shared: &Arc<Shared>, page: Option<Page>) {
    let existing = with(|ui| {
        if let Some(page) = page {
            ui.page = page;
        }
        ui.hwnd
    });
    unsafe {
        if let Some(hwnd) = existing {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
            with(|ui| ui.invalidate());
            return;
        }
        let Ok(gfx) = Gfx::new() else { return };
        let instance: HINSTANCE = GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
        let class = w!("FeatherclipWindow");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: HICON(tray::app_icon(true) as *mut _),
            ..Default::default()
        };
        RegisterClassW(&wc);
        // A frame but no caption: Windows adds the shadow and round corners,
        // and has no title-bar buttons of its own to show through the glass.
        let style = WS_POPUP | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX;
        let Ok(hwnd) = CreateWindowExW(WS_EX_APPWINDOW, class, w!("Featherclip"), style, 0, 0, 100, 100, None, None, Some(instance), None) else { return };

        let mut ui = Ui::new(hwnd, shared.clone(), gfx, page.unwrap_or(Page::Replay));
        ui.scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
        let mut animations = BOOL(1);
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut animations as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        ui.still = !animations.as_bool();

        // Dark, round-cornered, and where Windows offers it, real blurred
        // glass behind everything we do not paint.
        let on = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const _ as *const _, 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND as *const _ as *const _, 4);
        if DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_TRANSIENTWINDOW as *const _ as *const _, 4).is_ok() {
            ui.see_through = DwmExtendFrameIntoClientArea(hwnd, &MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 }).is_ok();
        }
        for (size, large) in [(ICON_SMALL, false), (ICON_BIG, true)] {
            SendMessageW(hwnd, WM_SETICON, Some(WPARAM(size as usize)), Some(LPARAM(tray::app_icon(large))));
        }

        let (w, h) = ((WIDTH * ui.scale) as i32, (HEIGHT * ui.scale) as i32);
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let (x, y) = (work.left + (work.right - work.left - w) / 2, work.top + (work.bottom - work.top - h) / 2);
        STATE.with(|state| *state.borrow_mut() = Some(ui));
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_FRAMECHANGED);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        SetTimer(Some(hwnd), TIMER_TICK, 1000, None);
    }
}

/// Called when a clip or recording has just been written.
pub fn saved(ok: bool, text: &str) {
    with(|ui| {
        if ok {
            ui.splash = 1.0;
        }
        ui.reload_clips();
        ui.say(ok, text);
        unsafe { ui.invalidate() };
    });
}

/// Redraws after something outside the window changed.
pub fn refresh() {
    with(|ui| unsafe { ui.invalidate() });
}

/// Called once new settings are in use: the form starts again from them.
pub fn settings_applied() {
    with(|ui| {
        ui.draft = ui.shared.settings();
        unsafe { ui.invalidate() };
    });
}

/// Called when one setting was changed from outside the Settings page (a
/// switch on the Replay page, the tray menu): the form follows it and
/// keeps whatever else was being edited.
pub fn quick_setting(change: impl FnOnce(&mut Config)) {
    with(|ui| {
        change(&mut ui.draft);
        unsafe { ui.invalidate() };
    });
}

/// Shows a short message at the bottom of the window.
pub fn note(ok: bool, text: &str) {
    with(|ui| {
        ui.say(ok, text);
        unsafe { ui.invalidate() };
    });
}

pub fn close() {
    if let Some(hwnd) = with(|ui| ui.hwnd) {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// True while a settings field is waiting for a key press. The tray stops
/// reacting to the global shortcuts for that long.
pub fn is_binding() -> bool {
    with(|ui| ui.binding.is_some()).unwrap_or(false)
}

// -------------------------------------------------------------- screenshots

/// Draws into an off-screen bitmap. `width` and `height` are in the units
/// `draw` works in; the bitmap is `scale` times that.
unsafe fn render_bitmap(gfx: &Rc<Gfx>, wic: &IWICImagingFactory, width: f32, height: f32, scale: f32, draw: &mut dyn FnMut(&Painter)) -> windows::core::Result<(IWICBitmap, u32, u32)> {
    let (w, h) = ((width * scale).round() as u32, (height * scale).round() as u32);
    let bitmap = wic.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
    let rt = gfx.d2d.CreateWicBitmapRenderTarget(&bitmap, &Gfx::target_props(D2D1_RENDER_TARGET_TYPE_SOFTWARE, 96.0 * scale))?;
    let p = Painter::new(gfx.clone(), rt)?;
    p.rt.BeginDraw();
    draw(&p);
    p.rt.EndDraw(None, None)?;
    Ok((bitmap, w, h))
}

/// The same, written as a PNG file.
unsafe fn render_png(gfx: &Rc<Gfx>, wic: &IWICImagingFactory, file: &Path, width: f32, height: f32, scale: f32, draw: &mut dyn FnMut(&Painter)) -> windows::core::Result<()> {
    let (bitmap, w, h) = render_bitmap(gfx, wic, width, height, scale, draw)?;
    let path = wide(&file.to_string_lossy());
    let stream = wic.CreateStream()?;
    stream.InitializeFromFilename(PCWSTR(path.as_ptr()), GENERIC_WRITE.0)?;
    let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
    encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
    let mut frame = None;
    encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
    let frame = frame.ok_or_else(windows::core::Error::empty)?;
    frame.Initialize(None)?;
    frame.SetSize(w, h)?;
    let mut format = GUID_WICPixelFormat32bppBGRA;
    frame.SetPixelFormat(&mut format)?;
    frame.WriteSource(&bitmap, std::ptr::null())?;
    frame.Commit()?;
    encoder.Commit()
}

/// Developer tool: writes the icon the exe carries (assets\featherclip.ico,
/// which build.rs puts into it). `featherclip.exe --icon <file>`.
pub fn icon_file(file: &Path) -> windows::core::Result<()> {
    unsafe {
        let gfx = Gfx::new()?;
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let failed = |_| windows::core::Error::from(E_FAIL);
        let mut images: Vec<(u32, Vec<u8>)> = Vec::new();
        for size in [16u32, 20, 24, 32, 40, 48, 64, 256] {
            let n = size as f32;
            let mut draw = |p: &Painter| {
                p.clear(ABYSS.a(0.0));
                app_tile(p, 0.0, 0.0, n);
            };
            if size == 256 {
                // The big one is stored as a PNG, which every Windows that
                // can run the app reads; as plain pixels it would add a
                // quarter of a megabyte to the exe.
                let png = file.with_extension("png");
                render_png(&gfx, &wic, &png, n, n, 1.0, &mut draw)?;
                images.push((size, std::fs::read(&png).map_err(failed)?));
                let _ = std::fs::remove_file(&png);
                continue;
            }
            let (bitmap, ..) = render_bitmap(&gfx, &wic, n, n, 1.0, &mut draw)?;
            let lock = bitmap.Lock(&WICRect { X: 0, Y: 0, Width: size as i32, Height: size as i32 }, WICBitmapLockRead.0 as u32)?;
            let stride = lock.GetStride()? as usize;
            let (mut len, mut data) = (0u32, std::ptr::null_mut());
            lock.GetDataPointer(&mut len, &mut data)?;
            let pixels = std::slice::from_raw_parts(data, len as usize);
            // A bitmap header that claims twice the height (picture, then
            // mask), the rows bottom first, and a mask that the alpha
            // channel makes redundant.
            let mut image = Vec::new();
            image.extend(40u32.to_le_bytes());
            image.extend((size as i32).to_le_bytes());
            image.extend((size as i32 * 2).to_le_bytes());
            image.extend(1u16.to_le_bytes());
            image.extend(32u16.to_le_bytes());
            image.extend([0u8; 24]);
            for y in (0..size as usize).rev() {
                for x in 0..size as usize {
                    let at = y * stride + x * 4;
                    // Icons keep colour and transparency apart; the drawing has them multiplied together.
                    let alpha = pixels[at + 3] as u32;
                    let plain = |c: u8| if alpha == 0 { 0 } else { ((c as u32 * 255 + alpha / 2) / alpha).min(255) as u8 };
                    image.extend([plain(pixels[at]), plain(pixels[at + 1]), plain(pixels[at + 2]), alpha as u8]);
                }
            }
            image.extend(vec![0u8; size.div_ceil(32) as usize * 4 * size as usize]);
            images.push((size, image));
        }
        let mut out = Vec::new();
        out.extend([0u8, 0, 1, 0]);
        out.extend((images.len() as u16).to_le_bytes());
        let mut at = 6 + 16 * images.len();
        for (size, image) in &images {
            // A size of 0 stands for 256.
            out.extend([*size as u8, *size as u8, 0, 0]);
            out.extend(1u16.to_le_bytes());
            out.extend(32u16.to_le_bytes());
            out.extend((image.len() as u32).to_le_bytes());
            out.extend((at as u32).to_le_bytes());
            at += image.len();
        }
        for (_, image) in &images {
            out.extend(image);
        }
        std::fs::write(file, out).map_err(failed)
    }
}

/// Developer tool: draws the icons a Microsoft Store package needs, named
/// the way Windows looks them up. `featherclip.exe --store-art <folder>`.
pub fn store_art(dir: &Path) -> windows::core::Result<()> {
    unsafe {
        let _ = std::fs::create_dir_all(dir);
        let gfx = Gfx::new()?;
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        // File name, size in pixels, and how much of the picture the icon fills.
        let mut art: Vec<(String, u32, f32)> = vec![
            ("StoreLogo.scale-100.png".into(), 50, 1.0),
            ("StoreLogo.scale-200.png".into(), 100, 1.0),
            ("Square150x150Logo.scale-100.png".into(), 150, 0.56),
            ("Square150x150Logo.scale-200.png".into(), 300, 0.56),
            ("Square44x44Logo.scale-100.png".into(), 44, 1.0),
            ("Square44x44Logo.scale-200.png".into(), 88, 1.0),
        ];
        // The taskbar, Start and Alt+Tab ask for an exact size without a plate.
        for size in [16, 24, 32, 48, 256] {
            for form in ["", "_altform-unplated", "_altform-lightunplated"] {
                art.push((format!("Square44x44Logo.targetsize-{size}{form}.png"), size, 1.0));
            }
        }
        for (name, pixels, fill) in art {
            let n = pixels as f32;
            render_png(&gfx, &wic, &dir.join(name), n, n, 1.0, &mut |p| {
                p.clear(ABYSS.a(0.0));
                let size = n * fill;
                app_tile(p, (n - size) / 2.0, (n - size) / 2.0, size);
            })?;
        }
        Ok(())
    }
}

/// The memory figures in the pictures below. No capture runs while the
/// pictures are drawn, so these stand in for it, and they are kept on the
/// high side of what the running app measures (see "Memory" in the README):
/// the window open and nothing trimmed, plus a buffer filling at the rate of
/// a busy game, which is also what the sample clips weigh.
const DEMO_MEMORY: usize = 44 << 20;
const DEMO_IDLE: usize = 12 << 20;
const DEMO_RATE: f64 = 960_000.0;

/// Developer tool: renders every page, and the widget, to PNG files without
/// opening a window. `featherclip.exe --ui-shot <folder>`.
pub fn screenshots(dir: &Path) -> windows::core::Result<()> {
    unsafe {
        let _ = std::fs::create_dir_all(dir);
        let gfx = Gfx::new()?;
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let render = |name: &str, width: f32, height: f32, draw: &mut dyn FnMut(&Painter)| render_png(&gfx, &wic, &dir.join(name), width, height, 1.5, draw);

        // A made-up folder, so the pictures can be published as they are.
        let shared = Arc::new(Shared::new(Config { output_dir: PathBuf::from("C:\\Clips"), ..Config::default() }));
        let sample = |name: &str, bytes: u64, seconds: f64, age: u64, recording: bool| Clip {
            path: PathBuf::from(format!("C:\\Clips\\{name}.mp4")),
            name: name.to_string(),
            bytes,
            modified: std::time::SystemTime::now() - std::time::Duration::from_secs(age),
            seconds: Some(seconds),
            recording,
        };
        // Made-up game names: these pictures go on the Store listing.
        let clips = || {
            vec![
                sample("nightfall clip 2026-12-28 21-04-11", 28_900_000, 30.0, 40, false),
                sample("arenashot clip 2026-12-28 20-41-52", 14_200_000, 15.0, 1_500, false),
                sample("arenashot rec 2026-12-28 19-58-03", 412_000_000, 431.0, 4_100, true),
                sample("Desktop clip 2026-12-27 23-15-40", 6_300_000, 30.0, 80_000, false),
                sample("turbokick clip 2026-12-27 22-02-19", 31_000_000, 30.0, 90_000, false),
                sample("nightfall rec 2026-12-26 18-30-00", 1_930_000_000, 2_015.0, 190_000, true),
                sample("strikezone clip 2026-12-24 17-12-08", 29_400_000, 30.0, 370_000, false),
                sample("strikezone clip 2026-12-24 16-55-31", 9_800_000, 10.0, 371_000, false),
                sample("blockvale clip 2026-12-20 12-00-00", 27_000_000, 30.0, 700_000, false),
            ]
        };
        let shots: [(&str, Page, f64, Option<f64>, bool, bool); 7] = [
            ("replay.png", Page::Replay, 21.0, None, true, false),
            ("replay-off.png", Page::Replay, 0.0, None, false, false),
            ("replay-full.png", Page::Replay, 30.0, None, true, false),
            ("replay-recording.png", Page::Replay, 30.0, Some(134.0), true, false),
            ("clips.png", Page::Clips, 30.0, None, true, false),
            ("settings.png", Page::Settings, 30.0, None, true, false),
            ("settings-changed.png", Page::Settings, 30.0, None, true, true),
        ];
        for (name, page, buffered, recording, capturing, changed) in shots {
            let mut ui = Ui::new(HWND::default(), shared.clone(), gfx.clone(), page);
            ui.demo = true;
            ui.snap = Snapshot {
                buffered,
                recording,
                capturing,
                picture: "Capturing 1920 \u{00D7} 1080 at 60 fps".into(),
                memory: DEMO_MEMORY + (buffered * DEMO_RATE) as usize,
                buffer_bytes: (buffered * DEMO_RATE) as usize,
                replay: true,
                quiet: false,
                pending: false,
                widget: true,
            };
            if name == "replay-off.png" {
                ui.snap = Snapshot { picture: IDLE.into(), memory: DEMO_IDLE, replay: false, quiet: true, widget: true, ..Snapshot::default() };
            }
            ui.clips = clips();
            ui.mouse = (700.0, 208.0);
            ui.inside = name == "replay.png";
            ui.time = 1.3;
            if changed {
                ui.draft.bitrate_kbps = 16000;
                ui.draft.clip_seconds = 60;
                ui.draft.overlay = false;
            }
            if name == "clips.png" {
                ui.message = Some((true, "Copied. Paste it into a chat with Ctrl+V".into(), now() + 2 * SEC));
            }
            render(name, WIDTH, HEIGHT, &mut |p| ui.frame(p, None))?;
        }
        render("widget.png", 360.0, 330.0, &mut |p| {
            p.clear(rgb(0x5B7C99));
            let states: [(Option<f64>, f64, bool, Option<(bool, &str)>, f32); 6] = [
                (None, 30.0, true, None, 0.0),
                (None, 12.0, true, None, 1.0),
                (Some(134.0), 30.0, true, None, 0.0),
                (Some(135.0), 30.0, true, None, 1.0),
                (None, 30.0, true, Some((true, "Clip saved, 30 s")), 0.0),
                (None, 0.0, false, Some((false, "Could not save the clip")), 0.0),
            ];
            for (i, (recording, buffered, capturing, toast, open)) in states.into_iter().enumerate() {
                let m = windows_numerics::Matrix3x2::translation(20.0, 6.0 + i as f32 * 54.0);
                p.rt.SetTransform(&m);
                overlay::paint(p, &overlay::Status { recording, buffered, capacity: 30.0, capturing, replay: true, pending: false }, toast, 0.0, open, if open > 0.0 { 1 } else { 0 }, i % 2 == 1);
            }
            p.rt.SetTransform(&windows_numerics::Matrix3x2::identity());
        })?;
        Ok(())
    }
}

/// The mark: a feather filled with the liquid. It is 28 units square at
/// `scale` 1, with its top-left corner at (`x`, `y`).
fn feather(p: &Painter, x: f32, y: f32, scale: f32) {
    use windows::Win32::Graphics::Direct2D::Common::D2D1_BEZIER_SEGMENT;
    let at = |dx: f32, dy: f32| v2(x + dx * scale, y + dy * scale);
    let Some(shape) = p.path(|sink| unsafe {
        sink.BeginFigure(at(3.0, 27.0), D2D1_FIGURE_BEGIN_FILLED);
        sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: at(1.0, 12.0), point2: at(12.0, 2.0), point3: at(27.0, 1.0) });
        sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: at(28.0, 15.0), point2: at(18.0, 26.0), point3: at(3.0, 27.0) });
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    }) else {
        return;
    };
    if let Some(brush) = p.linear(&[(0.0, AQUA), (1.0, PERI)], (x, y + 28.0 * scale), (x + 28.0 * scale, y)) {
        p.fill_path_with(&shape, &brush);
    }
    let line = |a: (f32, f32), b: (f32, f32), alpha: f32, width: f32| p.line(x + a.0 * scale, y + a.1 * scale, x + b.0 * scale, y + b.1 * scale, ABYSS.a(alpha), width * scale);
    line((5.5, 24.5), (21.0, 8.0), 0.55, 1.5);
    line((11.0, 18.6), (12.0, 11.5), 0.40, 1.2);
    line((11.0, 18.6), (18.5, 17.5), 0.40, 1.2);
}

/// The app icon: the feather on a dark rounded tile, `size` units square.
fn app_tile(p: &Painter, x: f32, y: f32, size: f32) {
    let tile = rect(x, y, size, size).inset(size * 0.03);
    let radius = size * 0.23;
    p.round_grad(tile, radius, rgb(0x12304A), ABYSS, (0.0, 0.0), (1.0, 1.0));
    p.round_stroke(tile.inset(size * 0.012), radius - size * 0.012, FOAM.a(0.14), (size * 0.024).max(0.6));
    let mark = size * 0.60;
    feather(p, x + (size - mark) / 2.0, y + (size - mark) / 2.0, mark / 28.0);
}

/// Used by the tray after a save, to word the message the same everywhere.
pub fn saved_text(saved: &Saved, recording: bool) -> String {
    format!("{} saved, {}, {}", if recording { "Recording" } else { "Clip" }, fmt_length(saved.seconds), fmt_size(saved.bytes))
}
