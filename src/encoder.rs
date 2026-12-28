//! H.264 encoding through Media Foundation.
//!
//! Prefers the GPU vendor's hardware encoder (NVENC, Quick Sync, AMF), which
//! takes D3D11 textures directly so frames never touch system memory. Falls
//! back to Microsoft's software encoder when no hardware encoder works.

use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use windows::core::{Interface, Result, GUID, PWSTR};
use windows::Win32::Foundation::VARIANT_BOOL;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_UI4};

use crate::log;

pub struct EncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Bits per second.
    pub bitrate: u32,
    /// Frames between key frames.
    pub gop: u32,
    pub software: bool,
}

pub struct Encoder {
    mft: IMFTransform,
    /// What the encoder was made from; it has to be told when we are done.
    activate: IMFActivate,
    /// Present for asynchronous (hardware) encoders.
    events: Option<IMFMediaEventGenerator>,
    codec: Option<ICodecAPI>,
    /// How many frames the encoder has asked for.
    need_input: u32,
    /// Our own output sample, for encoders that do not allocate theirs.
    out_sample: Option<IMFSample>,
    finished: bool,
    pub name: String,
    pub hardware: bool,
}

fn var_u32(value: u32) -> VARIANT {
    let mut v = VARIANT::default();
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_UI4;
        inner.Anonymous.ulVal = value;
    }
    v
}

fn var_bool(value: bool) -> VARIANT {
    let mut v = VARIANT::default();
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = VARIANT_BOOL(if value { -1 } else { 0 });
    }
    v
}

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

/// A video media type with the fields every stage agrees on.
pub fn video_type(subtype: &GUID, cfg: &EncoderConfig) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack(cfg.width, cfg.height))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack(cfg.fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        Ok(t)
    }
}

fn enumerate(flags: MFT_ENUM_FLAG) -> Vec<IMFActivate> {
    unsafe {
        let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        if MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, None, Some(&output), &mut list, &mut count).is_err() || list.is_null() {
            return Vec::new();
        }
        let found = (0..count as usize).filter_map(|i| (*list.add(i)).take()).collect();
        CoTaskMemFree(Some(list as *const _));
        found
    }
}

fn friendly_name(activate: &IMFActivate) -> String {
    unsafe {
        let mut text = PWSTR::null();
        let mut len = 0u32;
        if activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut text, &mut len).is_err() || text.is_null() {
            return "H.264 encoder".into();
        }
        let name = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0 as *const _));
        name
    }
}

impl Encoder {
    /// Opens the best available encoder. `manager` shares the capture device
    /// with hardware encoders so they can read its textures.
    pub fn new(cfg: &EncoderConfig, manager: &IMFDXGIDeviceManager) -> std::result::Result<Encoder, String> {
        let attempts: &[(MFT_ENUM_FLAG, bool)] = if cfg.software {
            &[(MFT_ENUM_FLAG_SYNCMFT, false)]
        } else {
            &[(MFT_ENUM_FLAG_HARDWARE, true), (MFT_ENUM_FLAG_SYNCMFT, false)]
        };
        let mut last_error = String::from("no H.264 encoder is installed");
        for &(flag, hardware) in attempts {
            for activate in enumerate(MFT_ENUM_FLAG(flag.0 | MFT_ENUM_FLAG_SORTANDFILTER.0)) {
                let name = friendly_name(&activate);
                match unsafe { Encoder::open(&activate, cfg, hardware.then_some(manager), &name) } {
                    Ok(encoder) => return Ok(encoder),
                    Err(e) => {
                        log!("encoder \"{name}\" not usable: {e}");
                        last_error = format!("{name}: {e}");
                        unsafe {
                            let _ = activate.ShutdownObject();
                        }
                    }
                }
            }
        }
        Err(last_error)
    }

