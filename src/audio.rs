//! The audio thread: capture what the PC is playing (WASAPI loopback),
//! encode it to AAC and feed the replay buffer.

use std::mem::ManuallyDrop;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use windows::core::{Result, GUID};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

use crate::app::{Feeder, Shared};
use crate::log;
use crate::mp4::AudioParams;
use crate::util::{from_qpc, now, SEC};

const RATE: u32 = 48_000;
const CHANNELS: u32 = 2;
/// Samples per channel in one AAC frame.
const FRAME: usize = 1024;
const CLSID_AAC_ENCODER: GUID = GUID::from_u128(0x93af0c51_2275_45d2_a35b_f2ba21caed00);

/// Microsoft's AAC encoder, fed exactly one frame of PCM at a time.
struct Aac {
    mft: IMFTransform,
    out_sample: IMFSample,
    out_buffer: IMFMediaBuffer,
}

impl Aac {
    unsafe fn new(bitrate: u32) -> Result<Aac> {
        let mft: IMFTransform = CoCreateInstance(&CLSID_AAC_ENCODER, None, CLSCTX_INPROC_SERVER)?;

        let input = MFCreateMediaType()?;
        input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        input.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        input.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        input.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
        input.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CHANNELS)?;
        input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, CHANNELS * 2)?;
        input.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE * CHANNELS * 2)?;

        let output = MFCreateMediaType()?;
        output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        output.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        output.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        output.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
        output.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CHANNELS)?;
        output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bitrate / 8)?;
        output.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?; // raw AAC frames, no ADTS headers
        output.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?; // AAC-LC

        if mft.SetInputType(0, &input, 0).is_ok() {
            mft.SetOutputType(0, &output, 0)?;
        } else {
            mft.SetOutputType(0, &output, 0)?;
            mft.SetInputType(0, &input, 0)?;
        }
        let info = mft.GetOutputStreamInfo(0)?;
        let out_sample = MFCreateSample()?;
        let out_buffer = MFCreateMemoryBuffer(info.cbSize.max(8192))?;
        out_sample.AddBuffer(&out_buffer)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(Aac { mft, out_sample, out_buffer })
    }

    /// Encodes one frame of interleaved 16-bit PCM; `sink` gets each AAC frame.
    unsafe fn encode(&mut self, pcm: &[i16], time: i64, sink: &mut dyn FnMut(&[u8])) -> Result<()> {
        let bytes = (pcm.len() * 2) as u32;
        let buffer = MFCreateMemoryBuffer(bytes)?;
        let mut data = std::ptr::null_mut();
        buffer.Lock(&mut data, None, None)?;
        std::ptr::copy_nonoverlapping(pcm.as_ptr() as *const u8, data, bytes as usize);
        buffer.Unlock()?;
        buffer.SetCurrentLength(bytes)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        // The encoder refuses input without timestamps.
        sample.SetSampleTime(time)?;
        sample.SetSampleDuration((pcm.len() / CHANNELS as usize) as i64 * SEC / RATE as i64)?;
        self.mft.ProcessInput(0, &sample, 0)?;

        loop {
            self.out_buffer.SetCurrentLength(0)?;
            let mut out = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(Some(self.out_sample.clone())),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            };
            let mut status = 0u32;
            let result = self.mft.ProcessOutput(0, std::slice::from_mut(&mut out), &mut status);
            ManuallyDrop::drop(&mut out.pSample);
            ManuallyDrop::drop(&mut out.pEvents);
            match result {
                Ok(()) => {
                    let mut data = std::ptr::null_mut();
                    let mut len = 0u32;
                    self.out_buffer.Lock(&mut data, None, Some(&mut len))?;
                    if len > 0 {
                        sink(std::slice::from_raw_parts(data, len as usize));
                    }
                    self.out_buffer.Unlock()?;
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    }
}

/// Turns a stream of PCM into timestamped AAC packets on a gap-free timeline.
struct Track {
    shared: Arc<Shared>,
    aac: Aac,
    feeder: Feeder,
    /// App time of the first sample.
    anchor: i64,
    /// Samples (per channel) accepted so far.
    frames_in: i64,
    /// AAC frames produced so far.
    frames_out: i64,
    /// PCM blocks handed to the encoder so far.
    blocks_in: i64,
    block: Vec<i16>,
    /// Packets are going into the replay buffer.
    buffering: bool,
}

impl Track {
    fn feed(&mut self, mut pcm: &[i16]) -> Result<()> {
        let full = FRAME * CHANNELS as usize;
        self.frames_in += (pcm.len() / CHANNELS as usize) as i64;
        while !pcm.is_empty() {
            let take = (full - self.block.len()).min(pcm.len());
            self.block.extend_from_slice(&pcm[..take]);
            pcm = &pcm[take..];
            if self.block.len() == full {
                let (shared, feeder, anchor, frames_out, buffering) = (&self.shared, &mut self.feeder, self.anchor, &mut self.frames_out, &mut self.buffering);
                let time = self.blocks_in * FRAME as i64 * SEC / RATE as i64;
                self.blocks_in += 1;
                unsafe {
                    self.aac.encode(&self.block, time, &mut |packet| {
                        let pts = anchor + *frames_out * FRAME as i64 * SEC / RATE as i64;
                        *frames_out += 1;
                        if let Some(recording) = shared.recording.lock().unwrap().as_mut() {
                            recording.audio(pts, packet);
                        }
                        if shared.replay() {
                            feeder.push(&shared.audio, pts, true, packet);
                            *buffering = true;
                        } else if *buffering {
                            // Instant replay went off during a recording.
                            if let Ok(mut ring) = shared.audio.try_lock() {
                                ring.clear();
                                *feeder = Feeder::default();
                                *buffering = false;
                            }
                        }
                    })?;
                }
                self.block.clear();
            }
        }
        Ok(())
    }

    fn silence(&mut self, mut frames: i64) -> Result<()> {
        const ZERO: [i16; FRAME * CHANNELS as usize] = [0; FRAME * CHANNELS as usize];
        while frames > 0 {
            let n = frames.min(FRAME as i64) as usize;
            self.feed(&ZERO[..n * CHANNELS as usize])?;
            frames -= n as i64;
        }
        Ok(())
    }

    /// How many samples should exist by app time `t`, minus how many do.
    fn gap(&self, t: i64) -> i64 {
        (t - self.anchor) * RATE as i64 / SEC - self.frames_in
    }
}

unsafe fn default_device(enumerator: &IMMDeviceEnumerator) -> Result<(IMMDevice, String)> {
    let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
    let id = device.GetId()?;
    let name = id.to_string().unwrap_or_default();
    CoTaskMemFree(Some(id.0 as *const _));
    Ok((device, name))
}

/// Captures until the app stops, nothing needs sound any more, or the
/// default playback device changes.
unsafe fn session(shared: &Arc<Shared>) -> Result<()> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let (device, device_id) = default_device(&enumerator)?;
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    // Ask Windows to convert whatever the device uses into 48 kHz stereo.
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * CHANNELS * 2,
        nBlockAlign: (CHANNELS * 2) as u16,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        SEC / 2,
        0,
        &format,
        None,
    )?;
    let capture: IAudioCaptureClient = client.GetService()?;
    let bitrate = shared.cfg.audio_bitrate();
    let mut track = Track {
        shared: shared.clone(),
        aac: Aac::new(bitrate)?,
        feeder: Feeder::default(),
        anchor: now(),
        frames_in: 0,
        frames_out: 0,
        blocks_in: 0,
        block: Vec::with_capacity(FRAME * CHANNELS as usize),
        buffering: false,
    };
    *shared.audio_params.lock().unwrap() = Some(AudioParams { sample_rate: RATE, channels: CHANNELS as u16, bitrate });
    client.Start()?;
    log!("audio: capturing system sound, AAC {} kbit/s", bitrate / 1000);
    shared.audio_live.store(true, Ordering::Relaxed);
    let ended = capture_loop(shared, &enumerator, &device_id, &capture, &mut track);
    shared.audio_live.store(false, Ordering::Relaxed);
    let _ = client.Stop();
    ended
}

