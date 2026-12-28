//! A thin Direct2D / DirectWrite layer shared by the app window and the
//! overlay. Everything is drawn in device-independent pixels.

use std::cell::RefCell;
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::rc::Rc;

use windows::core::{w, Result, BOOL, PCWSTR};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows_numerics::{Matrix3x2, Vector2};

use crate::util::wide;

// ------------------------------------------------------------------ colour

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rgba(pub f32, pub f32, pub f32, pub f32);

pub const fn rgb(hex: u32) -> Rgba {
    Rgba(((hex >> 16) & 255) as f32 / 255.0, ((hex >> 8) & 255) as f32 / 255.0, (hex & 255) as f32 / 255.0, 1.0)
}

impl Rgba {
    /// The same colour with its opacity multiplied by `alpha`.
    pub const fn a(self, alpha: f32) -> Rgba {
        Rgba(self.0, self.1, self.2, self.3 * alpha)
    }

    pub fn mix(self, other: Rgba, t: f32) -> Rgba {
        let f = |a: f32, b: f32| a + (b - a) * t;
        Rgba(f(self.0, other.0), f(self.1, other.1), f(self.2, other.2), f(self.3, other.3))
    }

    fn d2d(self) -> D2D1_COLOR_F {
        D2D1_COLOR_F { r: self.0, g: self.1, b: self.2, a: self.3 }
    }
}

// The palette: deep water, the liquid itself, and one warm colour that is
// only ever used for recording.
pub const ABYSS: Rgba = rgb(0x06111B);
pub const AQUA: Rgba = rgb(0x45E6D4);
pub const PERI: Rgba = rgb(0x6F8CFF);
pub const FOAM: Rgba = rgb(0xEAF6FF);
pub const EMBER: Rgba = rgb(0xFF5F57);
pub const SUNSET: Rgba = rgb(0xFF9A5C);
pub const AMBER: Rgba = rgb(0xFFC25C);

// ---------------------------------------------------------------- geometry

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub const fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

impl Rect {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn cx(&self) -> f32 {
        self.x + self.w / 2.0
    }
    pub fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }
    /// Shrinks (or with a negative value grows) the rectangle on every side.
    pub fn inset(&self, d: f32) -> Rect {
        rect(self.x + d, self.y + d, (self.w - 2.0 * d).max(0.0), (self.h - 2.0 * d).max(0.0))
    }
    fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.right(), bottom: self.bottom() }
    }
}

pub fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { x, y }
}

// ------------------------------------------------------------------- fonts

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Face {
    /// Labels and running text.
    Text,
    /// Headings and numerals.
    Display,
    /// The Windows symbol font.
    Icon,
}

#[derive(Clone, Copy)]
pub struct Font {
    pub face: Face,
    pub size: f32,
    pub weight: i32,
}

pub const fn text(size: f32, weight: i32) -> Font {
    Font { face: Face::Text, size, weight }
}
pub const fn display(size: f32, weight: i32) -> Font {
    Font { face: Face::Display, size, weight }
}
pub const fn icon(size: f32) -> Font {
    Font { face: Face::Icon, size, weight: 400 }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Center,
    Right,
}

// Glyphs in Segoe Fluent Icons / Segoe MDL2 Assets.
pub const IC_PLAY: &str = "\u{E768}";
pub const IC_COPY: &str = "\u{E8C8}";
pub const IC_FOLDER: &str = "\u{E838}";
pub const IC_DELETE: &str = "\u{E74D}";
pub const IC_CLOSE: &str = "\u{E8BB}";
pub const IC_MINIMIZE: &str = "\u{E921}";
pub const IC_CUT: &str = "\u{E8C6}";
pub const IC_CHECK: &str = "\u{E73E}";
pub const IC_WARNING: &str = "\u{E7BA}";
pub const IC_SAVE: &str = "\u{E74E}";
pub const IC_OPEN: &str = "\u{E8A7}";

// ---------------------------------------------------------------- factories

pub struct Gfx {
    pub d2d: ID2D1Factory,
    dw: IDWriteFactory,
    families: [Vec<u16>; 3],
    formats: RefCell<HashMap<(Face, u32, i32), IDWriteTextFormat>>,
    round_caps: Option<ID2D1StrokeStyle>,
}

