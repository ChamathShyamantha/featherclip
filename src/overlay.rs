//! The overlay widget: a small pill that floats above other windows and
//! shows what the recorder is doing. Point at it and it opens up to offer
//! the three things you might want mid-game; drag it anywhere.
//!
//! It is an ordinary always-on-top window, not something injected into the
//! game, so anti-cheat has nothing to object to. It never takes keyboard
//! focus, and it is excluded from screen capture, so it is not in your clips.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use windows::core::{w, Interface};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::{ID2D1DCRenderTarget, ID2D1RenderTarget, D2D1_RENDER_TARGET_TYPE_SOFTWARE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::Shared;
use crate::gfx::*;
use crate::library::fmt_clock;
use crate::tray::{self, Command};
use crate::util::{now, SEC};

/// Size of the window in device-independent pixels. The pill is drawn
/// inside it; the rest stays transparent and lets clicks through.
const WIDTH: f32 = 320.0;
const HEIGHT: f32 = 52.0;
const PILL: f32 = 38.0;
const BUTTON: f32 = 28.0;
const TIMER_ANIMATE: usize = 1;
const TIMER_TICK: usize = 2;
const WM_MOUSELEAVE: u32 = 0x02A3;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    None,
    Body,
    Save,
    Record,
    Open,
}

/// What the pill is showing, apart from the buttons.
pub struct Status {
    pub recording: Option<f64>,
    pub buffered: f64,
    pub capacity: f64,
    pub capturing: bool,
    /// Instant replay is switched on.
    pub replay: bool,
    /// A recording has been asked for and capture is waking up for it.
    pub pending: bool,
}

struct Overlay {
    hwnd: HWND,
    shared: Arc<Shared>,
    gfx: Rc<Gfx>,
    scale: f32,
    dc: HDC,
    bitmap: HBITMAP,
    target: Option<ID2D1DCRenderTarget>,
    pixels: (i32, i32),
    hover: bool,
    hot: Hit,
    pressed: Hit,
    drag_from: Option<(POINT, POINT)>,
    dragging: bool,
    /// Animated pill width and how far the buttons have opened (0..1).
    width: f32,
    open: f32,
    last_draw: i64,
    toast: Option<(bool, String, i64)>,
    right_aligned: bool,
    pill: Rect,
    buttons: [(Hit, Rect); 3],
    ticks: u32,
}

thread_local! {
    static STATE: RefCell<Option<Overlay>> = const { RefCell::new(None) };
}

