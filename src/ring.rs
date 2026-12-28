//! Fixed-size byte ring holding the most recent encoded packets.
//!
//! This is the whole "replay buffer": one allocation whose size is decided
//! once at startup, so the app's memory use has a hard ceiling no matter how
//! long it runs. Old packets are overwritten as new ones arrive.

use std::collections::VecDeque;

#[derive(Clone, Copy)]
pub struct Entry {
    off: usize,
    pub len: u32,
    /// Presentation time, 100 ns units of app time.
    pub pts: i64,
    pub key: bool,
}

pub struct Ring {
    buf: Vec<u8>,
    head: usize,
    used: usize,
    window: i64,
    pub idx: VecDeque<Entry>,
}

impl Ring {
    /// `cap` bytes of storage, keeping at most `window` (100 ns) of history.
    pub fn new(cap: usize, window: i64) -> Ring {
        Ring {
            // Zeroed pages are only committed by the OS once they are written,
            // so an idle buffer costs almost nothing.
            buf: vec![0u8; cap.max(1)],
            head: 0,
            used: 0,
            window,
            idx: VecDeque::new(),
        }
    }

    pub fn used(&self) -> usize {
        self.used
    }

    pub fn clear(&mut self) {
        self.idx.clear();
        self.used = 0;
        self.head = 0;
    }

    pub fn push(&mut self, pts: i64, key: bool, data: &[u8]) {
        let cap = self.buf.len();
        if data.len() > cap {
            // Cannot be stored; later packets would reference a missing frame.
            self.clear();
            return;
        }
        while cap - self.used < data.len() {
            self.pop_front();
        }
        while self.idx.len() > 1 && self.idx[0].pts + self.window < pts {
            self.pop_front();
        }
        let first = (cap - self.head).min(data.len());
        self.buf[self.head..self.head + first].copy_from_slice(&data[..first]);
        self.buf[..data.len() - first].copy_from_slice(&data[first..]);
        self.idx.push_back(Entry { off: self.head, len: data.len() as u32, pts, key });
        self.head = (self.head + data.len()) % cap;
        self.used += data.len();
    }

    fn pop_front(&mut self) {
        if let Some(e) = self.idx.pop_front() {
            self.used -= e.len as usize;
        }
    }

    /// The packet's bytes, in two pieces when it wraps around the end.
    pub fn get(&self, e: &Entry) -> (&[u8], &[u8]) {
        let len = e.len as usize;
        let first = (self.buf.len() - e.off).min(len);
        (&self.buf[e.off..e.off + first], &self.buf[..len - first])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_and_evicts() {
        let mut r = Ring::new(10, i64::MAX / 2);
        r.push(1, true, &[1, 2, 3, 4]);
        r.push(2, false, &[5, 6, 7, 8]);
        r.push(3, false, &[9, 10, 11, 12]); // evicts the first, wraps
        assert_eq!(r.idx.len(), 2);
        assert_eq!(r.used(), 8);
        let e = r.idx[1];
        let (a, b) = r.get(&e);
        let mut all = a.to_vec();
        all.extend_from_slice(b);
        assert_eq!(all, vec![9, 10, 11, 12]);
        let e0 = r.idx[0];
        let (a, b) = r.get(&e0);
        assert_eq!([a, b].concat(), vec![5, 6, 7, 8]);
    }

    #[test]
    fn trims_by_time() {
        let mut r = Ring::new(1000, 10);
        for t in 0..100 {
            r.push(t, false, &[0; 4]);
        }
        assert!(r.idx[0].pts >= 89);
        assert_eq!(r.idx.back().unwrap().pts, 99);
    }

    #[test]
    fn oversized_packet_clears() {
        let mut r = Ring::new(8, 1000);
        r.push(1, true, &[1, 2, 3]);
        r.push(2, false, &[0; 9]);
        assert!(r.idx.is_empty());
        assert_eq!(r.used(), 0);
    }
}