impl Gfx {
    pub fn new() -> Result<Rc<Gfx>> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut collection = None;
            let _ = dw.GetSystemFontCollection(&mut collection, false);
            // The first installed family wins; the last is the fallback.
            let pick = |names: &[&str]| -> Vec<u16> {
                for name in names {
                    let name16 = wide(name);
                    let (mut index, mut exists) = (0u32, BOOL(0));
                    if let Some(c) = &collection {
                        if c.FindFamilyName(PCWSTR(name16.as_ptr()), &mut index, &mut exists).is_ok() && exists.as_bool() {
                            return name16;
                        }
                    }
                }
                wide(names[names.len() - 1])
            };
            let caps = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
            };
            Ok(Rc::new(Gfx {
                round_caps: d2d.CreateStrokeStyle(&caps, None).ok(),
                families: [
                    pick(&["Segoe UI Variable Text", "Segoe UI"]),
                    pick(&["Bahnschrift", "Segoe UI Variable Display", "Segoe UI"]),
                    pick(&["Segoe Fluent Icons", "Segoe MDL2 Assets"]),
                ],
                formats: RefCell::new(HashMap::new()),
                d2d,
                dw,
            }))
        }
    }

    fn format(&self, font: Font) -> Option<IDWriteTextFormat> {
        let key = (font.face, (font.size * 8.0) as u32, font.weight);
        if let Some(f) = self.formats.borrow().get(&key) {
            return Some(f.clone());
        }
        unsafe {
            let family = &self.families[font.face as usize];
            let format = self
                .dw
                .CreateTextFormat(PCWSTR(family.as_ptr()), None, DWRITE_FONT_WEIGHT(font.weight), DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, font.size, w!("en-us"))
                .ok()?;
            let _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            if let Ok(sign) = self.dw.CreateEllipsisTrimmingSign(&format) {
                let trimming = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                let _ = format.SetTrimming(&trimming, &sign);
            }
            self.formats.borrow_mut().insert(key, format.clone());
            Some(format)
        }
    }

    /// Width of one line of text.
    pub fn measure(&self, s: &str, font: Font) -> f32 {
        let Some(format) = self.format(font) else { return 0.0 };
        let s16: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let _ = format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let Ok(layout) = self.dw.CreateTextLayout(&s16, &format, 10_000.0, 1_000.0) else { return 0.0 };
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = layout.GetMetrics(&mut m);
            m.widthIncludingTrailingWhitespace
        }
    }

    /// Properties for a render target with per-pixel transparency.
    pub fn target_props(kind: D2D1_RENDER_TARGET_TYPE, dpi: f32) -> D2D1_RENDER_TARGET_PROPERTIES {
        D2D1_RENDER_TARGET_PROPERTIES {
            r#type: kind,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: dpi,
            dpiY: dpi,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        }
    }
}

// ----------------------------------------------------------------- painter

/// Draws onto one render target. It can be kept for as long as the target
/// lives, which lets it reuse the gradients it has already built.
pub struct Painter {
    pub g: Rc<Gfx>,
    pub rt: ID2D1RenderTarget,
    brush: ID2D1SolidColorBrush,
    gradients: RefCell<HashMap<Vec<(u32, u32)>, ID2D1GradientStopCollection>>,
}

impl Painter {
    pub fn new(g: Rc<Gfx>, rt: ID2D1RenderTarget) -> Result<Painter> {
        unsafe {
            let brush = rt.CreateSolidColorBrush(&FOAM.d2d(), None)?;
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            Ok(Painter { g, rt, brush, gradients: RefCell::new(HashMap::new()) })
        }
    }

