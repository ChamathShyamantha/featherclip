//! A minimal MP4 writer for H.264 video + AAC audio.
//!
//! Two front ends share the same table builder:
//! * [`write_clip`] dumps a slice of the replay ring in one pass, with the
//!   index (`moov`) placed first so the file starts playing instantly anywhere.
//! * [`Mp4Stream`] appends samples as they are encoded during a recording and
//!   writes the index when the recording stops.

use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::ring::Ring;
use crate::util::SEC;

#[derive(Clone, PartialEq)]
pub struct VideoParams {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq)]
pub struct AudioParams {
    pub sample_rate: u32,
    pub channels: u16,
    /// Bits per second.
    pub bitrate: u32,
}

/// Video timestamps are frame slots; each slot is this many timescale ticks.
const TICKS_PER_FRAME: u32 = 100;
const AAC_FRAME: u32 = 1024;
/// Samples of one track are grouped into chunks of about this much time.
const INTERLEAVE: i64 = SEC / 2;

fn video_tick(pts: i64, base: i64, fps: u32) -> u64 {
    let frames = ((pts - base).max(0) as i128 * fps as i128 + (SEC / 2) as i128) / SEC as i128;
    frames as u64 * TICKS_PER_FRAME as u64
}

fn audio_tick(pts: i64, base: i64, rate: u32) -> u64 {
    (((pts - base).max(0) as i128 * rate as i128 + (SEC / 2) as i128) / SEC as i128) as u64
}

/// Half an AAC frame, used to pick the audio packet closest to a video time.
pub fn half_audio_frame(rate: u32) -> i64 {
    AAC_FRAME as i64 * SEC / rate.max(1) as i64 / 2
}

/// Sample tables for one track.
struct Track {
    timescale: u32,
    sizes: Vec<u32>,
    /// Run-length (count, duration) pairs.
    stts: Vec<(u32, u32)>,
    /// 1-based numbers of the key frames.
    sync: Vec<u32>,
    /// (byte offset, sample count) per chunk.
    chunks: Vec<(u64, u32)>,
    last_tick: Option<u64>,
    tail: u32,
    duration: u64,
    finished: bool,
}

impl Track {
    fn new(timescale: u32, tail: u32) -> Track {
        Track {
            timescale,
            sizes: Vec::new(),
            stts: Vec::new(),
            sync: Vec::new(),
            chunks: Vec::new(),
            last_tick: None,
            tail,
            duration: 0,
            finished: false,
        }
    }

    fn add(&mut self, tick: u64, size: u32, key: bool, offset: u64, new_chunk: bool) {
        let tick = match self.last_tick {
            Some(prev) => {
                let delta = tick.saturating_sub(prev).clamp(1, u32::MAX as u64) as u32;
                self.push_delta(delta);
                prev + delta as u64
            }
            None => tick,
        };
        self.last_tick = Some(tick);
        self.sizes.push(size);
        if key {
            self.sync.push(self.sizes.len() as u32);
        }
        match self.chunks.last_mut() {
            Some(last) if !new_chunk => last.1 += 1,
            _ => self.chunks.push((offset, 1)),
        }
    }

    fn push_delta(&mut self, delta: u32) {
        self.duration += delta as u64;
        match self.stts.last_mut() {
            Some(last) if last.1 == delta => last.0 += 1,
            _ => self.stts.push((1, delta)),
        }
    }

    /// Gives the final sample its duration. Call once, after the last `add`.
    fn finish(&mut self) {
        if !self.finished && !self.sizes.is_empty() {
            self.push_delta(self.tail);
        }
        self.finished = true;
    }

    fn is_empty(&self) -> bool {
        self.sizes.is_empty()
    }

    fn millis(&self) -> u64 {
        self.duration * 1000 / self.timescale.max(1) as u64
    }
}

// ---------------------------------------------------------------- box writing

fn u16b(o: &mut Vec<u8>, v: u16) {
    o.extend_from_slice(&v.to_be_bytes());
}
fn u32b(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&v.to_be_bytes());
}
fn u64b(o: &mut Vec<u8>, v: u64) {
    o.extend_from_slice(&v.to_be_bytes());
}
fn zeros(o: &mut Vec<u8>, n: usize) {
    o.resize(o.len() + n, 0);
}

