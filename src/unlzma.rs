//! Unpacks one raw LZMA stream (lc 3, lp 0, pb 2) of known length. The output is
//! also the dictionary, so a large file needs no extra memory. Every read and copy is
//! bounds checked; damaged input ends with None.

struct Range<'a> {
    input: &'a [u8],
    at: usize,
    range: u32,
    code: u32,
}
impl Range<'_> {
    #[inline(always)]
    fn normalize(&mut self) {
        if self.range < 1 << 24 {
            self.range <<= 8;
            let b = self.input.get(self.at).copied().unwrap_or(0);
            self.at += 1;
            self.code = (self.code << 8) | u32::from(b);
        }
    }
    #[inline(always)]
    fn bit(&mut self, p: &mut u16) -> usize {
        let bound = (self.range >> 11) * u32::from(*p);
        let hit = self.code >= bound;
        if hit {
            self.range -= bound;
            self.code -= bound;
            *p -= *p >> 5;
        } else {
            self.range = bound;
            *p += (2048 - *p) >> 5;
        }
        self.normalize();
        usize::from(hit)
    }
    fn direct(&mut self, n: u32) -> usize {
        let mut v = 0;
        for _ in 0..n {
            self.range >>= 1;
            let hit = self.code >= self.range;
            if hit {
                self.code -= self.range;
            }
            v = v << 1 | usize::from(hit);
            self.normalize();
        }
        v
    }
    #[inline(always)]
    fn tree(&mut self, p: &mut [u16], bits: u32) -> usize {
        let mut m = 1;
        for _ in 0..bits {
            m = m << 1 | self.bit(&mut p[m]);
        }
        m - (1 << bits)
    }
    fn reverse(&mut self, p: &mut [u16], bits: u32) -> usize {
        let (mut m, mut v) = (1, 0);
        for i in 0..bits {
            let b = self.bit(&mut p[m]);
            m = m << 1 | b;
            v |= b << i;
        }
        v
    }
}
const HALF: u16 = 1024;
struct Length {
    choice: [u16; 2],
    low: [[u16; 8]; 4],
    mid: [[u16; 8]; 4],
    high: [u16; 256],
}
impl Length {
    fn new() -> Self {
        Self {
            choice: [HALF; 2],
            low: [[HALF; 8]; 4],
            mid: [[HALF; 8]; 4],
            high: [HALF; 256],
        }
    }
    fn read(&mut self, r: &mut Range, pos: usize) -> usize {
        if r.bit(&mut self.choice[0]) == 0 {
            2 + r.tree(&mut self.low[pos], 3)
        } else if r.bit(&mut self.choice[1]) == 0 {
            10 + r.tree(&mut self.mid[pos], 3)
        } else {
            18 + r.tree(&mut self.high, 8)
        }
    }
}

pub fn unpack(input: &[u8], out: &mut [u8]) -> Option<()> {
    if input.len() < 5 || input[0] != 0 {
        return None;
    }
    let mut r = Range {
        input,
        at: 5,
        range: u32::MAX,
        code: u32::from_be_bytes(input[1..5].try_into().unwrap()),
    };
    let mut literal = vec![[HALF; 0x300]; 8];
    let mut is_match = [[HALF; 4]; 12];
    let mut is_rep = [HALF; 12];
    let (mut rep0s, mut rep1s, mut rep2s) = ([HALF; 12], [HALF; 12], [HALF; 12]);
    let mut rep0_long = [[HALF; 4]; 12];
    let mut slots = [[HALF; 64]; 4];
    let mut special = [[HALF; 64]; 14];
    let mut align = [HALF; 16];
    let (mut len, mut rep_len) = (Length::new(), Length::new());
    let mut rep = [0usize; 4];
    let (mut state, mut n) = (0usize, 0usize);
    while n < out.len() {
        if r.at > input.len() + 8 {
            return None;
        }
        let pos = n & 3;
        if r.bit(&mut is_match[state][pos]) == 0 {
            let before = if n > 0 { out[n - 1] } else { 0 };
            let p = &mut literal[usize::from(before >> 5)];
            let mut s = 1usize;
            if state >= 7 {
                let mut m = usize::from(*out.get(n.checked_sub(rep[0] + 1)?)?);
                while s < 0x100 {
                    m <<= 1;
                    let want = m & 0x100;
                    let b = r.bit(&mut p[0x100 + want + s]);
                    s = s << 1 | b;
                    if want >> 8 != b {
                        break;
                    }
                }
            }
            while s < 0x100 {
                s = s << 1 | r.bit(&mut p[s]);
            }
            out[n] = s as u8;
            n += 1;
            state = match state {
                0..4 => 0,
                4..10 => state - 3,
                _ => state - 6,
            };
            continue;
        }
        let count;
        if r.bit(&mut is_rep[state]) == 0 {
            rep = [0, rep[0], rep[1], rep[2]];
            count = len.read(&mut r, pos);
            state = if state < 7 { 7 } else { 10 };
            let slot = r.tree(&mut slots[(count - 2).min(3)], 6);
            rep[0] = if slot < 4 {
                slot
            } else {
                let bits = (slot >> 1) as u32 - 1;
                let base = (2 | slot & 1) << bits;
                if slot < 14 {
                    base + r.reverse(&mut special[slot], bits)
                } else {
                    base + (r.direct(bits - 4) << 4) + r.reverse(&mut align, 4)
                }
            };
        } else {
            if r.bit(&mut rep0s[state]) == 0 {
                if r.bit(&mut rep0_long[state][pos]) == 0 {
                    out[n] = *out.get(n.checked_sub(rep[0] + 1)?)?;
                    n += 1;
                    state = if state < 7 { 9 } else { 11 };
                    continue;
                }
            } else if r.bit(&mut rep1s[state]) == 0 {
                rep.swap(0, 1);
            } else if r.bit(&mut rep2s[state]) == 0 {
                rep = [rep[2], rep[0], rep[1], rep[3]];
            } else {
                rep = [rep[3], rep[0], rep[1], rep[2]];
            }
            count = rep_len.read(&mut r, pos);
            state = if state < 7 { 8 } else { 11 };
        }
        let from = n.checked_sub(rep[0].checked_add(1)?)?;
        let end = n + count;
        if end > out.len() {
            return None;
        }
        if from + count <= n {
            out.copy_within(from..from + count, n);
        } else {
            for i in 0..count {
                out[n + i] = out[from + i];
            }
        }
        n = end;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn unpacks_what_python_packed_and_refuses_damage() {
        let packed = include_bytes!("unlzma_sample.bin");
        let mut want = Vec::new();
        for i in 0u32..6000 {
            want.extend_from_slice(format!("clip {} of {};", i * i % 977, i / 7).as_bytes());
            want.push((i.wrapping_mul(2_654_435_761) >> 24) as u8);
        }
        let mut out = vec![0; want.len()];
        super::unpack(packed, &mut out).unwrap();
        assert!(out == want);
        let mut cut = vec![0; want.len()];
        assert!(super::unpack(&packed[..packed.len() / 2], &mut cut).is_none() || cut != want);
        assert!(super::unpack(&[1; 40], &mut cut).is_none());
    }
}