/// Draws the pill for the given state. Shared with the screenshot tool.
pub fn paint(p: &Painter, status: &Status, toast: Option<(bool, &str)>, width: f32, open: f32, hot: u8, right_aligned: bool) -> (f32, Rect, [Rect; 3]) {
    let label = display(15.0, 500);
    let (text, tint) = match (toast, status.recording) {
        (Some((ok, text)), _) => (text.to_string(), if ok { AQUA } else { AMBER }),
        (None, Some(seconds)) => (fmt_clock(seconds), EMBER),
        (None, None) if status.pending => ("Starting".to_string(), AMBER),
        // Nothing is being captured, on purpose: all it offers is recording.
        (None, None) if !status.replay => ("Ready".to_string(), PERI),
        (None, None) if status.capturing => (format!("{:.0} s", status.buffered.floor()), AQUA),
        _ => ("Starting".to_string(), AMBER),
    };
    let text_width = p.measure(&text, label);
    let buttons_width = 3.0 * BUTTON + 2.0 * 4.0 + 10.0;
    let wanted = 14.0 + 16.0 + 9.0 + text_width + 15.0 + buttons_width * open;
    let width = if width <= 0.0 { wanted } else { width };

    let x = if right_aligned { WIDTH - 7.0 - width } else { 7.0 };
    let pill = rect(x, (HEIGHT - PILL) / 2.0, width, PILL);
    let radius = PILL / 2.0;
    // A soft shadow so the pill stays readable over bright scenes.
    for (grow, alpha) in [(4.0, 0.06), (2.5, 0.09), (1.0, 0.14)] {
        p.round(pill.inset(-grow), radius + grow, rgb(0x000000).a(alpha));
    }
    p.round(pill, radius, ABYSS.a(0.86));
    p.round_grad(pill, radius, tint.a(0.20), tint.a(0.0), (0.0, 0.0), (0.7, 0.0));
    p.round_grad(pill, radius, FOAM.a(0.10), FOAM.a(0.0), (0.0, 0.0), (0.0, 0.6));
    p.round_stroke_grad(pill.inset(0.5), radius, FOAM.a(0.42), FOAM.a(0.08), (0.0, 0.0), (0.9, 1.0), 1.0);

    p.mask_round(pill, radius, 1.0);
    let (cx, cy) = (pill.x + 14.0 + 8.0, pill.cy());
    match (toast, status.recording) {
        (Some((ok, _)), _) => p.text(if ok { IC_CHECK } else { IC_WARNING }, rect(cx - 10.0, cy - 10.0, 20.0, 20.0), icon(14.0), tint, Align::Center),
        (None, Some(seconds)) => {
            // A slow blink: bright on even seconds, dim on odd ones.
            let bright = (seconds as u64) % 2 == 0;
            p.circle(cx, cy, 7.5, EMBER.a(if bright { 0.28 } else { 0.12 }));
            p.circle(cx, cy, 4.5, EMBER.a(if bright { 1.0 } else { 0.6 }));
        }
        (None, None) if status.pending => p.circle(cx, cy, 4.5, AMBER),
        (None, None) if !status.replay => p.circle_stroke(cx, cy, 6.0, FOAM.a(0.70), 1.5),
        (None, None) if status.capturing => {
            // A tiny vessel showing how full the replay buffer is.
            let level = (status.buffered / status.capacity.max(1.0)).clamp(0.0, 1.0) as f32;
            p.circle(cx, cy, 7.0, AQUA.a(0.18));
            p.clip(rect(cx - 7.0, cy + 7.0 - 14.0 * level, 14.0, 14.0 * level));
            p.circle(cx, cy, 7.0, AQUA);
            p.unclip();
            p.circle_stroke(cx, cy, 7.0, FOAM.a(0.55), 1.0);
        }
        _ => p.circle(cx, cy, 4.5, AMBER),
    }
    p.text(&text, rect(pill.x + 39.0, pill.y, text_width + 8.0, PILL), label, FOAM, Align::Left);

    let mut buttons = [Rect::default(); 3];
    if open > 0.01 {
        let glyphs = [IC_SAVE, if status.recording.is_some() { "\u{E71A}" } else { "\u{E7C8}" }, IC_OPEN];
        let mut bx = pill.right() - 7.0 - 3.0 * BUTTON - 2.0 * 4.0;
        for (i, glyph) in glyphs.iter().enumerate() {
            let b = rect(bx, pill.cy() - BUTTON / 2.0, BUTTON, BUTTON);
            let hot = hot == i as u8 + 1;
            let ink = if i == 1 && status.recording.is_some() { EMBER } else { FOAM };
            // With instant replay off there is nothing to save.
            let open = if i == 0 && !status.replay { open * 0.36 } else { open };
            p.round(b, BUTTON / 2.0, FOAM.a(if hot { 0.22 } else { 0.09 } * open));
            p.round_stroke(b.inset(0.5), BUTTON / 2.0, FOAM.a(0.20 * open), 1.0);
            p.text(glyph, b, icon(13.0), ink.a(open), Align::Center);
            buttons[i] = b;
            bx += BUTTON + 4.0;
        }
    }
    p.unmask();
    (wanted, pill, buttons)
}

/// What is under a point of the widget. The buttons only count once the
/// pill has opened far enough to show them.
fn hit_test(open: f32, pill: Rect, buttons: &[(Hit, Rect); 3], x: f32, y: f32) -> Hit {
    if open > 0.5 {
        for (hit, r) in buttons {
            if r.contains(x, y) {
                return *hit;
            }
        }
    }
    if pill.inset(-3.0).contains(x, y) {
        Hit::Body
    } else {
        Hit::None
    }
}

impl Overlay {
    fn status(&self) -> Status {
        let (buffered, _) = self.shared.buffered();
        Status {
            recording: self.shared.recording_seconds(),
            buffered,
            capacity: self.shared.cfg.clip_seconds as f64,
            capturing: self.shared.video_params.lock().unwrap().is_some(),
            replay: self.shared.replay(),
            pending: self.shared.recording_pending(),
        }
    }

    /// (Re)creates the bitmap the pill is drawn into, at the current DPI.
    unsafe fn make_surface(&mut self) {
        self.release_surface();
        self.scale = GetDpiForWindow(self.hwnd).max(96) as f32 / 96.0;
        let (w, h) = ((WIDTH * self.scale).ceil() as i32, (HEIGHT * self.scale).ceil() as i32);
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let dc = CreateCompatibleDC(None);
        let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return;
        };
        SelectObject(dc, bitmap.into());
        let props = Gfx::target_props(D2D1_RENDER_TARGET_TYPE_SOFTWARE, 96.0 * self.scale);
        if let Ok(target) = self.gfx.d2d.CreateDCRenderTarget(&props) {
            if target.BindDC(dc, &RECT { left: 0, top: 0, right: w, bottom: h }).is_ok() {
                self.target = Some(target);
            }
        }
        (self.dc, self.bitmap, self.pixels) = (dc, bitmap, (w, h));
        let _ = SetWindowPos(self.hwnd, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
    }

