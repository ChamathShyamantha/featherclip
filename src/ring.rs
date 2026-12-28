//! The replay buffer: the most recent encoded packets, oldest first.
//!
//! Packets are written one after another into blocks of memory. A block is
//! taken when the newest packet needs room and handed back the moment the
//! last packet in it has aged out, so the buffer holds what the video in it
//! weighs (plus at most two part-used blocks), not what it is allowed to
//! weigh: a few megabytes for a quiet desktop, more for a busy game, and
//! never more than `cap` however long the app runs.

use std::collections::VecDeque;

pub struct Entry {
    /// Where the packet starts, counted in bytes since the buffer was last empty.
    pos: u64,
    pub len: u32,
    /// Presentation time, 100 ns units of app time.
    pub pts: i64,
    pub key: bool,
}

pub struct Ring {
    cap: usize,
    window: i64,
    /// Size of one block.
    block: usize,
    blocks: VecDeque<Box<[u8]>>,
    /// Position of the first byte of `blocks[0]`.
    base: u64,
    /// Position the next packet is written at.
    tail: u64,
    used: usize,
    pub idx: VecDeque<Entry>,
}

impl Ring {
    /// At most `cap` bytes of packets, covering at most `window` (100 ns) of history.
    pub fn new(cap: usize, window: i64) -> Ring {
        // Big enough that a block is rarely taken or returned, small enough
        // that a part-used one is not worth mentioning.
        Ring::with_blocks(cap, window, (cap / 16).next_power_of_two().clamp(64 << 10, 1 << 20))
    }

    fn with_blocks(cap: usize, window: i64, block: usize) -> Ring {
        Ring { cap: cap.max(1), window, block: block.max(1), blocks: VecDeque::new(), base: 0, tail: 0, used: 0, idx: VecDeque::new() }
    }

    /// Bytes of packets held.
    pub fn used(&self) -> usize {
        self.used
    }

    /// Bytes of memory held for them.
    pub fn held(&self) -> usize {
        self.blocks.len() * self.block
    }

    /// Drops every packet and hands all the memory back.
    pub fn clear(&mut self) {
        self.idx = VecDeque::new();
        self.used = 0;
        self.release();
    }

    fn release(&mut self) {
        self.blocks = VecDeque::new();
        self.base = 0;
        self.tail = 0;
    }

    pub fn push(&mut self, pts: i64, key: bool, data: &[u8]) {
        if data.len() > self.cap {
            // Cannot be stored; later packets would reference a missing frame.
            self.clear();
            return;
        }
        while self.cap - self.used < data.len() {
            self.pop_front();
        }
        while self.idx.len() > 1 && self.idx[0].pts + self.window < pts {
            self.pop_front();
        }
        let pos = self.tail;
        let mut rest = data;
        while !rest.is_empty() {
            let at = (self.tail - self.base) as usize;
            let (n, offset) = (at / self.block, at % self.block);
            if n == self.blocks.len() {
                self.blocks.push_back(vec![0u8; self.block].into_boxed_slice());
            }
            let take = rest.len().min(self.block - offset);
            self.blocks[n][offset..offset + take].copy_from_slice(&rest[..take]);
            rest = &rest[take..];
            self.tail += take as u64;
        }
        self.idx.push_back(Entry { pos, len: data.len() as u32, pts, key });
        self.used += data.len();
    }

    fn pop_front(&mut self) {
        let Some(gone) = self.idx.pop_front() else { return };
        self.used -= gone.len as usize;
        match self.idx.front() {
            // Blocks that end before the oldest packet left are no longer needed.
            Some(oldest) => {
                while self.base + self.block as u64 <= oldest.pos && self.blocks.pop_front().is_some() {
                    self.base += self.block as u64;
                }
            }
            None => self.release(),
        }
    }