fn boxed(o: &mut Vec<u8>, name: &[u8; 4], body: impl FnOnce(&mut Vec<u8>)) {
    let start = o.len();
    zeros(o, 4);
    o.extend_from_slice(name);
    body(o);
    let size = (o.len() - start) as u32;
    o[start..start + 4].copy_from_slice(&size.to_be_bytes());
}

fn full(o: &mut Vec<u8>, name: &[u8; 4], version: u8, flags: u32, body: impl FnOnce(&mut Vec<u8>)) {
    boxed(o, name, |o| {
        u32b(o, ((version as u32) << 24) | flags);
        body(o);
    });
}

fn matrix(o: &mut Vec<u8>) {
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        u32b(o, v);
    }
}

fn ftyp() -> Vec<u8> {
    let mut o = Vec::with_capacity(32);
    boxed(&mut o, b"ftyp", |o| {
        o.extend_from_slice(b"isom");
        u32b(o, 0x200);
        o.extend_from_slice(b"isomiso2avc1mp41");
    });
    o
}

/// Seconds since 1904-01-01, the MP4 epoch.
fn mp4_time() -> u32 {
    let unix = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    (unix + 2_082_844_800) as u32
}

/// AAC-LC AudioSpecificConfig.
fn audio_specific_config(rate: u32, channels: u16) -> [u8; 2] {
    const RATES: [u32; 12] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000];
    let idx = RATES.iter().position(|&r| r == rate).unwrap_or(3) as u16;
    ((2u16 << 11) | (idx << 7) | (channels << 3)).to_be_bytes()
}