    unsafe fn release_surface(&mut self) {
        self.target = None;
        if !self.dc.is_invalid() {
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.bitmap.into());
            self.dc = HDC::default();
        }
    }

    /// Draws one frame; returns true while something is still moving.
    unsafe fn draw(&mut self) -> bool {
        let Some(target) = self.target.clone() else { return false };
        let Ok(rt) = target.cast::<ID2D1RenderTarget>() else { return false };
        let Ok(p) = Painter::new(self.gfx.clone(), rt) else { return false };
        let time = now();
        let dt = ((time - self.last_draw) as f32 / SEC as f32).clamp(0.0, 0.1);
        self.last_draw = time;
        if matches!(&self.toast, Some((_, _, until)) if *until <= time) {
            self.toast = None;
        }
        let status = self.status();
        let want_open = if self.hover && self.toast.is_none() { 1.0 } else { 0.0 };
        self.open += (want_open - self.open) * (1.0 - (-dt * 16.0).exp());
        if (want_open - self.open).abs() < 0.01 {
            self.open = want_open;
        }
        let hot = match self.hot {
            Hit::Save => 1,
            Hit::Record => 2,
            Hit::Open => 3,
            _ => 0,
        };

        p.rt.BeginDraw();
        p.clear(Rgba(0.0, 0.0, 0.0, 0.0));
        let toast = self.toast.as_ref().map(|(ok, text, _)| (*ok, text.as_str()));
        let (wanted, pill, buttons) = paint(&p, &status, toast, self.width, self.open, hot, self.right_aligned);
        let ended = p.rt.EndDraw(None, None);
        drop(p);
        if ended.is_err() {
            // The target is lost (for example the display changed); rebuild it.
            self.make_surface();
            return true;
        }
        self.pill = pill;
        self.buttons = [(Hit::Save, buttons[0]), (Hit::Record, buttons[1]), (Hit::Open, buttons[2])];

        let size = SIZE { cx: self.pixels.0, cy: self.pixels.1 };
        // Fainter while it has nothing to say, so it stays out of the way.
        let presence = if self.toast.is_some() || status.recording.is_some() { 1.0 } else { self.open };
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: (255.0 * (0.74 + 0.26 * presence)) as u8, AlphaFormat: AC_SRC_ALPHA as u8 };
        let _ = UpdateLayeredWindow(self.hwnd, None, None, Some(&size), Some(self.dc), Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA);

        let settled = (wanted - self.width).abs() < 0.5;
        self.width = if self.width <= 0.0 || settled { wanted } else { self.width + (wanted - self.width) * (1.0 - (-dt * 18.0).exp()) };
        !settled || self.open != want_open
    }

    /// Draws now and keeps the animation timer running only while needed.
    unsafe fn refresh(&mut self) {
        if self.draw() {
            SetTimer(Some(self.hwnd), TIMER_ANIMATE, 16, None);
        } else {
            let _ = KillTimer(Some(self.hwnd), TIMER_ANIMATE);
        }
    }

    fn hit(&self, x: f32, y: f32) -> Hit {
        hit_test(self.open, self.pill, &self.buttons, x, y)
    }

    unsafe fn place(&mut self) {
        let saved = self.shared.live.read().unwrap().overlay_pos;
        let on_screen = |x: i32, y: i32| !MonitorFromPoint(POINT { x: x + 40, y: y + 20 }, MONITOR_DEFAULTTONULL).is_invalid();
        let (x, y) = match saved {
            Some((x, y)) if on_screen(x, y) => (x, y),
            _ => {
                // On the right edge, a little way down: clear of the close
                // buttons and toolbars that live in the corners of windows.
                let mut work = RECT::default();
                let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
                (work.right - self.pixels.0 - (5.0 * self.scale) as i32, work.top + (work.bottom - work.top) * 22 / 100)
            }
        };
        let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
        self.anchor();
    }

    /// The pill hugs whichever side of the screen the window is nearer to,
    /// so it grows inwards when it opens.
    unsafe fn anchor(&mut self) {
        let mut r = RECT::default();
        let _ = GetWindowRect(self.hwnd, &mut r);
        let monitor = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            self.right_aligned = (r.left + r.right) / 2 > (info.rcWork.left + info.rcWork.right) / 2;
        }
    }

    unsafe fn message(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM, after: &mut Option<Command>) -> Option<LRESULT> {
        let point = || ((lparam.0 & 0xFFFF) as i16 as f32 / self.scale, ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / self.scale);
        match msg {
            WM_TIMER if wparam.0 == TIMER_ANIMATE => self.refresh(),
            WM_TIMER if wparam.0 == TIMER_TICK => {
                self.ticks += 1;
                if self.ticks % 5 == 0 && self.drag_from.is_none() {
                    // Stay above windows that became topmost after us.
                    let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
                self.refresh();
            }
            WM_MOUSEMOVE => {
                if !self.hover {
                    self.hover = true;
                    let mut track = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut track);
                }
                if let Some((cursor, origin)) = self.drag_from {
                    let mut at = POINT::default();
                    let _ = GetCursorPos(&mut at);
                    let (dx, dy) = (at.x - cursor.x, at.y - cursor.y);
                    if self.dragging || dx.abs() + dy.abs() > 5 {
                        self.dragging = true;
                        let _ = SetWindowPos(self.hwnd, None, origin.x + dx, origin.y + dy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                    }
                } else {
                    let (x, y) = point();
                    self.hot = self.hit(x, y);
                }
                self.refresh();
            }
            WM_MOUSELEAVE => {
                if self.drag_from.is_none() {
                    (self.hover, self.hot) = (false, Hit::None);
                    self.refresh();
                }
            }
            WM_LBUTTONDOWN => {
                let (x, y) = point();
                self.pressed = self.hit(x, y);
                let (mut cursor, mut r) = (POINT::default(), RECT::default());
                let _ = GetCursorPos(&mut cursor);
                let _ = GetWindowRect(self.hwnd, &mut r);
                self.drag_from = Some((cursor, POINT { x: r.left, y: r.top }));
                self.dragging = false;
                SetCapture(self.hwnd);
            }
            WM_LBUTTONUP => {
                if self.drag_from.take().is_some() {
                    let _ = ReleaseCapture();
                }
                let (x, y) = point();
                if self.dragging {
                    self.dragging = false;
                    let mut r = RECT::default();
                    let _ = GetWindowRect(self.hwnd, &mut r);
                    let mut live = self.shared.live.write().unwrap();
                    live.overlay_pos = Some((r.left, r.top));
                    let _ = live.save();
                    drop(live);
                    self.anchor();
                    self.width = 0.0;
                } else if self.hit(x, y) == self.pressed {
                    *after = match self.pressed {
                        Hit::Save => Some(Command::SaveClip(None)),
                        Hit::Record => Some(Command::ToggleRecording),
                        Hit::Open => Some(Command::OpenWindow),
                        _ => None,
                    };
                }
                self.pressed = Hit::None;
                self.refresh();
            }
            WM_MOUSEACTIVATE => return Some(LRESULT(MA_NOACTIVATE as isize)),
            WM_DPICHANGED | WM_DISPLAYCHANGE => {
                self.make_surface();
                self.width = 0.0;
                self.refresh();
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let mut after = None;
    // A message that arrives while one is being handled (Windows sends
    // several from inside SetWindowPos and friends) takes the default path.
    let handled = STATE.with(|state| match state.try_borrow_mut() {
        Ok(mut state) => match state.as_mut() {
            Some(overlay) if overlay.hwnd == hwnd => overlay.message(msg, wparam, lparam, &mut after),
            _ => None,
        },
        Err(_) => None,
    });
    if let Some(command) = after {
        tray::command(command);
    }
    handled.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam))
}

/// Shows the widget, creating it on first use.
pub fn show(shared: &Arc<Shared>) {
    if is_shown() {
        return;
    }
    unsafe {
        let Ok(gfx) = Gfx::new() else { return };
        let instance: HINSTANCE = GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
        let class = w!("FeatherclipOverlay");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance, lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), ..Default::default() };
        RegisterClassW(&wc);
        let style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let Ok(hwnd) = CreateWindowExW(style, class, w!("Featherclip widget"), WS_POPUP, 0, 0, 10, 10, None, None, Some(instance), None) else { return };
        // Keep the widget out of everything that captures the screen,
        // including our own recordings.
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let mut overlay = Overlay {
            hwnd,
            shared: shared.clone(),
            gfx,
            scale: 1.0,
            dc: HDC::default(),
            bitmap: HBITMAP::default(),
            target: None,
            pixels: (0, 0),
            hover: false,
            hot: Hit::None,
            pressed: Hit::None,
            drag_from: None,
            dragging: false,
            width: 0.0,
            open: 0.0,
            last_draw: now(),
            toast: None,
            right_aligned: true,
            pill: Rect::default(),
            buttons: [(Hit::None, Rect::default()); 3],
            ticks: 0,
        };
        overlay.make_surface();
        overlay.place();
        overlay.refresh();
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(Some(hwnd), TIMER_TICK, 1000, None);
        STATE.with(|state| *state.borrow_mut() = Some(overlay));
    }
}