    /// The packet's bytes, in order. A packet that runs over the end of a
    /// block comes in more than one piece.
    pub fn pieces<'a>(&'a self, e: &Entry) -> impl Iterator<Item = &'a [u8]> + 'a {
        let mut at = (e.pos - self.base) as usize;
        let mut left = e.len as usize;
        std::iter::from_fn(move || {
            if left == 0 {
                return None;
            }
            let (n, offset) = (at / self.block, at % self.block);
            let take = left.min(self.block - offset);
            at += take;
            left -= take;
            Some(&self.blocks[n][offset..offset + take])
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(r: &Ring, i: usize) -> Vec<u8> {
        r.pieces(&r.idx[i]).flatten().copied().collect()
    }

    #[test]
    fn evicts_the_oldest_when_full() {
        let mut r = Ring::with_blocks(10, i64::MAX / 2, 4);
        r.push(1, true, &[1, 2, 3, 4]);
        r.push(2, false, &[5, 6, 7, 8]);
        r.push(3, false, &[9, 10, 11, 12]); // evicts the first
        assert_eq!(r.idx.len(), 2);
        assert_eq!(r.used(), 8);
        assert_eq!(bytes(&r, 0), [5, 6, 7, 8]);
        assert_eq!(bytes(&r, 1), [9, 10, 11, 12]);
        assert_eq!((r.idx[1].pts, r.idx[1].len, r.idx[1].key), (3, 4, false));
        assert_eq!(r.held(), 8);
    }

    #[test]
    fn a_packet_can_span_blocks() {
        let mut r = Ring::with_blocks(100, i64::MAX / 2, 4);
        r.push(1, true, &[1, 2, 3]);
        let long: Vec<u8> = (10..23).collect();
        r.push(2, false, &long);
        r.push(3, false, &[99]);
        assert_eq!(bytes(&r, 0), [1, 2, 3]);
        assert_eq!(bytes(&r, 1), long);
        assert_eq!(bytes(&r, 2), [99]);
        assert_eq!(r.pieces(&r.idx[1]).count(), 4);
    }

    #[test]
    fn trims_by_time() {
        let mut r = Ring::with_blocks(1000, 10, 16);
        for t in 0..100 {
            r.push(t, false, &[t as u8; 4]);
        }
        assert!(r.idx[0].pts >= 89);
        assert_eq!(r.idx.back().unwrap().pts, 99);
        assert_eq!(bytes(&r, 0), [r.idx[0].pts as u8; 4]);
    }

    #[test]
    fn oversized_packet_clears() {
        let mut r = Ring::with_blocks(8, 1000, 4);
        r.push(1, true, &[1, 2, 3]);
        r.push(2, false, &[0; 9]);
        assert!(r.idx.is_empty());
        assert_eq!((r.used(), r.held()), (0, 0));
    }

    #[test]
    fn clear_hands_everything_back() {
        let mut r = Ring::with_blocks(100, 1000, 8);
        r.push(1, true, &[1; 40]);
        assert_eq!(r.held(), 40);
        r.clear();
        assert!(r.idx.is_empty());
        assert_eq!((r.used(), r.held()), (0, 0));
        r.push(2, true, &[2; 5]);
        assert_eq!(bytes(&r, 0), [2; 5]);
    }

    /// A long run of packets of every size, checked against a plain list:
    /// the contents must match, and the memory held must follow the packets
    /// held rather than everything that has passed through.
    #[test]
    fn memory_follows_what_is_held() {
        const BLOCK: usize = 64;
        let mut r = Ring::with_blocks(2000, 50, BLOCK);
        let mut model: VecDeque<(i64, Vec<u8>)> = VecDeque::new();
        let mut seed = 0x2545_F491u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut through = 0usize;
        for t in 0..20_000i64 {
            // Mostly small packets, now and then one bigger than a block,
            // and quiet stretches where little arrives.
            let quiet = (t / 500) % 3 == 2;
            let len = match next() % 40 {
                0 => 150 + next() as usize % 250,
                _ if quiet => next() as usize % 4,
                _ => next() as usize % 60,
            };
            let data: Vec<u8> = (0..len).map(|i| (t as usize + i) as u8).collect();
            r.push(t, len > 150, &data);
            while model.iter().map(|m| m.1.len()).sum::<usize>() + len > 2000 {
                model.pop_front();
            }
            while model.len() > 1 && model[0].0 + 50 < t {
                model.pop_front();
            }
            model.push_back((t, data));
            through += len;
            assert_eq!(r.idx.len(), model.len(), "at {t}");
            assert_eq!(r.used(), model.iter().map(|m| m.1.len()).sum::<usize>());
            assert!(r.held() <= r.used() + 2 * BLOCK, "holding {} for {} at {t}", r.held(), r.used());
            if t % 97 == 0 {
                for (i, (pts, data)) in model.iter().enumerate() {
                    assert_eq!(r.idx[i].pts, *pts);
                    assert_eq!(&bytes(&r, i), data, "packet {i} at {t}");
                }
            }
        }
        assert!(through > 100 * 2000, "the test should push far more than the buffer holds");
    }
}
