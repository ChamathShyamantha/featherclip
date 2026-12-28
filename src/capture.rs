//! Screen capture with DXGI Desktop Duplication.
//!
//! Frames stay on the GPU the whole way: the desktop image is copied into our
//! own texture, the mouse cursor is blended in, and the GPU's video processor
//! converts (and scales) it to NV12 straight into the encoder's input texture.

use std::mem::ManuallyDrop;

use windows::core::{Interface, Result};
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

use crate::config::Config;
use crate::log;

const POINTER_MONOCHROME: u32 = 1;
const POINTER_COLOR: u32 = 2;
const POINTER_MASKED_COLOR: u32 = 4;

pub enum Frame {
    /// The screen (or the cursor) changed since the last call.
    Updated,
    /// Nothing changed within the timeout.
    Idle,
    /// Duplication was lost (mode change, secure desktop); it will be reopened.
    Lost,
}

/// Everything that depends on the size of the captured monitor.
struct Source {
    width: u32,
    height: u32,
    texture: ID3D11Texture2D,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    view: ID3D11VideoProcessorInputView,
}

#[derive(Default)]
struct Cursor {
    enabled: bool,
    visible: bool,
    x: i32,
    y: i32,
    kind: u32,
    width: u32,
    height: u32,
    pitch: u32,
    shape: Vec<u8>,
    staging: Option<(u32, u32, ID3D11Texture2D)>,
    clean: Vec<u8>,
    blended: Vec<u8>,
}

pub struct Capture {
    pub device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    output: IDXGIOutput1,
    duplication: Option<IDXGIOutputDuplication>,
    source: Option<Source>,
    out_views: Vec<(usize, ID3D11VideoProcessorOutputView)>,
    cursor: Cursor,
    have_image: bool,
    fps: u32,
    want_height: u32,
    pub out_width: u32,
    pub out_height: u32,
    pub adapter_name: String,
}

fn utf16_name(raw: &[u16]) -> String {
    let len = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
    String::from_utf16_lossy(&raw[..len])
}

/// Finds the monitor to capture and the adapter that drives it.
fn pick_output(monitor: u32) -> std::result::Result<(IDXGIAdapter1, IDXGIOutput1), String> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| format!("DXGI unavailable: {e}"))?;
        let mut seen = 0u32;
        let mut first = None;
        for a in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(a) else { break };
            for o in 0.. {
                let Ok(output) = adapter.EnumOutputs(o) else { break };
                let Ok(desc) = output.GetDesc() else { continue };
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let Ok(output1) = output.cast::<IDXGIOutput1>() else { continue };
                seen += 1;
                let primary = desc.DesktopCoordinates.left == 0 && desc.DesktopCoordinates.top == 0;
                if (monitor == 0 && primary) || monitor == seen {
                    return Ok((adapter, output1));
                }
                if first.is_none() {
                    first = Some((adapter.clone(), output1));
                }
            }
        }
        first.ok_or_else(|| "no monitor found".to_string())
    }
}