enum Media<'a> {
    Video(&'a VideoParams),
    Audio(&'a AudioParams),
}

fn sample_entry(o: &mut Vec<u8>, media: &Media) {
    match media {
        Media::Video(v) => boxed(o, b"avc1", |o| {
            zeros(o, 6);
            u16b(o, 1); // data reference index
            zeros(o, 16);
            u16b(o, v.width as u16);
            u16b(o, v.height as u16);
            u32b(o, 0x0048_0000); // 72 dpi
            u32b(o, 0x0048_0000);
            u32b(o, 0);
            u16b(o, 1); // frames per sample
            zeros(o, 32); // compressor name
            u16b(o, 0x0018);
            u16b(o, 0xFFFF);
            boxed(o, b"avcC", |o| {
                let (profile, compat, level) = match v.sps.as_slice() {
                    [_, p, c, l, ..] => (*p, *c, *l),
                    _ => (100, 0, 40),
                };
                o.extend_from_slice(&[1, profile, compat, level, 0xFF, 0xE1]);
                u16b(o, v.sps.len() as u16);
                o.extend_from_slice(&v.sps);
                o.push(1);
                u16b(o, v.pps.len() as u16);
                o.extend_from_slice(&v.pps);
                if matches!(profile, 100 | 110 | 122 | 144) {
                    // 4:2:0 chroma, 8-bit luma and chroma, no SPS extensions.
                    o.extend_from_slice(&[0xFD, 0xF8, 0xF8, 0x00]);
                }
            });
            boxed(o, b"colr", |o| {
                o.extend_from_slice(b"nclx");
                u16b(o, 1); // BT.709 primaries
                u16b(o, 1); // BT.709 transfer
                u16b(o, 1); // BT.709 matrix
                o.push(0); // limited range
            });
        }),
        Media::Audio(a) => boxed(o, b"mp4a", |o| {
            zeros(o, 6);
            u16b(o, 1); // data reference index
            zeros(o, 8);
            u16b(o, a.channels);
            u16b(o, 16);
            zeros(o, 4);
            u32b(o, a.sample_rate << 16);
            full(o, b"esds", 0, 0, |o| {
                let asc = audio_specific_config(a.sample_rate, a.channels);
                o.extend_from_slice(&[0x03, 25, 0, 0, 0]); // ES descriptor
                o.extend_from_slice(&[0x04, 17, 0x40, 0x15, 0, 0, 0]); // decoder config: AAC, audio stream
                u32b(o, a.bitrate);
                u32b(o, a.bitrate);
                o.extend_from_slice(&[0x05, 2, asc[0], asc[1]]);
                o.extend_from_slice(&[0x06, 1, 0x02]);
            });
        }),
    }
}

fn trak(o: &mut Vec<u8>, id: u32, t: &Track, media: Media, now: u32, base: u64, co64: bool) {
    let (width, height, is_video) = match &media {
        Media::Video(v) => (v.width, v.height, true),
        Media::Audio(_) => (0, 0, false),
    };
    boxed(o, b"trak", |o| {
        full(o, b"tkhd", 0, 7, |o| {
            u32b(o, now);
            u32b(o, now);
            u32b(o, id);
            u32b(o, 0);
            u32b(o, t.millis() as u32);
            zeros(o, 8);
            u16b(o, 0); // layer
            u16b(o, 0); // alternate group
            u16b(o, if is_video { 0 } else { 0x0100 }); // volume
            u16b(o, 0);
            matrix(o);
            u32b(o, width << 16);
            u32b(o, height << 16);
        });
        boxed(o, b"mdia", |o| {
            full(o, b"mdhd", 0, 0, |o| {
                u32b(o, now);
                u32b(o, now);
                u32b(o, t.timescale);
                u32b(o, t.duration.min(u32::MAX as u64) as u32);
                u16b(o, 0x55C4); // language: undetermined
                u16b(o, 0);
            });
            full(o, b"hdlr", 0, 0, |o| {
                u32b(o, 0);
                o.extend_from_slice(if is_video { b"vide" } else { b"soun" });
                zeros(o, 12);
                o.extend_from_slice(if is_video { b"VideoHandler\0" } else { b"SoundHandler\0" });
            });
            boxed(o, b"minf", |o| {
                if is_video {
                    full(o, b"vmhd", 0, 1, |o| zeros(o, 8));
                } else {
                    full(o, b"smhd", 0, 0, |o| zeros(o, 4));
                }
                boxed(o, b"dinf", |o| {
                    full(o, b"dref", 0, 0, |o| {
                        u32b(o, 1);
                        full(o, b"url ", 0, 1, |_| {});
                    });
                });
                boxed(o, b"stbl", |o| {
                    full(o, b"stsd", 0, 0, |o| {
                        u32b(o, 1);
                        sample_entry(o, &media);
                    });
                    full(o, b"stts", 0, 0, |o| {
                        u32b(o, t.stts.len() as u32);
                        for &(count, delta) in &t.stts {
                            u32b(o, count);
                            u32b(o, delta);
                        }
                    });
                    if is_video {
                        full(o, b"stss", 0, 0, |o| {
                            u32b(o, t.sync.len() as u32);
                            for &n in &t.sync {
                                u32b(o, n);
                            }
                        });
                    }
                    full(o, b"stsc", 0, 0, |o| {
                        let count_at = o.len();
                        u32b(o, 0);
                        let mut runs = 0u32;
                        let mut prev = 0u32;
                        for (i, &(_, samples)) in t.chunks.iter().enumerate() {
                            if samples != prev {
                                u32b(o, i as u32 + 1);
                                u32b(o, samples);
                                u32b(o, 1);
                                prev = samples;
                                runs += 1;
                            }
                        }
                        o[count_at..count_at + 4].copy_from_slice(&runs.to_be_bytes());
                    });
                    full(o, b"stsz", 0, 0, |o| {
                        u32b(o, 0);
                        u32b(o, t.sizes.len() as u32);
                        for &s in &t.sizes {
                            u32b(o, s);
                        }
                    });
                    if co64 {
                        full(o, b"co64", 0, 0, |o| {
                            u32b(o, t.chunks.len() as u32);
                            for &(off, _) in &t.chunks {
                                u64b(o, base + off);
                            }
                        });
                    } else {
                        full(o, b"stco", 0, 0, |o| {
                            u32b(o, t.chunks.len() as u32);
                            for &(off, _) in &t.chunks {
                                u32b(o, (base + off) as u32);
                            }
                        });
                    }
                });
            });
        });
    });
}

/// Builds the index. `base` is added to every stored chunk offset.
fn moov(video: &Track, vp: &VideoParams, audio: Option<(&Track, &AudioParams)>, base: u64, co64: bool) -> Vec<u8> {
    let now = mp4_time();
    let audio = audio.filter(|(t, _)| !t.is_empty());
    let duration = audio.map(|(t, _)| t.millis()).unwrap_or(0).max(video.millis());
    let mut o = Vec::new();
    boxed(&mut o, b"moov", |o| {
        full(o, b"mvhd", 0, 0, |o| {
            u32b(o, now);
            u32b(o, now);
            u32b(o, 1000);
            u32b(o, duration as u32);
            u32b(o, 0x0001_0000); // rate 1.0
            u16b(o, 0x0100); // volume 1.0
            zeros(o, 10);
            matrix(o);
            zeros(o, 24);
            u32b(o, 3); // next track id
        });
        trak(o, 1, video, Media::Video(vp), now, base, co64);
        if let Some((t, ap)) = audio {
            trak(o, 2, t, Media::Audio(ap), now, base, co64);
        }
    });
    o
}

// ------------------------------------------------------------------- clips

pub struct ClipInfo {
    pub bytes: u64,
    /// Length of the clip in 100 ns units.
    pub duration: i64,
}

/// Writes everything from video packet `vstart` (a key frame) to the newest
/// packet, plus the matching audio, as a complete MP4.
pub fn write_clip(
    f: &mut File,
    vp: &VideoParams,
    video: &Ring,
    vstart: usize,
    audio: Option<(&AudioParams, &Ring)>,
) -> io::Result<ClipInfo> {
    let vcount = video.idx.len();
    if vstart >= vcount {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "nothing to save"));
    }
    let base = video.idx[vstart].pts;
    let end = video.idx[vcount - 1].pts + SEC / vp.fps.max(1) as i64;

    let (mut ai, aend) = match audio {
        Some((ap, ring)) => {
            let half = half_audio_frame(ap.sample_rate);
            let first = ring.idx.iter().position(|e| e.pts + half >= base).unwrap_or(ring.idx.len());
            let last = ring.idx.iter().rposition(|e| e.pts < end).map(|i| i + 1).unwrap_or(0);
            (first, last.max(first))
        }
        None => (0, 0),
    };

    // Decide the on-disk order: alternate runs of video and audio.
    let mut order: Vec<(bool, u32)> = Vec::with_capacity(vcount - vstart + (aend - ai));
    let mut vi = vstart;
    let mut boundary = base + INTERLEAVE;
    while vi < vcount || ai < aend {
        while vi < vcount && video.idx[vi].pts < boundary {
            order.push((false, vi as u32));
            vi += 1;
        }
        if let Some((_, ring)) = audio {
            while ai < aend && ring.idx[ai].pts < boundary {
                order.push((true, ai as u32));
                ai += 1;
            }
        }
        boundary += INTERLEAVE;
    }

    // Pass 1: build the tables with offsets relative to the start of the media data.
    let mut vt = Track::new(vp.fps * TICKS_PER_FRAME, TICKS_PER_FRAME);
    let mut at = Track::new(audio.map(|(ap, _)| ap.sample_rate).unwrap_or(48000), AAC_FRAME);
    let mut offset = 0u64;
    let mut last_audio = None;
    for &(is_audio, i) in &order {
        let new_chunk = last_audio != Some(is_audio);
        last_audio = Some(is_audio);
        if is_audio {
            let (ap, ring) = audio.unwrap();
            let e = &ring.idx[i as usize];
            at.add(audio_tick(e.pts, base, ap.sample_rate), e.len, true, offset, new_chunk);
            offset += e.len as u64;
        } else {
            let e = &video.idx[i as usize];
            vt.add(video_tick(e.pts, base, vp.fps), e.len, e.key, offset, new_chunk);
            offset += e.len as u64;
        }
    }
    vt.finish();
    at.finish();

    let ftyp = ftyp();
    let audio_track = audio.map(|(ap, _)| (&at, ap));
    let moov_len = moov(&vt, vp, audio_track, 0, false).len() as u64;
    let big = offset + 8 > u32::MAX as u64;
    let header = ftyp.len() as u64 + moov_len + if big { 16 } else { 8 };
    let co64 = header + offset > u32::MAX as u64;
    if co64 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "clip larger than 4 GB"));
    }
    let index = moov(&vt, vp, audio_track, header, false);

    // Pass 2: write header, then the packets in the planned order.
    let mut w = io::BufWriter::with_capacity(256 * 1024, f);
    w.write_all(&ftyp)?;
    w.write_all(&index)?;
    w.write_all(&((offset + 8) as u32).to_be_bytes())?;
    w.write_all(b"mdat")?;
    for &(is_audio, i) in &order {
        let ring = if is_audio { audio.unwrap().1 } else { video };
        let (a, b) = ring.get(&ring.idx[i as usize]);
        w.write_all(a)?;
        w.write_all(b)?;
    }
    w.flush()?;
    Ok(ClipInfo { bytes: header + offset, duration: end - base })
}