    unsafe fn open(
        activate: &IMFActivate,
        cfg: &EncoderConfig,
        manager: Option<&IMFDXGIDeviceManager>,
        name: &str,
    ) -> Result<Encoder> {
        let mft: IMFTransform = activate.ActivateObject()?;
        let mut is_async = false;
        if let Ok(attrs) = mft.GetAttributes() {
            is_async = attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0;
            if is_async {
                attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            }
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
        }
        if let Some(manager) = manager {
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
        }

        let codec = mft.cast::<ICodecAPI>().ok();
        if let Some(codec) = &codec {
            // One frame in, one frame out, no B-frames: packets leave in
            // display order and the replay buffer is never a frame behind.
            let _ = codec.SetValue(&CODECAPI_AVLowLatencyMode, &var_bool(true));
            let _ = codec.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &var_u32(0));
            let _ = codec.SetValue(&CODECAPI_AVEncMPVGOPSize, &var_u32(cfg.gop));
            let vbr = codec
                .SetValue(&CODECAPI_AVEncCommonRateControlMode, &var_u32(eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32))
                .is_ok();
            if vbr {
                let _ = codec.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &var_u32(cfg.bitrate + cfg.bitrate / 2));
            } else {
                let _ = codec.SetValue(&CODECAPI_AVEncCommonRateControlMode, &var_u32(eAVEncCommonRateControlMode_CBR.0 as u32));
            }
            let _ = codec.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &var_u32(cfg.bitrate));
        }

        let output = video_type(&MFVideoFormat_H264, cfg)?;
        output.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate)?;
        output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        mft.SetOutputType(0, &output, 0)?;
        let input = video_type(&MFVideoFormat_NV12, cfg)?;
        mft.SetInputType(0, &input, 0)?;

        let info = mft.GetOutputStreamInfo(0)?;
        let provides = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32 != 0;
        let out_sample = if provides {
            None
        } else {
            let sample = MFCreateSample()?;
            let buffer = MFCreateMemoryBuffer(info.cbSize.max(1 << 20))?;
            sample.AddBuffer(&buffer)?;
            Some(sample)
        };
        let events = if is_async { Some(mft.cast::<IMFMediaEventGenerator>()?) } else { None };

        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(Encoder {
            mft,
            activate: activate.clone(),
            events,
            codec,
            need_input: 0,
            out_sample,
            finished: false,
            name: name.to_string(),
            hardware: manager.is_some(),
        })
    }

    /// Feeds one frame. Finished packets are handed to `sink` as
    /// (timestamp, Annex-B bytes); a packet may arrive during a later call.
    pub fn encode(&mut self, sample: &IMFSample, force_key: bool, sink: &mut dyn FnMut(i64, &[u8])) -> Result<()> {
        unsafe {
            if force_key {
                if let Some(codec) = &self.codec {
                    let _ = codec.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &var_u32(1));
                }
            }
            if let Some(events) = self.events.clone() {
                while self.need_input == 0 {
                    self.pump(&events, true, sink)?;
                }
                self.mft.ProcessInput(0, sample, 0)?;
                self.need_input -= 1;
                while self.pump(&events, false, sink)? {}
            } else {
                loop {
                    match self.mft.ProcessInput(0, sample, 0) {
                        Ok(()) => break,
                        Err(e) if e.code() == MF_E_NOTACCEPTING => {
                            if !self.output(sink)? {
                                return Err(e);
                            }
                        }
                        Err(e) => return Err(e),
                    }
                }
                while self.output(sink)? {}
            }
        }
        Ok(())
    }

    /// Collects packets that finished since the last call, without feeding a frame.
    pub fn poll(&mut self, sink: &mut dyn FnMut(i64, &[u8])) -> Result<()> {
        if let Some(events) = self.events.clone() {
            unsafe { while self.pump(&events, false, sink)? {} }
        }
        Ok(())
    }

    /// SPS/PPS in Annex-B form, for encoders that do not repeat them in the stream.
    pub fn sequence_header(&self) -> Option<Vec<u8>> {
        unsafe {
            let ty = self.mft.GetOutputCurrentType(0).ok()?;
            let mut data = std::ptr::null_mut();
            let mut len = 0u32;
            ty.GetAllocatedBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut data, &mut len).ok()?;
            if data.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(data, len as usize).to_vec();
            CoTaskMemFree(Some(data as *const _));
            Some(bytes)
        }
    }

    /// Handles one encoder event. Returns false when none was waiting.
    unsafe fn pump(&mut self, events: &IMFMediaEventGenerator, block: bool, sink: &mut dyn FnMut(i64, &[u8])) -> Result<bool> {
        let flags = if block { MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0) } else { MF_EVENT_FLAG_NO_WAIT };
        let event = match events.GetEvent(flags) {
            Ok(event) => event,
            Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(false),
            Err(e) => return Err(e),
        };
        let kind = event.GetType()?;
        if kind == METransformNeedInput.0 as u32 {
            self.need_input += 1;
        } else if kind == METransformHaveOutput.0 as u32 {
            self.output(sink)?;
        }
        Ok(true)
    }

    /// Pulls one packet out of the encoder. Returns false when it has none.
    unsafe fn output(&mut self, sink: &mut dyn FnMut(i64, &[u8])) -> Result<bool> {
        if let Some(sample) = &self.out_sample {
            if let Ok(buffer) = sample.GetBufferByIndex(0) {
                let _ = buffer.SetCurrentLength(0);
            }
        }
        let mut out = MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(self.out_sample.clone()),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        };
        let mut status = 0u32;
        let result = self.mft.ProcessOutput(0, std::slice::from_mut(&mut out), &mut status);
        let sample = ManuallyDrop::take(&mut out.pSample);
        ManuallyDrop::drop(&mut out.pEvents);
        match result {
            Ok(()) => {
                if let Some(sample) = sample {
                    let pts = sample.GetSampleTime().unwrap_or(0);
                    let buffer = sample.ConvertToContiguousBuffer()?;
                    let mut data = std::ptr::null_mut();
                    let mut len = 0u32;
                    buffer.Lock(&mut data, None, Some(&mut len))?;
                    if !data.is_null() && len > 0 {
                        sink(pts, std::slice::from_raw_parts(data, len as usize));
                    }
                    let _ = buffer.Unlock();
                }
                Ok(true)
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(false),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                let ty = self.mft.GetOutputAvailableType(0, 0)?;
                self.mft.SetOutputType(0, &ty, 0)?;
                Ok(true)
            }
            Err(e) => Err(e),
        }
    }
}