pub fn hide() {
    let overlay = STATE.with(|state| state.try_borrow_mut().ok().and_then(|mut s| s.take()));
    if let Some(mut overlay) = overlay {
        unsafe {
            overlay.release_surface();
            let _ = DestroyWindow(overlay.hwnd);
        }
    }
}

pub fn is_shown() -> bool {
    STATE.with(|state| state.try_borrow().map(|s| s.is_some()).unwrap_or(true))
}

/// Shows a short message in the pill, for example after a clip is saved.
pub fn toast(ok: bool, text: &str) {
    STATE.with(|state| {
        if let Ok(mut state) = state.try_borrow_mut() {
            if let Some(overlay) = state.as_mut() {
                overlay.toast = Some((ok, text.to_string(), now() + 28 * SEC / 10));
                unsafe { overlay.refresh() };
            }
        }
    });
}

/// Redraws after something changed, such as a recording starting.
pub fn refresh() {
    STATE.with(|state| {
        if let Ok(mut state) = state.try_borrow_mut() {
            if let Some(overlay) = state.as_mut() {
                unsafe { overlay.refresh() };
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};

    /// Draws the open widget off screen and checks that a click lands on
    /// the button drawn under it, and nowhere else.
    #[test]
    fn buttons_are_hit_where_they_are_drawn() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let gfx = Gfx::new().unwrap();
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
            let bitmap = wic.CreateBitmap(WIDTH as u32, HEIGHT as u32, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad).unwrap();
            let rt = gfx.d2d.CreateWicBitmapRenderTarget(&bitmap, &Gfx::target_props(D2D1_RENDER_TARGET_TYPE_SOFTWARE, 96.0)).unwrap();
            let p = Painter::new(gfx.clone(), rt).unwrap();
            let status = Status { recording: None, buffered: 12.0, capacity: 30.0, capturing: true, replay: true, pending: false };
            p.rt.BeginDraw();
            p.clear(Rgba(0.0, 0.0, 0.0, 0.0));
            let (_, pill, rects) = paint(&p, &status, None, 0.0, 1.0, 0, true);
            p.rt.EndDraw(None, None).unwrap();
            drop(p);

            let buttons = [(Hit::Save, rects[0]), (Hit::Record, rects[1]), (Hit::Open, rects[2])];
            for (hit, r) in buttons {
                assert_eq!(hit_test(1.0, pill, &buttons, r.cx(), r.cy()), hit);
                assert!(r.x >= pill.x && r.right() <= pill.right(), "button outside the pill");
                // Closed, the same spot is just the pill: no accidental saves.
                assert_eq!(hit_test(0.0, pill, &buttons, r.cx(), r.cy()), Hit::Body);
            }
            assert!(rects[0].right() <= rects[1].x && rects[1].right() <= rects[2].x, "buttons overlap");
            assert_eq!(hit_test(1.0, pill, &buttons, pill.x + 20.0, pill.cy()), Hit::Body);
            assert_eq!(hit_test(1.0, pill, &buttons, 2.0, 2.0), Hit::None);
            assert!(pill.x >= 0.0 && pill.right() <= WIDTH && pill.y >= 0.0 && pill.bottom() <= HEIGHT, "pill outside its window");

            // The pill is solid where it is drawn and absent elsewhere, which
            // is what lets clicks beside it fall through to the game.
            let lock = bitmap.Lock(&WICRect { X: 0, Y: 0, Width: WIDTH as i32, Height: HEIGHT as i32 }, WICBitmapLockRead.0 as u32).unwrap();
            let stride = lock.GetStride().unwrap() as usize;
            let (mut size, mut data) = (0u32, std::ptr::null_mut());
            lock.GetDataPointer(&mut size, &mut data).unwrap();
            let pixels = std::slice::from_raw_parts(data, size as usize);
            let alpha = |x: f32, y: f32| pixels[y as usize * stride + x as usize * 4 + 3];
            assert!(alpha(pill.cx(), pill.cy()) > 200, "the pill is not drawn");
            assert_eq!(alpha(3.0, 3.0), 0, "the corner should be empty");
            assert_eq!(alpha(pill.x - 30.0, pill.cy()), 0, "the space beside the pill should be empty");
        }
    }
}