// -------------------------------------------------------------- recordings

/// Streams samples to disk as they arrive; the index is written by `finish`.
pub struct Mp4Stream {
    f: File,
    pos: u64,
    mdat_at: u64,
    vp: VideoParams,
    ap: Option<AudioParams>,
    video: Track,
    audio: Track,
    last_audio: Option<bool>,
    base: i64,
}

impl Mp4Stream {
    /// `base` is the timestamp of the first video frame that will be written.
    pub fn new(mut f: File, vp: VideoParams, ap: Option<AudioParams>, base: i64) -> io::Result<Mp4Stream> {
        let ftyp = ftyp();
        f.write_all(&ftyp)?;
        // 64-bit box size, patched in `finish`.
        f.write_all(&[0, 0, 0, 1])?;
        f.write_all(b"mdat")?;
        f.write_all(&[0u8; 8])?;
        let mdat_at = ftyp.len() as u64;
        Ok(Mp4Stream {
            f,
            pos: mdat_at + 16,
            mdat_at,
            video: Track::new(vp.fps * TICKS_PER_FRAME, TICKS_PER_FRAME),
            audio: Track::new(ap.map(|a| a.sample_rate).unwrap_or(48000), AAC_FRAME),
            vp,
            ap,
            last_audio: None,
            base,
        })
    }