unsafe fn capture_loop(shared: &Arc<Shared>, enumerator: &IMMDeviceEnumerator, device_id: &str, capture: &IAudioCaptureClient, track: &mut Track) -> Result<()> {
    let mut last_packet = now();
    let mut last_device_check = now();
    while !shared.stopping() && shared.wants_capture() {
        std::thread::sleep(Duration::from_millis(10));
        loop {
            if capture.GetNextPacketSize()? == 0 {
                break;
            }
            let mut data = std::ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            let mut qpc = 0u64;
            capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;
            let gap = track.gap(from_qpc(qpc as i64));
            let mut skip = 0usize;
            if gap > RATE as i64 * 30 / 1000 {
                // Nothing was playing for a while: keep the timeline continuous.
                if gap > RATE as i64 * 3600 {
                    track.anchor = from_qpc(qpc as i64);
                    track.frames_in = 0;
                    track.frames_out = 0;
                    track.block.clear();
                } else {
                    track.silence(gap)?;
                }
            } else if gap < -(RATE as i64 * 60 / 1000) {
                // The device clock runs fast: drop a little to stay in sync.
                skip = ((-gap) as usize).min(frames as usize);
            }
            let result = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                track.silence(frames as i64 - skip as i64)
            } else {
                let pcm = std::slice::from_raw_parts(data as *const i16, frames as usize * CHANNELS as usize);
                track.feed(&pcm[skip * CHANNELS as usize..])
            };
            capture.ReleaseBuffer(frames)?;
            result?;
            last_packet = now();
        }

        let t = now();
        if t - last_packet > SEC / 5 {
            // Loopback delivers nothing while the PC is silent.
            let gap = track.gap(t - SEC / 10);
            if gap > 0 {
                track.silence(gap)?;
            }
        }
        if t - last_device_check > 2 * SEC {
            last_device_check = t;
            match default_device(enumerator) {
                Ok((_, id)) if id == device_id => {}
                _ => {
                    log!("audio: playback device changed");
                    break;
                }
            }
        }
    }
    Ok(())
}

pub fn run(shared: Arc<Shared>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut warned = false;
    while !shared.stopping() {
        if !shared.wants_capture() {
            // Nothing is listening: let go of the sound device and the
            // encoder, and of what the replay buffer held.
            shared.audio.lock().unwrap().clear();
            while !shared.stopping() && !shared.wants_capture() {
                std::thread::sleep(Duration::from_millis(30));
            }
            continue;
        }
        let pause = match unsafe { session(&shared) } {
            Ok(()) => {
                warned = false;
                2
            }
            Err(e) => {
                if !warned {
                    warned = true;
                    log!("audio: capture unavailable ({e}); will keep retrying");
                }
                20
            }
        };
        for _ in 0..pause {
            if shared.stopping() {
                return;
            }
            if !shared.wants_capture() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}
