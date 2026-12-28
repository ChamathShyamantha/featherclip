//! The capture thread: grab the screen, encode it, feed the replay buffer.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};

use crate::app::{Feeder, Shared, KEY_INTERVAL};
use crate::capture::{Capture, Frame};
use crate::encoder::{video_type, Encoder, EncoderConfig};
use crate::log;
use crate::mp4::VideoParams;
use crate::util::{now, SEC};

/// Calls `f` for every NAL unit in an Annex-B byte stream.
pub fn for_each_nal(data: &[u8], mut f: impl FnMut(&[u8])) {
    let n = data.len();
    let mut start: Option<usize> = None;
    let mut i = 0;
    while i + 3 <= n {
        if data[i + 2] > 1 {
            i += 3;
        } else if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            if let Some(s) = start {
                let mut end = i;
                while end > s && data[end - 1] == 0 {
                    end -= 1;
                }
                f(&data[s..end]);
            }
            start = Some(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    if let Some(s) = start {
        f(&data[s..n]);
    }
}

/// Receives encoded frames, converts them to MP4's length-prefixed layout and
/// hands them to the replay buffer and to an active recording.
struct VideoSink {
    shared: Arc<Shared>,
    feeder: Feeder,
    scratch: Vec<u8>,
    sps: Vec<u8>,
    pps: Vec<u8>,
    width: u32,
    height: u32,
    fps: u32,
    last_key: i64,
    last_pts: i64,
    reordered: bool,
}

impl VideoSink {
    fn packet(&mut self, pts: i64, annexb: &[u8]) {
        let (scratch, sps, pps) = (&mut self.scratch, &mut self.sps, &mut self.pps);
        scratch.clear();
        let mut key = false;
        let mut params_changed = false;
        for_each_nal(annexb, |nal| {
            let Some(&header) = nal.first() else { return };
            match header & 0x1F {
                7 => {
                    if sps.as_slice() != nal {
                        *sps = nal.to_vec();
                        params_changed = true;
                    }
                }
                8 => {
                    if pps.as_slice() != nal {
                        *pps = nal.to_vec();
                        params_changed = true;
                    }
                }
                9 => {} // access unit delimiter
                kind => {
                    key |= kind == 5;
                    scratch.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                    scratch.extend_from_slice(nal);
                }
            }
        });
        if params_changed {
            self.publish_params();
        }
        if self.scratch.is_empty() {
            return;
        }
        if pts <= self.last_pts && !self.reordered {
            self.reordered = true;
            log!("warning: encoder returned frames out of order; clips may stutter");
        }
        self.last_pts = pts;
        if key {
            self.last_key = pts;
        }
        if let Some(recording) = self.shared.recording.lock().unwrap().as_mut() {
            recording.video(pts, key, &self.scratch);
        }
        self.feeder.push(&self.shared.video, pts, key, &self.scratch);
    }

    /// Takes SPS/PPS from a separate header blob (Annex-B).
    fn header(&mut self, annexb: &[u8]) {
        let (sps, pps) = (&mut self.sps, &mut self.pps);
        for_each_nal(annexb, |nal| match nal.first().map(|h| h & 0x1F) {
            Some(7) => *sps = nal.to_vec(),
            Some(8) => *pps = nal.to_vec(),
            _ => {}
        });
        self.publish_params();
    }

    fn has_params(&self) -> bool {
        !self.sps.is_empty() && !self.pps.is_empty()
    }

    fn publish_params(&mut self) {
        if self.has_params() {
            *self.shared.video_params.lock().unwrap() = Some(VideoParams {
                width: self.width,
                height: self.height,
                fps: self.fps,
                sps: self.sps.clone(),
                pps: self.pps.clone(),
            });
        }
    }
}

/// The device manager lets the encoder use our D3D device; the allocator
/// hands out a small pool of NV12 textures and recycles each one once the
/// encoder has finished reading it.
unsafe fn make_pool(device: &ID3D11Device, cfg: &EncoderConfig) -> windows::core::Result<(IMFDXGIDeviceManager, IMFVideoSampleAllocatorEx)> {
    let mut token = 0u32;
    let mut manager = None;
    MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
    let manager = manager.unwrap();
    manager.ResetDevice(device, token)?;

    let mut raw = std::ptr::null_mut();
    MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut raw)?;
    let allocator = IMFVideoSampleAllocatorEx::from_raw(raw);
    allocator.SetDirectXManager(&manager)?;
    let mut attrs = None;
    MFCreateAttributes(&mut attrs, 2)?;
    let attrs = attrs.unwrap();
    attrs.SetUINT32(&MF_SA_D3D11_BINDFLAGS, D3D11_BIND_RENDER_TARGET.0 as u32)?;
    let ty = video_type(&MFVideoFormat_NV12, cfg)?;
    allocator.InitializeSampleAllocatorEx(2, 8, &attrs, &ty)?;
    Ok((manager, allocator))
}

pub fn run(shared: Arc<Shared>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
    let mut reported = false;
    while !shared.stopping() {
        match session(&shared) {
            Ok(()) => break,
            Err(e) => {
                log!("capture stopped: {e}");
                *shared.status.lock().unwrap() = format!("not capturing: {e}");
                if !reported {
                    reported = true;
                    crate::tray::post_note("Featherclip cannot capture", &e);
                }
                for _ in 0..20 {
                    if shared.stopping() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
}

/// Runs capture until the app stops (Ok) or something breaks (Err).
fn session(shared: &Arc<Shared>) -> Result<(), String> {
    let cfg = &shared.cfg;
    let fps = cfg.fps as i64;
    let mut capture = Capture::new(cfg)?;
    let ecfg = EncoderConfig {
        width: capture.out_width,
        height: capture.out_height,
        fps: cfg.fps,
        bitrate: cfg.bitrate_kbps * 1000,
        gop: cfg.fps * KEY_INTERVAL as u32,
        software: cfg.encoder == "software",
    };
    let (manager, allocator) = unsafe { make_pool(&capture.device, &ecfg) }.map_err(|e| format!("could not set up GPU frame pool: {e}"))?;
    let mut encoder = Encoder::new(&ecfg, &manager).map_err(|e| format!("no usable H.264 encoder ({e})"))?;

    // Packets from an earlier encoder cannot be mixed with this one's.
    shared.video.lock().unwrap().clear();
    let mut sink = VideoSink {
        shared: shared.clone(),
        feeder: Feeder::default(),
        scratch: Vec::with_capacity(256 * 1024),
        sps: Vec::new(),
        pps: Vec::new(),
        width: ecfg.width,
        height: ecfg.height,
        fps: cfg.fps,
        last_key: i64::MIN / 2,
        last_pts: i64::MIN,
        reordered: false,
    };
    if let Some(header) = encoder.sequence_header() {
        sink.header(&header);
    }

    let (sw, sh) = capture.source_size();
    let status = format!(
        "{}x{} -> {}x{} @ {} fps, {} kbit/s, {} [{}] on {}",
        sw,
        sh,
        ecfg.width,
        ecfg.height,
        cfg.fps,
        cfg.bitrate_kbps,
        encoder.name,
        if encoder.hardware { "GPU" } else { "CPU" },
        capture.adapter_name
    );
    log!("capturing {status}");
    *shared.status.lock().unwrap() = status;

    let interval = SEC / fps;
    let mut slot = -1i64;
    let mut next_due = 0i64;
    let mut last_frame_at = now();
    let mut last_force = i64::MIN / 2;
    let mut pool_warned = false;

    while !shared.stopping() {
        let t = now();
        if t < next_due {
            std::thread::sleep(Duration::from_nanos((next_due - t) as u64 * 100));
        }
        let frame = capture.acquire(100);
        let t = now();
        match frame {
            Frame::Updated => {}
            Frame::Idle => {
                encoder.poll(&mut |pts, data| sink.packet(pts, data)).map_err(|e| format!("encoder failed: {e}"))?;
                // Re-send the unchanged screen once a second so the buffer
                // always covers "now", at close to zero cost.
                if !capture.has_image() || t - last_frame_at < SEC {
                    next_due = t + interval / 2;
                    continue;
                }
            }
            Frame::Lost => {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }
        }

        // Snap the frame to a fixed grid of 1/fps slots.
        let mut n = (t + interval / 2) / interval;
        if n <= slot {
            n = slot + 1;
        }
        slot = n;
        let pts = n * SEC / fps;
        let force = shared.force_key.swap(false, Ordering::Relaxed) || pts - sink.last_key.max(last_force) >= KEY_INTERVAL * SEC * 5 / 4;
        if force {
            last_force = pts;
        }

        unsafe {
            let sample = match allocator.AllocateSample() {
                Ok(sample) => sample,
                Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => {
                    if !pool_warned {
                        pool_warned = true;
                        log!("warning: encoder is falling behind, dropping frames");
                    }
                    encoder.poll(&mut |pts, data| sink.packet(pts, data)).map_err(|e| format!("encoder failed: {e}"))?;
                    next_due = t + interval / 2;
                    continue;
                }
                Err(e) => return Err(format!("could not allocate a frame: {e}")),
            };
            let result: windows::core::Result<()> = (|| {
                let buffer = sample.GetBufferByIndex(0)?;
                let dxgi: IMFDXGIBuffer = buffer.cast()?;
                let mut texture: Option<ID3D11Texture2D> = None;
                dxgi.GetResource(&ID3D11Texture2D::IID, &mut texture as *mut _ as *mut *mut core::ffi::c_void)?;
                let subresource = dxgi.GetSubresourceIndex()?;
                if let Some(texture) = &texture {
                    capture.convert(texture, subresource)?;
                }
                if let Ok(len) = buffer.cast::<IMF2DBuffer>().and_then(|b| b.GetContiguousLength()) {
                    buffer.SetCurrentLength(len)?;
                }
                sample.SetSampleTime(pts)?;
                sample.SetSampleDuration(interval)?;
                encoder.encode(&sample, force, &mut |pts, data| sink.packet(pts, data))
            })();
            result.map_err(|e| format!("encoding failed: {e}"))?;
        }

        shared.frames.fetch_add(1, Ordering::Relaxed);
        last_frame_at = t;
        next_due = (n + 1) * SEC / fps - interval * 2 / 5;
        if !sink.has_params() {
            if let Some(header) = encoder.sequence_header() {
                sink.header(&header);
            }
        }
    }
    // Flush the last frames into the buffer / recording before shutting down.
    encoder.finish(&mut |pts, data| sink.packet(pts, data));
    // We only get here when the app is quitting. GPU drivers are prone to
    // crash when torn down while their worker threads wind down, and Windows
    // reclaims everything at exit anyway, so skip the teardown.
    std::mem::forget((encoder, allocator, manager, capture));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::for_each_nal;

    #[test]
    fn splits_annex_b() {
        let data = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9, 9, 9];
        let mut nals = Vec::new();
        for_each_nal(&data, |n| nals.push(n.to_vec()));
        assert_eq!(nals, vec![vec![0x67, 1, 2], vec![0x68, 3], vec![0x65, 9, 9, 9]]);
    }

    #[test]
    fn handles_empty_and_garbage() {
        let mut count = 0;
        for_each_nal(&[], |_| count += 1);
        for_each_nal(&[1, 2, 3, 4, 5], |_| count += 1);
        assert_eq!(count, 0);
    }
}