    fn solid(&self, c: Rgba) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&c.d2d()) };
        &self.brush
    }

    pub fn clear(&self, c: Rgba) {
        unsafe { self.rt.Clear(Some(&c.d2d())) };
    }

    fn rounded(r: Rect, radius: f32) -> D2D1_ROUNDED_RECT {
        let radius = radius.min(r.w / 2.0).min(r.h / 2.0);
        D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius }
    }

    pub fn round(&self, r: Rect, radius: f32, c: Rgba) {
        unsafe { self.rt.FillRoundedRectangle(&Self::rounded(r, radius), self.solid(c)) };
    }

    pub fn round_stroke(&self, r: Rect, radius: f32, c: Rgba, width: f32) {
        unsafe { self.rt.DrawRoundedRectangle(&Self::rounded(r, radius), self.solid(c), width, None) };
    }

    pub fn circle(&self, cx: f32, cy: f32, radius: f32, c: Rgba) {
        let e = D2D1_ELLIPSE { point: v2(cx, cy), radiusX: radius, radiusY: radius };
        unsafe { self.rt.FillEllipse(&e, self.solid(c)) };
    }

    pub fn circle_stroke(&self, cx: f32, cy: f32, radius: f32, c: Rgba, width: f32) {
        let e = D2D1_ELLIPSE { point: v2(cx, cy), radiusX: radius, radiusY: radius };
        unsafe { self.rt.DrawEllipse(&e, self.solid(c), width, None) };
    }

    pub fn line(&self, x0: f32, y0: f32, x1: f32, y1: f32, c: Rgba, width: f32) {
        unsafe { self.rt.DrawLine(v2(x0, y0), v2(x1, y1), self.solid(c), width, self.g.round_caps.as_ref()) };
    }

    /// Building a gradient is the slowest thing a frame does, and most
    /// frames ask for the same ones again, so they are kept.
    fn stops(&self, stops: &[(f32, Rgba)]) -> Option<ID2D1GradientStopCollection> {
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        let key: Vec<(u32, u32)> = stops.iter().map(|(p, c)| (p.to_bits(), byte(c.0) << 24 | byte(c.1) << 16 | byte(c.2) << 8 | byte(c.3))).collect();
        let mut kept = self.gradients.borrow_mut();
        if let Some(found) = kept.get(&key) {
            return Some(found.clone());
        }
        let stops: Vec<D2D1_GRADIENT_STOP> = stops.iter().map(|(p, c)| D2D1_GRADIENT_STOP { position: *p, color: c.d2d() }).collect();
        let made = unsafe { self.rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).ok()? };
        if kept.len() >= 400 {
            kept.clear();
        }
        kept.insert(key, made.clone());
        Some(made)
    }

    /// A brush that blends through `stops` along the line from `p0` to `p1`.
    pub fn linear(&self, stops: &[(f32, Rgba)], p0: (f32, f32), p1: (f32, f32)) -> Option<ID2D1LinearGradientBrush> {
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: v2(p0.0, p0.1), endPoint: v2(p1.0, p1.1) };
        unsafe { self.rt.CreateLinearGradientBrush(&props, None, &self.stops(stops)?).ok() }
    }

    /// A brush that blends through `stops` from a centre outwards.
    pub fn radial(&self, stops: &[(f32, Rgba)], centre: (f32, f32), rx: f32, ry: f32) -> Option<ID2D1RadialGradientBrush> {
        let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES { center: v2(centre.0, centre.1), gradientOriginOffset: v2(0.0, 0.0), radiusX: rx, radiusY: ry };
        unsafe { self.rt.CreateRadialGradientBrush(&props, None, &self.stops(stops)?).ok() }
    }

    /// Rounded rectangle filled with a gradient running from `from` to `to`
    /// (points are relative to the rectangle: 0..1 on each axis).
    pub fn round_grad(&self, r: Rect, radius: f32, c0: Rgba, c1: Rgba, from: (f32, f32), to: (f32, f32)) {
        let at = |p: (f32, f32)| (r.x + r.w * p.0, r.y + r.h * p.1);
        if let Some(brush) = self.linear(&[(0.0, c0), (1.0, c1)], at(from), at(to)) {
            unsafe { self.rt.FillRoundedRectangle(&Self::rounded(r, radius), &brush) };
        }
    }

    pub fn round_stroke_grad(&self, r: Rect, radius: f32, c0: Rgba, c1: Rgba, from: (f32, f32), to: (f32, f32), width: f32) {
        let at = |p: (f32, f32)| (r.x + r.w * p.0, r.y + r.h * p.1);
        if let Some(brush) = self.linear(&[(0.0, c0), (1.0, c1)], at(from), at(to)) {
            unsafe { self.rt.DrawRoundedRectangle(&Self::rounded(r, radius), &brush, width, None) };
        }
    }

    /// A soft blob of colour that fades to nothing at its edge.
    pub fn glow(&self, cx: f32, cy: f32, rx: f32, ry: f32, c: Rgba) {
        if let Some(brush) = self.radial(&[(0.0, c), (0.55, c.a(0.45)), (1.0, c.a(0.0))], (cx, cy), rx, ry) {
            let e = D2D1_ELLIPSE { point: v2(cx, cy), radiusX: rx, radiusY: ry };
            unsafe { self.rt.FillEllipse(&e, &brush) };
        }
    }

    /// The part of a `glow` that falls inside a circle.
    pub fn glow_in_circle(&self, circle: (f32, f32, f32), cx: f32, cy: f32, rx: f32, ry: f32, c: Rgba) {
        if let Some(brush) = self.radial(&[(0.0, c), (0.55, c.a(0.45)), (1.0, c.a(0.0))], (cx, cy), rx, ry) {
            let e = D2D1_ELLIPSE { point: v2(circle.0, circle.1), radiusX: circle.2, radiusY: circle.2 };
            unsafe { self.rt.FillEllipse(&e, &brush) };
        }
    }

    /// One line of text, vertically centred in `r`, trimmed with an ellipsis.
    pub fn text(&self, s: &str, r: Rect, font: Font, c: Rgba, align: Align) {
        let Some(format) = self.g.format(font) else { return };
        let s16: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let _ = format.SetTextAlignment(match align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            let _ = format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            self.rt.DrawText(&s16, &format, &r.d2d(), self.solid(c), D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    pub fn measure(&self, s: &str, font: Font) -> f32 {
        self.g.measure(s, font)
    }

    /// Builds a path; `build` adds figures to the sink.
    pub fn path(&self, build: impl FnOnce(&ID2D1GeometrySink)) -> Option<ID2D1PathGeometry> {
        unsafe {
            let geometry = self.g.d2d.CreatePathGeometry().ok()?;
            let sink = geometry.Open().ok()?;
            build(&sink);
            sink.Close().ok()?;
            Some(geometry)
        }
    }

    pub fn fill_path(&self, geometry: &ID2D1PathGeometry, c: Rgba) {
        unsafe { self.rt.FillGeometry(geometry, self.solid(c), None) };
    }

    pub fn fill_path_with(&self, geometry: &ID2D1PathGeometry, brush: &ID2D1LinearGradientBrush) {
        unsafe { self.rt.FillGeometry(geometry, brush, None) };
    }

    pub fn stroke_path(&self, geometry: &ID2D1PathGeometry, c: Rgba, width: f32) {
        unsafe { self.rt.DrawGeometry(geometry, self.solid(c), width, self.g.round_caps.as_ref()) };
    }

    /// Restricts drawing to a rectangle until `unclip`.
    pub fn clip(&self, r: Rect) {
        unsafe { self.rt.PushAxisAlignedClip(&r.d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
    }

    pub fn unclip(&self) {
        unsafe { self.rt.PopAxisAlignedClip() };
    }

    fn push_mask(&self, geometry: ID2D1Geometry, opacity: f32) {
        let huge = 1.0e7;
        let mut params = D2D1_LAYER_PARAMETERS {
            contentBounds: D2D_RECT_F { left: -huge, top: -huge, right: huge, bottom: huge },
            geometricMask: ManuallyDrop::new(Some(geometry)),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity,
            opacityBrush: ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS_NONE,
        };
        unsafe {
            self.rt.PushLayer(&params, None);
            ManuallyDrop::drop(&mut params.geometricMask);
        }
    }

    /// Restricts drawing to a rounded rectangle until `unmask`.
    pub fn mask_round(&self, r: Rect, radius: f32, opacity: f32) {
        if let Ok(geometry) = unsafe { self.g.d2d.CreateRoundedRectangleGeometry(&Self::rounded(r, radius)) } {
            self.push_mask(geometry.into(), opacity);
        }
    }

    pub fn unmask(&self) {
        unsafe { self.rt.PopLayer() };
    }

    // ------------------------------------------------------------ materials

    /// A pane of glass: faint fill, a sheen across the top, a bright rim
    /// where the light catches the upper-left edge.
    pub fn glass(&self, r: Rect, radius: f32, strength: f32) {
        self.round(r, radius, FOAM.a(0.050 * strength));
        self.round_grad(r, radius, FOAM.a(0.075 * strength), FOAM.a(0.0), (0.0, 0.0), (0.0, 0.62));
        self.round_stroke_grad(r.inset(0.5), radius, FOAM.a(0.36), FOAM.a(0.05), (0.0, 0.0), (0.9, 1.0), 1.0);
    }

    /// A drop of the liquid, used for anything the user is meant to press.
    pub fn liquid(&self, r: Rect, radius: f32, c0: Rgba, c1: Rgba, lift: f32) {
        self.round_grad(r, radius, c0, c1, (0.0, 0.0), (1.0, 1.0));
        // Light pooling in the upper half, as it does on a bead of water.
        self.round_grad(r.inset(1.5), radius - 1.5, FOAM.a(0.34 + 0.16 * lift), FOAM.a(0.0), (0.0, 0.0), (0.0, 0.55));
        self.round_stroke_grad(r.inset(0.5), radius, FOAM.a(0.75), FOAM.a(0.12), (0.0, 0.0), (0.6, 1.0), 1.0);
    }
}