impl Capture {
    pub fn new(cfg: &Config) -> std::result::Result<Capture, String> {
        unsafe {
            let (adapter, output) = pick_output(cfg.monitor)?;
            let adapter_name = adapter.GetDesc1().map(|d| utf16_name(&d.Description)).unwrap_or_default();

            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("could not create a Direct3D 11 device: {e}"))?;
            let device: ID3D11Device = device.ok_or("no Direct3D device")?;
            let context: ID3D11DeviceContext = context.ok_or("no Direct3D context")?;

            // The encoder uses this device from its own threads.
            if let Ok(mt) = context.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            // Keep capturing smoothly while a game is using all of the GPU.
            if let Ok(dxgi) = device.cast::<IDXGIDevice>() {
                let _ = dxgi.SetGPUThreadPriority(7);
            }

            let video_device: ID3D11VideoDevice = device.cast().map_err(|e| format!("GPU has no video processor: {e}"))?;
            let video_context: ID3D11VideoContext = context.cast().map_err(|e| format!("GPU has no video processor: {e}"))?;

            let mut capture = Capture {
                device,
                context,
                video_device,
                video_context,
                output,
                duplication: None,
                source: None,
                out_views: Vec::new(),
                cursor: Cursor { enabled: cfg.cursor, ..Default::default() },
                have_image: false,
                fps: cfg.fps,
                want_height: cfg.height,
                out_width: 0,
                out_height: 0,
                adapter_name,
            };
            capture.reopen().map_err(|e| format!("could not start screen capture: {e}"))?;
            Ok(capture)
        }
    }

    /// Lets go of the screen and of everything made on the graphics card,
    /// now rather than whenever Direct3D gets round to it. Call before
    /// dropping a capture that is being put away while the app carries on.
    pub fn release(&mut self) {
        self.duplication = None;
        self.source = None;
        self.out_views.clear();
        self.cursor.staging = None;
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
    }

    pub fn source_size(&self) -> (u32, u32) {
        self.source.as_ref().map(|s| (s.width, s.height)).unwrap_or((0, 0))
    }

    /// (Re)creates the duplication and anything tied to the monitor's size.
    unsafe fn reopen(&mut self) -> Result<()> {
        self.duplication = None;
        let duplication = self.output.DuplicateOutput(&self.device)?;
        let mode = duplication.GetDesc().ModeDesc;
        if self.source_size() != (mode.Width, mode.Height) {
            self.build_source(mode.Width, mode.Height)?;
        }
        self.duplication = Some(duplication);
        Ok(())
    }

    unsafe fn build_source(&mut self, width: u32, height: u32) -> Result<()> {
        if self.out_width == 0 {
            // The output size is fixed for the life of the encoder.
            let even = |v: u32| (v & !1).max(2);
            if self.want_height == 0 || self.want_height >= height {
                self.out_width = even(width);
                self.out_height = even(height);
            } else {
                self.out_height = even(self.want_height);
                self.out_width = even((width as u64 * self.out_height as u64 / height as u64) as u32);
            }
        }

        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        self.device.CreateTexture2D(&desc, None, Some(&mut texture))?;
        let texture = texture.unwrap();

        let rate = DXGI_RATIONAL { Numerator: self.fps, Denominator: 1 };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: width,
            InputHeight: height,
            OutputFrameRate: rate,
            OutputWidth: self.out_width,
            OutputHeight: self.out_height,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let enumerator = self.video_device.CreateVideoProcessorEnumerator(&content)?;
        let processor = self.video_device.CreateVideoProcessor(&enumerator, 0)?;

        let view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
        };
        let mut view = None;
        self.video_device.CreateVideoProcessorInputView(&texture, &enumerator, &view_desc, Some(&mut view))?;
        let view = view.unwrap();

        let vc = &self.video_context;
        vc.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
        vc.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
        // Full-range RGB in, BT.709 limited-range YUV out.
        vc.VideoProcessorSetStreamColorSpace(&processor, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 });
        vc.VideoProcessorSetOutputColorSpace(&processor, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) });
        // Letterbox when the monitor's shape differs from the output's.
        let (ow, oh) = (self.out_width as u64, self.out_height as u64);
        let (mut dw, mut dh) = (ow, oh);
        if width as u64 * oh > height as u64 * ow {
            dh = (ow * height as u64 / width as u64) & !1;
        } else if width as u64 * oh < height as u64 * ow {
            dw = (oh * width as u64 / height as u64) & !1;
        }
        let dest = RECT {
            left: ((ow - dw) / 2) as i32,
            top: ((oh - dh) / 2) as i32,
            right: ((ow - dw) / 2 + dw) as i32,
            bottom: ((oh - dh) / 2 + dh) as i32,
        };
        vc.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dest));
        let black = D3D11_VIDEO_COLOR {
            Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } },
        };
        vc.VideoProcessorSetOutputBackgroundColor(&processor, false, &black);

        self.out_views.clear();
        self.have_image = false;
        self.source = Some(Source { width, height, texture, enumerator, processor, view });
        Ok(())
    }

    /// Waits up to `timeout_ms` for the screen to change and takes the new image.
    pub fn acquire(&mut self, timeout_ms: u32) -> Frame {
        unsafe {
            if self.duplication.is_none() {
                if let Err(e) = self.reopen() {
                    log!("screen capture unavailable: {e}");
                    return Frame::Lost;
                }
                log!("screen capture resumed");
            }
            let Some(duplication) = self.duplication.clone() else { return Frame::Lost };
            let Some(source) = self.source.as_ref() else { return Frame::Lost };

            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            match duplication.AcquireNextFrame(timeout_ms, &mut info, &mut resource) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Frame::Idle,
                Err(e) => {
                    log!("screen capture interrupted: {e}");
                    self.duplication = None;
                    return Frame::Lost;
                }
            }

            let mut changed = false;
            if info.LastPresentTime != 0 {
                if let Some(desktop) = resource.as_ref().and_then(|r| r.cast::<ID3D11Texture2D>().ok()) {
                    self.context.CopyResource(&source.texture, &desktop);
                    self.have_image = true;
                    changed = true;
                }
            }
            if self.cursor.enabled && info.LastMouseUpdateTime != 0 {
                let was = (self.cursor.visible, self.cursor.x, self.cursor.y);
                self.cursor.visible = info.PointerPosition.Visible.as_bool();
                self.cursor.x = info.PointerPosition.Position.x;
                self.cursor.y = info.PointerPosition.Position.y;
                if info.PointerShapeBufferSize > 0 {
                    self.cursor.shape.resize(info.PointerShapeBufferSize as usize, 0);
                    let mut needed = 0u32;
                    let mut shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                    if duplication
                        .GetFramePointerShape(info.PointerShapeBufferSize, self.cursor.shape.as_mut_ptr() as *mut _, &mut needed, &mut shape)
                        .is_ok()
                    {
                        self.cursor.kind = shape.Type;
                        self.cursor.width = shape.Width;
                        self.cursor.height = if shape.Type == POINTER_MONOCHROME { shape.Height / 2 } else { shape.Height };
                        self.cursor.pitch = shape.Pitch;
                        changed = true;
                    } else {
                        self.cursor.shape.clear();
                    }
                }
                if was != (self.cursor.visible, self.cursor.x, self.cursor.y) && (was.0 || self.cursor.visible) {
                    changed = true;
                }
            }
            drop(resource);
            let _ = duplication.ReleaseFrame();
            if changed && self.have_image {
                Frame::Updated
            } else {
                Frame::Idle
            }
        }
    }

    pub fn has_image(&self) -> bool {
        self.have_image
    }

    /// Converts the current screen image into the encoder texture `target`.
    pub fn convert(&mut self, target: &ID3D11Texture2D, subresource: u32) -> Result<()> {
        unsafe {
            let Some(source) = self.source.as_ref() else { return Ok(()) };
            let key = target.as_raw() as usize + subresource as usize;
            let out_view = match self.out_views.iter().find(|(k, _)| *k == key) {
                Some((_, view)) => view.clone(),
                None => {
                    let mut desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC::default();
                    if subresource == 0 {
                        desc.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
                        desc.Anonymous.Texture2D = D3D11_TEX2D_VPOV { MipSlice: 0 };
                    } else {
                        desc.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2DARRAY;
                        desc.Anonymous.Texture2DArray = D3D11_TEX2D_ARRAY_VPOV { MipSlice: 0, FirstArraySlice: subresource, ArraySize: 1 };
                    }
                    let mut view = None;
                    self.video_device.CreateVideoProcessorOutputView(target, &source.enumerator, &desc, Some(&mut view))?;
                    let view = view.unwrap();
                    if self.out_views.len() >= 32 {
                        self.out_views.clear();
                    }
                    self.out_views.push((key, view.clone()));
                    view
                }
            };

            let cursor_box = draw_cursor(&self.context, &self.device, &mut self.cursor, source);
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(source.view.clone())),
                ..Default::default()
            };
            let result = self.video_context.VideoProcessorBlt(&source.processor, &out_view, 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            if let Some(area) = cursor_box {
                // Put the untouched pixels back so the next frame starts clean.
                let pitch = (area.right - area.left) * 4;
                self.context.UpdateSubresource(&source.texture, 0, Some(&area), self.cursor.clean.as_ptr() as *const _, pitch, 0);
            }
            result
        }
    }
}