impl Encoder {
    /// Lets the encoder finish every frame it still holds, delivering the
    /// packets to `sink`. Must run before the encoder is released: hardware
    /// encoders work on their own threads and crash if torn down mid-frame.
    pub fn finish(&mut self, sink: &mut dyn FnMut(i64, &[u8])) {
        if self.finished {
            return;
        }
        self.finished = true;
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
            if let Some(events) = self.events.clone() {
                // Wait for "drain complete", then until the encoder's worker
                // threads have gone quiet: they may still post an event or two.
                let deadline = Instant::now() + Duration::from_secs(2);
                let mut drained = false;
                let mut last_event = Instant::now();
                loop {
                    match events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                        Ok(event) => {
                            last_event = Instant::now();
                            let kind = event.GetType().unwrap_or(0);
                            if kind == METransformHaveOutput.0 as u32 {
                                let _ = self.output(sink);
                            } else if kind == METransformDrainComplete.0 as u32 {
                                drained = true;
                            }
                        }
                        Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                            let now = Instant::now();
                            if now >= deadline || (drained && now - last_event >= Duration::from_millis(40)) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        Err(_) => break,
                    }
                }
            } else {
                while let Ok(true) = self.output(sink) {}
            }
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.finish(&mut |_, _| {});
        unsafe {
            if let Ok(shutdown) = self.mft.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
            let _ = self.activate.ShutdownObject();
        }
    }
}