    /// Sets the time origin; call before the first sample is written.
    pub fn set_base(&mut self, base: i64) {
        self.base = base;
    }

    pub fn video(&mut self, pts: i64, key: bool, data: &[u8]) -> io::Result<()> {
        let new_chunk = self.last_audio != Some(false);
        self.last_audio = Some(false);
        self.video.add(video_tick(pts, self.base, self.vp.fps), data.len() as u32, key, self.pos, new_chunk);
        self.f.write_all(data)?;
        self.pos += data.len() as u64;
        Ok(())
    }

    pub fn audio(&mut self, pts: i64, data: &[u8]) -> io::Result<()> {
        let Some(ap) = self.ap else { return Ok(()) };
        let new_chunk = self.last_audio != Some(true);
        self.last_audio = Some(true);
        self.audio.add(audio_tick(pts, self.base, ap.sample_rate), data.len() as u32, true, self.pos, new_chunk);
        self.f.write_all(data)?;
        self.pos += data.len() as u64;
        Ok(())
    }

    /// Length recorded so far, in 100 ns units.
    pub fn duration(&self) -> i64 {
        self.video.duration as i64 * SEC / self.video.timescale.max(1) as i64
    }

    /// Writes the index and returns the final file size.
    pub fn finish(mut self) -> io::Result<u64> {
        self.video.finish();
        self.audio.finish();
        let co64 = self.pos > u32::MAX as u64;
        let audio = self.ap.as_ref().map(|ap| (&self.audio, ap));
        let index = moov(&self.video, &self.vp, audio, 0, co64);
        self.f.write_all(&index)?;
        self.f.seek(SeekFrom::Start(self.mdat_at + 8))?;
        self.f.write_all(&(self.pos - self.mdat_at).to_be_bytes())?;
        self.f.flush()?;
        Ok(self.pos + index.len() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Walks the top-level boxes and checks that sizes add up to the file size.
    fn top_level(data: &[u8]) -> Vec<(String, usize)> {
        let mut out = Vec::new();
        let mut at = 0;
        while at + 8 <= data.len() {
            let mut size = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
            let name = String::from_utf8_lossy(&data[at + 4..at + 8]).to_string();
            if size == 1 {
                size = u64::from_be_bytes(data[at + 8..at + 16].try_into().unwrap()) as usize;
            }
            assert!(size >= 8, "bad box size");
            out.push((name, size));
            at += size;
        }
        assert_eq!(at, data.len(), "boxes do not cover the file exactly");
        out
    }

    fn params() -> VideoParams {
        VideoParams { width: 1920, height: 1080, fps: 60, sps: vec![0x67, 100, 0, 40, 1, 2], pps: vec![0x68, 1, 2] }
    }

    #[test]
    fn stts_run_length_and_duration() {
        let mut t = Track::new(6000, 100);
        for (i, tick) in [0u64, 100, 200, 500, 600].iter().enumerate() {
            t.add(*tick, 10, i == 0, i as u64 * 10, i == 0);
        }
        t.finish();
        assert_eq!(t.stts, vec![(2, 100), (1, 300), (2, 100)]);
        assert_eq!(t.duration, 700);
        assert_eq!(t.sync, vec![1]);
        assert_eq!(t.chunks, vec![(0, 5)]);
    }

    #[test]
    fn clip_layout_is_consistent() {
        let ap = AudioParams { sample_rate: 48000, channels: 2, bitrate: 160_000 };
        let mut v = Ring::new(1 << 16, 100 * SEC);
        let mut a = Ring::new(1 << 16, 100 * SEC);
        for n in 0..120i64 {
            v.push(n * SEC / 60, n % 60 == 0, &[n as u8; 50]);
        }
        for n in 0..94i64 {
            a.push(n * 1024 * SEC / 48000, true, &[0xAA; 20]);
        }
        let path = std::env::temp_dir().join("featherclip-test-clip.mp4");
        let mut f = File::create(&path).unwrap();
        let info = write_clip(&mut f, &params(), &v, 0, Some((&ap, &a))).unwrap();
        drop(f);
        let data = std::fs::read(&path).unwrap();
        // The clip list reads lengths back out of the files we write.
        let seconds = crate::library::probe_seconds(&path).expect("the clip's length could not be read back");
        let _ = std::fs::remove_file(&path);
        assert!((seconds - 2.0).abs() < 0.05, "120 frames at 60 fps read back as {seconds} s");
        assert_eq!(info.bytes as usize, data.len());
        let boxes = top_level(&data);
        let names: Vec<&str> = boxes.iter().map(|b| b.0.as_str()).collect();
        assert_eq!(names, ["ftyp", "moov", "mdat"]);
        // mdat payload = every packet we pushed.
        assert_eq!(boxes[2].1, 8 + 120 * 50 + 94 * 20);
        // The first chunk offset points at the first video packet.
        let first_payload = boxes[0].1 + boxes[1].1 + 8;
        assert_eq!(&data[first_payload..first_payload + 50], &[0u8; 50]);
        let stco = data.windows(4).position(|w| w == b"stco").unwrap();
        let first_off = u32::from_be_bytes(data[stco + 12..stco + 16].try_into().unwrap()) as usize;
        assert_eq!(first_off, first_payload);
    }

    #[test]
    fn stream_layout_is_consistent() {
        let path = std::env::temp_dir().join("featherclip-test-rec.mp4");
        let f = File::create(&path).unwrap();
        let ap = AudioParams { sample_rate: 48000, channels: 2, bitrate: 160_000 };
        let mut s = Mp4Stream::new(f, params(), Some(ap), 0).unwrap();
        for n in 0..30i64 {
            s.video(n * SEC / 60, n == 0, &[1u8; 40]).unwrap();
            s.audio(n * 1024 * SEC / 48000, &[2u8; 10]).unwrap();
        }
        let size = s.finish().unwrap();
        let data = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(size as usize, data.len());
        let boxes = top_level(&data);
        let names: Vec<&str> = boxes.iter().map(|b| b.0.as_str()).collect();
        assert_eq!(names, ["ftyp", "mdat", "moov"]);
        assert_eq!(boxes[1].1, 16 + 30 * 50);
    }

    #[test]
    fn aac_config_bytes() {
        assert_eq!(audio_specific_config(48000, 2), [0x11, 0x90]);
        assert_eq!(audio_specific_config(44100, 2), [0x12, 0x10]);
    }
}
