// The launch and reverse command lines stay text. Forward
// messages after the greeting consist of bounded, independently framed chunks.
use super::MAX_TRANSFER;
use anyhow::{Result, ensure};
use std::io::Read;

pub const CAPS: &str = "FROST2";
pub const CHUNK: usize = 16 * 1024;
pub const VIDEO_LIMIT: usize = 32_000_000;
pub const HEADER: usize = 44;
pub const VIDEO: [u8; 4] = *b"VID2";
pub const AUDIO: [u8; 4] = *b"AUD2";
pub const CLIP: [u8; 4] = *b"CLP2";
pub const DRAG: [u8; 4] = *b"DRG2";
pub const CURSOR: [u8; 4] = *b"CUR2";
pub const PONG: [u8; 4] = *b"PNG2";
pub const ERROR: [u8; 4] = *b"ERR2";
pub const END: [u8; 4] = *b"END2";
pub const NAK: [u8; 4] = *b"NAK2";
pub const BLOCKED: [u8; 4] = *b"blk2";
pub const CHILD_WINDOW: [u8; 4] = *b"win2";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Header {
    pub kind: [u8; 4],
    pub id: u64,
    pub time_us: u64,
    pub geometry: u64,
    pub total: usize,
    pub offset: usize,
    pub len: usize,
    pub wait_us: u32,
}
impl Header {
    #[cfg(any(target_os = "macos", test))]
    #[cfg_attr(all(target_os = "macos", feature = "mac-client"), allow(dead_code))]
    pub fn bytes(self) -> [u8; HEADER] {
        let mut b = [0; HEADER];
        b[..4].copy_from_slice(&self.kind);
        b[4..8].copy_from_slice(&(self.len as u32).to_be_bytes());
        b[8..16].copy_from_slice(&self.id.to_be_bytes());
        b[16..24].copy_from_slice(&self.time_us.to_be_bytes());
        b[24..32].copy_from_slice(&self.geometry.to_be_bytes());
        b[32..36].copy_from_slice(&(self.total as u32).to_be_bytes());
        b[36..40].copy_from_slice(&(self.offset as u32).to_be_bytes());
        b[40..44].copy_from_slice(&self.wait_us.to_be_bytes());
        b
    }
    #[cfg(any(target_os = "linux", feature = "mac-client", test))]
    #[cfg_attr(all(target_os = "macos", feature = "mac-client"), allow(dead_code))]
    pub fn read(r: &mut impl Read) -> Result<Self> {
        let mut b = [0; HEADER];
        r.read_exact(&mut b)?;
        let small = |i: usize| u32::from_be_bytes(b[i..i + 4].try_into().unwrap());
        let big = |i: usize| u64::from_be_bytes(b[i..i + 8].try_into().unwrap());
        let h = Self {
            kind: b[..4].try_into().unwrap(),
            len: small(4) as usize,
            id: big(8),
            time_us: big(16),
            geometry: big(24),
            total: small(32) as usize,
            offset: small(36) as usize,
            wait_us: small(40),
        };
        let max = match h.kind {
            VIDEO => VIDEO_LIMIT,
            CLIP | DRAG => MAX_TRANSFER,
            AUDIO => 1275,
            CURSOR => 16 * 128 * 128 + 12,
            ERROR => 512,
            END | NAK | PONG => 0,
            // Lowercase extensions are optional, single-chunk and skippable.
            x if x[0].is_ascii_lowercase() => CHUNK,
            _ => anyhow::bail!("Unknown mandatory record"),
        };
        ensure!(
            h.total <= max
                && (h.total > 0 || max == 0)
                && h.offset <= h.total
                && h.len == (h.total - h.offset).min(CHUNK)
                && (h.len > 0 || max == 0),
            "Invalid record size"
        );
        Ok(h)
    }
}

#[derive(Default)]
pub struct Assembly {
    first: Option<Header>,
    bytes: Vec<u8>,
}
impl Assembly {
    pub fn push(&mut self, h: Header, r: &mut impl Read) -> Result<bool> {
        ensure!(
            h.total > 0
                && h.total <= MAX_TRANSFER
                && h.len > 0
                && h.len <= CHUNK
                && h.offset == self.bytes.len()
                && h.offset + h.len <= h.total
                && h.id != 0,
            "Invalid fragment"
        );
        let first = *self.first.get_or_insert(h);
        ensure!(
            first.id == h.id
                && first.kind == h.kind
                && first.total == h.total
                && first.geometry == h.geometry
                && first.time_us == h.time_us,
            "Changed fragment metadata"
        );
        if h.offset == 0 {
            self.bytes.try_reserve_exact(h.total)?;
        }
        self.bytes.resize(h.offset + h.len, 0);
        r.read_exact(&mut self.bytes[h.offset..])?;
        Ok(self.bytes.len() == h.total)
    }
    pub fn finish(&mut self, id: u64) -> Result<Vec<u8>> {
        ensure!(
            self.first
                .is_some_and(|h| h.id == id && h.total == self.bytes.len()),
            "Incomplete transfer"
        );
        Ok(std::mem::take(self).bytes)
    }
    #[cfg(any(target_os = "macos", test))]
    #[cfg_attr(all(target_os = "macos", feature = "mac-client"), allow(dead_code))]
    pub fn cancel(&mut self, id: u64) -> Result<()> {
        ensure!(self.first.is_some_and(|h| h.id == id), "Unknown transfer");
        *self = Self::default();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chunks() {
        let mut h = Header {
            kind: VIDEO,
            id: 5,
            time_us: 123,
            geometry: 2,
            total: CHUNK + 1,
            len: CHUNK,
            ..Default::default()
        };
        let b = h.bytes();
        assert_eq!(&b[..8], b"VID2\0\0\x40\0");
        for n in 0..HEADER {
            assert!(Header::read(&mut &b[..n]).is_err())
        }
        assert_eq!(Header::read(&mut b.as_slice()).unwrap(), h);
        let mut a = Assembly::default();
        assert!(!a.push(h, &mut vec![4; CHUNK].as_slice()).unwrap());
        assert!(a.finish(5).is_err());
        h.offset = CHUNK;
        h.len = 1;
        assert!(a.push(Header { id: 6, ..h }, &mut &[3][..]).is_err());
        assert!(a.push(h, &mut &[3][..]).unwrap());
        assert_eq!(a.finish(5).unwrap()[CHUNK], 3);
        assert!(a.cancel(5).is_err());
        for kind in [*b"BAD!", AUDIO] {
            assert!(Header::read(&mut Header { kind, ..h }.bytes().as_slice()).is_err());
        }
    }
}