/// Blends the mouse cursor into the source texture. Returns the touched area.
///
/// Only the few pixels under the cursor are read back, so this needs no
/// shaders and costs a fraction of a millisecond.
unsafe fn draw_cursor(context: &ID3D11DeviceContext, device: &ID3D11Device, c: &mut Cursor, source: &Source) -> Option<D3D11_BOX> {
    if !c.enabled || !c.visible || c.shape.is_empty() || c.width == 0 || c.height == 0 {
        return None;
    }
    let left = c.x.max(0);
    let top = c.y.max(0);
    let right = (c.x + c.width as i32).min(source.width as i32);
    let bottom = (c.y + c.height as i32).min(source.height as i32);
    if left >= right || top >= bottom {
        return None;
    }
    let (w, h) = ((right - left) as u32, (bottom - top) as u32);
    let needed = match c.kind {
        POINTER_MONOCHROME => c.pitch as usize * c.height as usize * 2,
        _ => c.pitch as usize * c.height as usize,
    };
    if c.shape.len() < needed {
        return None;
    }

    if !matches!(&c.staging, Some((sw, sh, _)) if *sw >= w && *sh >= h) {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: c.width.max(w),
            Height: c.height.max(h),
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut texture = None;
        device.CreateTexture2D(&desc, None, Some(&mut texture)).ok()?;
        c.staging = Some((desc.Width, desc.Height, texture?));
    }
    let staging = &c.staging.as_ref()?.2;

    let area = D3D11_BOX { left: left as u32, top: top as u32, front: 0, right: right as u32, bottom: bottom as u32, back: 1 };
    context.CopySubresourceRegion(staging, 0, 0, 0, 0, &source.texture, 0, Some(&area));
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).ok()?;
    let row = w as usize * 4;
    c.clean.resize(row * h as usize, 0);
    for y in 0..h as usize {
        let src = std::slice::from_raw_parts((mapped.pData as *const u8).add(y * mapped.RowPitch as usize), row);
        c.clean[y * row..(y + 1) * row].copy_from_slice(src);
    }
    context.Unmap(staging, 0);

    c.blended.clear();
    c.blended.extend_from_slice(&c.clean);
    let pitch = c.pitch as usize;
    for y in 0..h as usize {
        let sy = (top - c.y) as usize + y;
        for x in 0..w as usize {
            let sx = (left - c.x) as usize + x;
            let px = &mut c.blended[y * row + x * 4..y * row + x * 4 + 3];
            match c.kind {
                POINTER_COLOR => {
                    let s = &c.shape[sy * pitch + sx * 4..sy * pitch + sx * 4 + 4];
                    let a = s[3] as u32;
                    for i in 0..3 {
                        px[i] = ((s[i] as u32 * a + px[i] as u32 * (255 - a) + 127) / 255) as u8;
                    }
                }
                POINTER_MASKED_COLOR => {
                    let s = &c.shape[sy * pitch + sx * 4..sy * pitch + sx * 4 + 4];
                    for i in 0..3 {
                        px[i] = if s[3] == 0 { s[i] } else { px[i] ^ s[i] };
                    }
                }
                _ => {
                    let bit = 0x80u8 >> (sx % 8);
                    let and = c.shape[sy * pitch + sx / 8] & bit != 0;
                    let xor = c.shape[(sy + c.height as usize) * pitch + sx / 8] & bit != 0;
                    for v in px.iter_mut() {
                        *v = match (and, xor) {
                            (false, false) => 0,
                            (false, true) => 255,
                            (true, false) => *v,
                            (true, true) => !*v,
                        };
                    }
                }
            }
        }
    }
    context.UpdateSubresource(&source.texture, 0, Some(&area), c.blended.as_ptr() as *const _, row as u32, 0);
    Some(area)
}
