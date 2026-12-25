//! Framing for this application's controlled FFmpeg MPEG-TS segment output.
use std::io::{self, Read};
const PACKET: usize = 188;
pub struct TsSegments<R> {
    reader: R,
    packet: [u8; PACKET],
    pending: bool,
    ended: bool,
    frames: usize,
    limit: usize,
}
fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}
impl<R: Read> TsSegments<R> {
    pub fn new(reader: R, frames: usize, limit: usize) -> io::Result<Self> {
        if frames == 0 || limit < PACKET {
            return Err(invalid("invalid segment limits"));
        }
        Ok(Self {
            reader,
            packet: [0; PACKET],
            pending: false,
            ended: false,
            frames,
            limit,
        })
    }
    pub fn next_segment(&mut self) -> io::Result<Option<Vec<u8>>> {
        let (mut data, mut count, mut tables) = (Vec::new(), 0, 0u8);
        while !self.ended {
            if !self.pending {
                if self.reader.read(&mut self.packet[..1])? == 0 {
                    self.ended = true;
                    break;
                }
                self.reader.read_exact(&mut self.packet[1..])?;
            }
            self.pending = false;
            let p = &self.packet;
            if p[0] != 0x47 || p[1] & 0x80 != 0 {
                return Err(invalid("invalid transport packet"));
            }
            let pid = (u16::from(p[1] & 31) << 8) | u16::from(p[2]);
            let start = p[1] & 0x40 != 0;
            let flags = if p[3] & 0x20 != 0 && (1..=183).contains(&p[4]) {
                p[5]
            } else {
                0
            };
            let marker = pid == 17 && start && flags & 0x80 != 0;
            if marker && !data.is_empty() {
                self.pending = true;
                break;
            }
            if data.is_empty() && !marker {
                return Err(invalid("missing segment boundary"));
            }
            if self.limit - data.len() < PACKET {
                return Err(invalid("segment exceeded byte limit"));
            }
            data.extend_from_slice(p);
            if start && pid == 0 {
                tables |= 1;
            }
            if start && pid == 4096 {
                tables |= 2;
            }
            if start && pid == 256 {
                if count == 0 && (flags & 0x40 == 0 || tables != 3) {
                    return Err(invalid("segment has no random-access start"));
                }
                count += 1;
            }
        }
        if data.is_empty() {
            return Ok(None);
        }
        if count != self.frames || tables != 3 {
            return Err(invalid("incomplete segment"));
        }
        Ok(Some(data))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_or_partial_pipes_fail_closed() {
        assert!(
            TsSegments::new(&[0u8][..], 30, 188)
                .unwrap()
                .next_segment()
                .is_err()
        );
        assert!(
            TsSegments::new(&[0u8; 188][..], 30, 188)
                .unwrap()
                .next_segment()
                .is_err()
        );
        assert!(
            TsSegments::new(&[][..], 30, 188)
                .unwrap()
                .next_segment()
                .unwrap()
                .is_none()
        );
    }
}
