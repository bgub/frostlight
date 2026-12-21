use crate::auth::{MAX_SERVER_FRAME, validate_password_bytes};
use aes::Aes128;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray};
use anyhow::{Context, Result, bail, ensure};
use sha1::{Digest, Sha1};
use std::io::{Read, Write};
use std::thread;
use std::time::Duration;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

pub const KEY_SHIFT_L: u32 = 0xffe1;
pub const KEY_RETURN: u32 = 0xff0d;
pub const DEFAULT_DISPLAY_SIZE: (u32, u32) = (3840, 2560);
const SHIFT_SYMBOLS: &[u8] = b"~!@#$%^&*()_+{}|:\"<>?";
const SHIFT_PULSE_HOLD: Duration = Duration::from_millis(90);
const CLICK_HOLD: Duration = Duration::from_millis(25);

/// Clamps and aligns a requested display pixel size for Apple Screen Sharing's
/// 2x HiDPI virtual display descriptor (multiples of 4 so both pixel and
/// logical dimensions stay even).
pub fn normalize_display_size(width: u32, height: u32) -> (u32, u32) {
    if width < 640 || height < 480 {
        return DEFAULT_DISPLAY_SIZE;
    }
    let (mut w, mut h) = (width, height);
    if w < 2000 && w.saturating_mul(2) <= 3840 && h.saturating_mul(2) <= 2560 {
        w *= 2;
        h *= 2;
    }
    if w > 3840 || h > 2560 {
        let scale = (3840.0 / w as f64).min(2560.0 / h as f64);
        w = (w as f64 * scale).round() as u32;
        h = (h as f64 * scale).round() as u32;
    }
    w = (w & !3).clamp(1280, 3840);
    h = (h & !3).clamp(800, 2560);
    (w, h)
}

pub struct Tx {
    cipher: Aes128,
    iv: Zeroizing<[u8; 16]>,
    seq: u32,
}

pub struct Rx {
    cipher: Aes128,
    iv: Zeroizing<[u8; 16]>,
    seq: u32,
}

impl Tx {
    pub fn new(key: &[u8; 16], iv: &[u8; 16]) -> Self {
        Self {
            cipher: Aes128::new(GenericArray::from_slice(key)),
            iv: Zeroizing::new(*iv),
            seq: 0,
        }
    }

    /// Encodes a single RFB body into a length-prefixed encrypted record,
    /// advancing the chained CBC IV and sequence counter.
    pub fn encode(&mut self, body: &[u8]) -> Result<Vec<u8>> {
        let total = (2 + body.len() + 20).next_multiple_of(16);
        ensure!(
            total <= MAX_SERVER_FRAME,
            "encrypted record length {total} exceeds {MAX_SERVER_FRAME}"
        );
        let mac_offset = total - 20;

        let mut buf = Zeroizing::new(vec![0u8; total]);
        buf[0..2].copy_from_slice(&(body.len() as u16).to_be_bytes());
        buf[2..2 + body.len()].copy_from_slice(body);

        let mut hasher = Sha1::new();
        hasher.update(self.seq.to_be_bytes());
        hasher.update(&buf[0..mac_offset]);
        let mac = hasher.finalize();
        buf[mac_offset..total].copy_from_slice(&mac);

        self.seq = self.seq.checked_add(1).context("TX sequence overflow")?;

        for chunk in buf.as_chunks_mut::<16>().0 {
            for (b, iv) in chunk.iter_mut().zip(self.iv.iter()) {
                *b ^= *iv;
            }
            self.cipher
                .encrypt_block(GenericArray::from_mut_slice(chunk));
            self.iv.copy_from_slice(chunk);
        }

        let mut wire = Vec::with_capacity(2 + total);
        wire.extend_from_slice(&(total as u16).to_be_bytes());
        wire.extend_from_slice(&buf);
        Ok(wire)
    }

    pub fn send<W: Write>(&mut self, writer: &mut W, body: &[u8]) -> Result<()> {
        let wire = self.encode(body)?;
        writer.write_all(&wire)?;
        writer.flush()?;
        Ok(())
    }

    /// Pre-encrypts Shift down and Shift up records before sending either.
    pub fn encode_shift_pulse(&mut self) -> Result<(Vec<u8>, Vec<u8>)> {
        let down = self.encode(&key_event(KEY_SHIFT_L, true))?;
        let up = self.encode(&key_event(KEY_SHIFT_L, false))?;
        Ok((down, up))
    }

    pub fn shift_pulse<W: Write>(&mut self, writer: &mut W) -> Result<()> {
        let (down, up) = self.encode_shift_pulse()?;
        writer.write_all(&down)?;
        writer.flush()?;
        thread::sleep(SHIFT_PULSE_HOLD);
        writer.write_all(&up)?;
        writer.flush()?;
        Ok(())
    }

    /// Pre-encrypts all password keystrokes and Return into a single buffer.
    pub fn encode_unlock(&mut self, password: &[u8]) -> Result<Vec<u8>> {
        validate_password_bytes(password)?;
        let mut out = Vec::new();
        for &c in password {
            let needs_shift = c.is_ascii_uppercase() || SHIFT_SYMBOLS.contains(&c);
            if needs_shift {
                out.extend_from_slice(&self.encode(&key_event(KEY_SHIFT_L, true))?);
            }
            out.extend_from_slice(&self.encode(&key_event(u32::from(c), true))?);
            out.extend_from_slice(&self.encode(&key_event(u32::from(c), false))?);
            if needs_shift {
                out.extend_from_slice(&self.encode(&key_event(KEY_SHIFT_L, false))?);
            }
        }
        out.extend_from_slice(&self.encode(&key_event(KEY_RETURN, true))?);
        out.extend_from_slice(&self.encode(&key_event(KEY_RETURN, false))?);
        Ok(out)
    }

    /// Writes the entire encrypted password burst once. Never retries or replays.
    pub fn unlock<W: Write>(&mut self, writer: &mut W, password: &[u8]) -> Result<()> {
        let burst = self.encode_unlock(password)?;
        writer.write_all(&burst)?;
        writer.flush()?;
        Ok(())
    }

    /// Sends a single encrypted RFB PointerEvent (type 5).
    pub fn pointer<W: Write>(
        &mut self,
        writer: &mut W,
        button_mask: u8,
        x: u16,
        y: u16,
    ) -> Result<()> {
        self.send(writer, &pointer_event(button_mask, x, y))
    }

    /// Moves the pointer to `(x, y)` and performs a press/release click.
    pub fn click<W: Write>(
        &mut self,
        writer: &mut W,
        button_mask: u8,
        x: u16,
        y: u16,
    ) -> Result<()> {
        self.pointer(writer, 0, x, y)?;
        self.pointer(writer, button_mask, x, y)?;
        thread::sleep(CLICK_HOLD);
        self.pointer(writer, 0, x, y)?;
        Ok(())
    }
}

impl Rx {
    pub fn new(key: &[u8; 16], iv: &[u8; 16]) -> Self {
        Self {
            cipher: Aes128::new(GenericArray::from_slice(key)),
            iv: Zeroizing::new(*iv),
            seq: 0,
        }
    }

    pub fn receive<R: Read>(&mut self, reader: &mut R) -> Result<Vec<u8>> {
        let mut len_buf = [0u8; 2];
        reader.read_exact(&mut len_buf)?;
        let n = u16::from_be_bytes(len_buf) as usize;
        ensure!(
            n >= 32 && n.is_multiple_of(16),
            "invalid encrypted record length {n}"
        );

        let mut buf = Zeroizing::new(vec![0u8; n]);
        reader.read_exact(&mut buf)?;

        for chunk in buf.as_chunks_mut::<16>().0 {
            let next_iv = *chunk;
            self.cipher
                .decrypt_block(GenericArray::from_mut_slice(chunk));
            for (b, iv) in chunk.iter_mut().zip(self.iv.iter()) {
                *b ^= *iv;
            }
            *self.iv = next_iv;
        }

        let (payload, mac) = buf.split_at(n - 20);
        let mut matched_seq = None;
        for cand in self.seq..self.seq.saturating_add(6) {
            let mut hasher = Sha1::new();
            hasher.update(cand.to_be_bytes());
            hasher.update(payload);
            let expected = hasher.finalize();
            if bool::from(expected.as_slice().ct_eq(mac)) {
                matched_seq = Some(cand);
                break;
            }
        }
        let seq = matched_seq.context("encrypted record MAC verification failed")?;
        self.seq = seq.checked_add(1).context("RX sequence overflow")?;

        let body_len = u16::from_be_bytes([payload[0], payload[1]]) as usize;
        ensure!(
            body_len <= payload.len() - 2,
            "encrypted record body length out of bounds"
        );
        Ok(payload[2..2 + body_len].to_vec())
    }
}

pub fn key_event(sym: u32, down: bool) -> [u8; 8] {
    let [b0, b1, b2, b3] = sym.to_be_bytes();
    [4, u8::from(down), 0, 0, b0, b1, b2, b3]
}

pub fn pointer_event(button_mask: u8, x: u16, y: u16) -> [u8; 6] {
    let [x0, x1] = x.to_be_bytes();
    let [y0, y1] = y.to_be_bytes();
    [5, button_mask, x0, x1, y0, y1]
}

/// Maps Frostlight's normalized `0..=65535` desktop coordinates onto an RFB
/// framebuffer size `(width, height)`.
pub fn normalized_to_pointer(norm_x: u16, norm_y: u16, size: (u32, u32)) -> (u16, u16) {
    let scale = |v: u16, dim: u32| -> u16 {
        let max = dim.saturating_sub(1).min(u32::from(u16::MAX)) as u64;
        ((u64::from(v) * max + 32_767) / 65_535) as u16
    };
    (scale(norm_x, size.0), scale(norm_y, size.1))
}

/// Builds the 78-byte Apple client info + feature flags + extension message.
pub fn client_info_msg() -> [u8; 78] {
    let mut buf = [0u8; 78];
    buf[0..6].copy_from_slice(&[0x21, 0x00, 0x00, 0x3e, 0x00, 0x01]);
    let fields: [u32; 7] = [2, 6, 1, 0, 15, 3, 0];
    for (idx, val) in fields.into_iter().enumerate() {
        let start = 6 + idx * 4;
        buf[start..start + 4].copy_from_slice(&val.to_be_bytes());
    }
    buf[34..45].copy_from_slice(&[
        0xb0, 0x00, 0x0c, 0x03, 0x90, 0x00, 0x00, 0x00, 0x00, 0x00, 0x40,
    ]);
    buf[66..78].copy_from_slice(&[18, 0, 0, 1, 0, 1, 0, 1, 0, 0, 0, 1]);
    buf
}

/// Builds the 308-byte Apple virtual display request (`0x1d`) message.
pub fn virtual_display_msg(size: (u32, u32)) -> Vec<u8> {
    let (pw, ph) = normalize_display_size(size.0, size.1);
    let (lw, lh) = (pw / 2, ph / 2);
    let mm_w = pw as f32 * (369.45f32 / 3840.0);
    let mm_h = ph as f32 * (246.30f32 / 2560.0);
    let mut d = vec![0u8; 156];
    d[2..12].copy_from_slice(b"Frostlight");
    let header_fields: [u32; 6] = [1, 4, mm_w.to_bits(), mm_h.to_bits(), pw, ph];
    for (idx, val) in header_fields.into_iter().enumerate() {
        let start = 122 + idx * 4;
        d[start..start + 4].copy_from_slice(&val.to_be_bytes());
    }
    d[153] = 7;
    d[155] = 5;

    let scale_mode = |num: u32, den: u32| -> (u32, u32) {
        (((lw * num) / den) & !1, ((lh * num) / den) & !1)
    };
    let m0 = (lw, lh);
    let m1 = scale_mode(3, 4);
    let m4 = scale_mode(2, 3);
    let modes: [(u32, u32); 5] = [m0, m1, m0, m1, m4];
    for (w, h) in modes {
        d.extend_from_slice(&(2 * w).to_be_bytes());
        d.extend_from_slice(&(2 * h).to_be_bytes());
        d.extend_from_slice(&w.to_be_bytes());
        d.extend_from_slice(&h.to_be_bytes());
        d.extend_from_slice(&60.0f64.to_be_bytes());
        d.extend_from_slice(&[0u8; 4]);
    }
    let d_len = d.len() as u16;
    d[0..2].copy_from_slice(&d_len.to_be_bytes());

    let mut msg = Vec::with_capacity(4 + 8 + d.len());
    msg.extend_from_slice(&[0x1d, 0x00]);
    msg.extend_from_slice(&(d_len + 8).to_be_bytes());
    msg.extend_from_slice(&[0, 1, 0, 1, 0, 0, 0, 0]);
    msg.extend_from_slice(&d);
    msg
}

/// Builds the 56-byte SetEncodings message.
pub fn set_encodings_msg() -> [u8; 56] {
    const ENCODINGS: [i32; 13] = [
        1010, 1011, 1002, 6, 16, 1104, 1100, -223, 1101, 1105, 1107, 1109, 1110,
    ];
    let mut msg = [0u8; 56];
    msg[0..4].copy_from_slice(&[2, 0, 0, 13]);
    for (idx, enc) in ENCODINGS.into_iter().enumerate() {
        let start = 4 + idx * 4;
        msg[start..start + 4].copy_from_slice(&enc.to_be_bytes());
    }
    msg
}

fn read_wrapped_control_key<R: Read>(reader: &mut R) -> Result<[u8; 36]> {
    for _ in 0..32 {
        let mut ty = [0u8; 1];
        reader
            .read_exact(&mut ty)
            .context("reading RFB message type before control key")?;
        match ty[0] {
            20 => {
                let mut skip = [0u8; 7];
                reader.read_exact(&mut skip)?;
            }
            0 => {
                let mut hdr = [0u8; 3];
                reader.read_exact(&mut hdr)?;
                let rects = u16::from_be_bytes([hdr[1], hdr[2]]);
                ensure!(rects <= 64, "too many RFB rectangles before control key");
                let mut wrapped = None;
                for _ in 0..rects {
                    let mut rect_hdr = [0u8; 12];
                    reader.read_exact(&mut rect_hdr)?;
                    let encoding = u32::from_be_bytes(rect_hdr[8..12].try_into().unwrap());
                    match encoding {
                        1103 => {
                            let mut key_block = [0u8; 36];
                            reader.read_exact(&mut key_block)?;
                            wrapped = Some(key_block);
                        }
                        1010 | 1011 => {
                            let mut len_buf = [0u8; 2];
                            reader.read_exact(&mut len_buf)?;
                            let len = u16::from_be_bytes(len_buf) as usize;
                            let mut skip = vec![0u8; len];
                            reader.read_exact(&mut skip)?;
                        }
                        other => bail!("unexpected RFB encoding {other} before control key"),
                    }
                }
                if let Some(key_block) = wrapped {
                    return Ok(key_block);
                }
            }
            other => bail!("unexpected RFB message type {other} before control key"),
        }
    }
    bail!("RFB server did not deliver wrapped control key block")
}

/// Unwraps the 36-byte control key block (`wrapped[4..36]`) using AES-128-ECB.
pub fn unwrap_control_key(
    wrap_key: &Zeroizing<[u8; 16]>,
    wrapped: &[u8; 36],
) -> (Zeroizing<[u8; 16]>, Zeroizing<[u8; 16]>) {
    let cipher = Aes128::new(GenericArray::from_slice(&**wrap_key));
    let mut block0 = Zeroizing::new([0u8; 16]);
    let mut block1 = Zeroizing::new([0u8; 16]);
    block0.copy_from_slice(&wrapped[4..20]);
    block1.copy_from_slice(&wrapped[20..36]);
    cipher.decrypt_block(GenericArray::from_mut_slice(&mut *block0));
    cipher.decrypt_block(GenericArray::from_mut_slice(&mut *block1));
    (block0, block1)
}

/// Runs ClientInit/ServerInit, requests the virtual display, unwraps the
/// control channel keys, and transitions to encrypted RFB records.
pub fn start<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    wrap_key: Zeroizing<[u8; 16]>,
    display_size: (u32, u32),
) -> Result<(Tx, Rx)> {
    // 3.1 ClientInit & ServerInit
    writer.write_all(&[0xc1])?;
    writer.flush()?;

    let mut init_hdr = [0u8; 20];
    reader
        .read_exact(&mut init_hdr)
        .context("reading RFB ServerInit header")?;
    let mut name_len_buf = [0u8; 4];
    reader.read_exact(&mut name_len_buf)?;
    let name_len = u32::from_be_bytes(name_len_buf) as usize;
    ensure!(
        name_len <= MAX_SERVER_FRAME,
        "RFB desktop name too long ({name_len})"
    );
    let mut desktop_name = vec![0u8; name_len];
    reader.read_exact(&mut desktop_name)?;

    // 3.2 Client info, virtual display request (0x1d), SetEncodings
    let info = client_info_msg();
    let vdisplay = virtual_display_msg(display_size);
    let encodings = set_encodings_msg();
    writer.write_all(&info)?;
    writer.write_all(&vdisplay)?;
    writer.write_all(&encodings)?;
    writer.flush()?;

    // 3.3 Receive wrapped control key block
    let wrapped = read_wrapped_control_key(reader)?;

    // 3.4 Unwrap AES-128-CBC key + IV and enable encrypted records
    let (aes_key, iv) = unwrap_control_key(&wrap_key, &wrapped);
    drop(wrap_key);
    let mut tx = Tx::new(&aes_key, &iv);
    let rx = Rx::new(&aes_key, &iv);
    drop(aes_key);
    drop(iv);

    // Plaintext acknowledgement before switching to encrypted records.
    writer.write_all(&[18, 0, 0, 2, 0, 1, 0, 0])?;
    writer.flush()?;

    // Two initial encrypted control records (no video/audio media offer).
    tx.send(writer, &encodings)?;
    tx.send(writer, &[3, 0, 0, 0, 0, 0, 255, 255, 255, 255])?;
    Ok((tx, rx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{self, RFB_VERSION, SECURITY_TYPE_APPLE_SRP};
    use num_bigint::BigUint;
    use rand::{RngCore, rngs::OsRng};
    use rsa::{Pkcs1v15Encrypt, RsaPrivateKey, pkcs8::EncodePublicKey};
    use sha2::{Sha256, Sha512};
    use std::io::Cursor;
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    #[test]
    fn virtual_display_layout_and_offsets() {
        let msg = virtual_display_msg(DEFAULT_DISPLAY_SIZE);
        assert_eq!(msg.len(), 308);
        assert_eq!(&msg[0..2], &[0x1d, 0x00]);
        assert_eq!(u16::from_be_bytes([msg[2], msg[3]]), 304);
        assert_eq!(&msg[4..12], &[0, 1, 0, 1, 0, 0, 0, 0]);
        assert_eq!(u16::from_be_bytes([msg[12], msg[13]]), 296);
        assert_eq!(&msg[14..24], b"Frostlight");
        assert_eq!(msg[12 + 153], 7);
        assert_eq!(msg[12 + 155], 5);
        assert_eq!(&msg[168..172], &3840u32.to_be_bytes());
        assert_eq!(&msg[172..176], &2560u32.to_be_bytes());
        assert_eq!(client_info_msg().len(), 78);
        assert_eq!(set_encodings_msg().len(), 56);

        let mba = virtual_display_msg((2880, 1864));
        assert_eq!(mba.len(), 308);
        assert_eq!(&mba[168..172], &2880u32.to_be_bytes());
        assert_eq!(&mba[172..176], &1864u32.to_be_bytes());
        assert_eq!(&mba[176..180], &1440u32.to_be_bytes());
        assert_eq!(&mba[180..184], &932u32.to_be_bytes());
        assert_eq!(normalize_display_size(1920, 1080), (3840, 2160));
        assert_eq!(normalize_display_size(2880, 1864), (2880, 1864));
        assert_eq!(normalize_display_size(0, 0), DEFAULT_DISPLAY_SIZE);
    }

    #[test]
    fn chained_cbc_records_and_tamper_detection() -> Result<()> {
        let key = [0x42u8; 16];
        let iv = [0x11u8; 16];
        let mut tx = Tx::new(&key, &iv);
        let mut rx = Rx::new(&key, &iv);

        let mut wire = Vec::new();
        tx.send(&mut wire, b"first")?;
        tx.send(&mut wire, b"second-record-longer-payload")?;
        tx.send(&mut wire, b"third")?;

        // Identical bodies must produce different ciphertexts due to seq + CBC chaining.
        let mut tx2 = Tx::new(&key, &iv);
        let c1 = tx2.encode(b"same")?;
        let c2 = tx2.encode(b"same")?;
        assert_ne!(c1, c2);

        let mut cur = Cursor::new(&wire);
        assert_eq!(rx.receive(&mut cur)?, b"first");
        assert_eq!(rx.receive(&mut cur)?, b"second-record-longer-payload");
        assert_eq!(rx.receive(&mut cur)?, b"third");

        // Sequence jump within window (skip 3 records on sender -> valid if IV synced).
        let mut tx_skip = Tx::new(&key, &iv);
        let mut rx_skip = Rx::new(&key, &iv);
        let _ = tx_skip.encode(b"a")?;
        let mut rx_sync = Rx::new(&key, &iv);
        // Simulate server advancing seq by 3 while sharing current CBC state.
        tx_skip.seq = 3;
        rx_skip.iv = tx_skip.iv.clone();
        let rec = tx_skip.encode(b"jumped")?;
        assert_eq!(rx_skip.receive(&mut Cursor::new(&rec))?, b"jumped");
        assert_eq!(rx_skip.seq, 4);

        // Sequence jump outside window (>= 6) must fail.
        tx_skip.seq = 20;
        rx_sync.iv = tx_skip.iv.clone();
        let rec_far = tx_skip.encode(b"too-far")?;
        assert!(rx_sync.receive(&mut Cursor::new(&rec_far)).is_err());

        // Single-bit ciphertext tamper must fail MAC verification.
        let mut tx_t = Tx::new(&key, &iv);
        let mut rx_t = Rx::new(&key, &iv);
        let mut tampered = tx_t.encode(b"secret")?;
        tampered[10] ^= 0x01;
        assert!(rx_t.receive(&mut Cursor::new(&tampered)).is_err());

        Ok(())
    }

    #[test]
    fn keyboard_and_shift_encoding() -> Result<()> {
        let key = [0x7au8; 16];
        let iv = [0x33u8; 16];
        let mut tx = Tx::new(&key, &iv);
        let mut rx = Rx::new(&key, &iv);

        let burst = tx.encode_unlock(b"aB! 9")?;
        let mut cur = Cursor::new(&burst);
        let mut events = Vec::new();
        while (cur.position() as usize) < burst.len() {
            let body = rx.receive(&mut cur)?;
            assert_eq!(body.len(), 8);
            assert_eq!(body[0], 4);
            let down = body[1] != 0;
            let sym = u32::from_be_bytes(body[4..8].try_into().unwrap());
            events.push((sym, down));
        }

        let expected = vec![
            // 'a' (no shift)
            (b'a' as u32, true),
            (b'a' as u32, false),
            // 'B' (shift)
            (KEY_SHIFT_L, true),
            (b'B' as u32, true),
            (b'B' as u32, false),
            (KEY_SHIFT_L, false),
            // '!' (shift)
            (KEY_SHIFT_L, true),
            (b'!' as u32, true),
            (b'!' as u32, false),
            (KEY_SHIFT_L, false),
            // ' ' (no shift)
            (b' ' as u32, true),
            (b' ' as u32, false),
            // '9' (no shift)
            (b'9' as u32, true),
            (b'9' as u32, false),
            // Return
            (KEY_RETURN, true),
            (KEY_RETURN, false),
        ];
        assert_eq!(events, expected);

        // Shift pulse pre-encrypts down + up.
        let (down_wire, up_wire) = tx.encode_shift_pulse()?;
        assert_eq!(
            rx.receive(&mut Cursor::new(&down_wire))?,
            key_event(KEY_SHIFT_L, true)
        );
        assert_eq!(
            rx.receive(&mut Cursor::new(&up_wire))?,
            key_event(KEY_SHIFT_L, false)
        );

        // Invalid passwords rejected.
        assert!(tx.encode_unlock(b"").is_err());
        assert!(tx.encode_unlock(&[b'x'; 257]).is_err());
        assert!(tx.encode_unlock(b"bad\tpass").is_err());
        Ok(())
    }

    #[test]
    fn pointer_event_and_normalized_mapping() -> Result<()> {
        assert_eq!(pointer_event(1, 0x0123, 0x0456), [5, 1, 0x01, 0x23, 0x04, 0x56]);
        assert_eq!(normalized_to_pointer(0, 0, (2880, 1864)), (0, 0));
        assert_eq!(
            normalized_to_pointer(65_535, 65_535, (2880, 1864)),
            (2879, 1863)
        );
        assert_eq!(
            normalized_to_pointer(32_768, 32_768, (2880, 1864)),
            (1440, 932)
        );

        let key = [0x24u8; 16];
        let iv = [0x68u8; 16];
        let mut tx = Tx::new(&key, &iv);
        let mut rx = Rx::new(&key, &iv);
        let mut wire = Vec::new();
        tx.pointer(&mut wire, 0, 100, 200)?;
        tx.pointer(&mut wire, 1, 100, 200)?;
        tx.pointer(&mut wire, 0, 100, 200)?;

        let mut cur = Cursor::new(&wire);
        assert_eq!(rx.receive(&mut cur)?, pointer_event(0, 100, 200));
        assert_eq!(rx.receive(&mut cur)?, pointer_event(1, 100, 200));
        assert_eq!(rx.receive(&mut cur)?, pointer_event(0, 100, 200));
        Ok(())
    }

    #[test]
    fn full_loopback_rfb_auth_and_encrypted_control_channel() -> Result<()> {
        let priv_key = RsaPrivateKey::new(&mut OsRng, 2048)?;
        let spki = priv_key.to_public_key().to_public_key_der()?;
        let user = "alice";
        let password = b"S3cur3!Pass";
        let salt = b"salty-srp-test!!";
        let rounds = 50u64;
        let cookie = b"sess-cookie";
        let ctrl_key = [0x99u8; 16];
        let ctrl_iv = [0x55u8; 16];

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;

        let server = thread::spawn(move || -> Result<Vec<(u32, bool)>> {
            let (mut s, _) = listener.accept()?;
            s.write_all(RFB_VERSION)?;
            s.flush()?;
            let mut ver = [0u8; 12];
            s.read_exact(&mut ver)?;
            assert_eq!(&ver, RFB_VERSION);
            s.write_all(&[1, SECURITY_TYPE_APPLE_SRP])?;
            s.flush()?;

            let mut key_req = [0u8; 15];
            s.read_exact(&mut key_req)?;
            let der = spki.as_bytes();
            let mut reply = vec![0u8; 2];
            reply.extend_from_slice(&(der.len() as u32).to_be_bytes());
            reply.extend_from_slice(der);
            s.write_all(&(reply.len() as u32).to_be_bytes())?;
            s.write_all(&reply)?;
            s.flush()?;

            let user_frame = auth::read_u32_framed(&mut s)?;
            let dec = priv_key.decrypt(Pkcs1v15Encrypt, &user_frame[10..266])?;
            assert_eq!(&dec[8..8 + user.len()], user.as_bytes());

            let prime = auth::rfc3526_group16_prime();
            let n_int = BigUint::from_bytes_be(prime);
            let g_int = BigUint::from(2u8);
            let mut g_pad = [0u8; 512];
            g_pad[511] = 2;

            let mut dk = [0u8; 128];
            pbkdf2::pbkdf2_hmac::<Sha512>(password, salt, rounds as u32, &mut dk);
            let mut h = Sha512::new();
            h.update(b":");
            h.update(dk);
            let inner: [u8; 64] = h.finalize().into();
            let mut h2 = Sha512::new();
            h2.update(salt);
            h2.update(inner);
            let x_int = BigUint::from_bytes_be(&h2.finalize());
            let v_int = g_int.modpow(&x_int, &n_int);

            let mut hk = Sha512::new();
            hk.update(prime);
            hk.update(g_pad);
            let k_int = BigUint::from_bytes_be(&hk.finalize());

            let mut b_sec = [0u8; 64];
            OsRng.fill_bytes(&mut b_sec);
            b_sec[0] |= 0x80;
            let b_exp = BigUint::from_bytes_be(&b_sec);
            let b_pub_int = (&k_int * &v_int + g_int.modpow(&b_exp, &n_int)) % &n_int;
            let b_bytes = b_pub_int.to_bytes_be();
            let mut server_pub = [0u8; 512];
            server_pub[512 - b_bytes.len()..].copy_from_slice(&b_bytes);

            let mut ch = vec![0u8; 12];
            ch.push(0);
            ch.extend_from_slice(prime);
            ch.extend_from_slice(&1u16.to_be_bytes());
            ch.push(2);
            ch.push(salt.len() as u8);
            ch.extend_from_slice(salt);
            ch.extend_from_slice(&512u16.to_be_bytes());
            ch.extend_from_slice(&server_pub);
            ch.extend_from_slice(&rounds.to_be_bytes());
            ch.extend_from_slice(&(cookie.len() as u16).to_be_bytes());
            ch.extend_from_slice(cookie);
            s.write_all(&(ch.len() as u32).to_be_bytes())?;
            s.write_all(&ch)?;
            s.flush()?;

            let resp_frame = auth::read_u32_framed(&mut s)?;
            let inner_len = u32::from_be_bytes(resp_frame[10..14].try_into().unwrap()) as usize;
            let inner_resp = &resp_frame[14..14 + inner_len];
            let a_len = u16::from_be_bytes(inner_resp[0..2].try_into().unwrap()) as usize;
            let client_pub = &inner_resp[2..2 + a_len];
            let a_int = BigUint::from_bytes_be(client_pub);
            let mut hu = Sha512::new();
            hu.update(client_pub);
            hu.update(server_pub);
            let u_int = BigUint::from_bytes_be(&hu.finalize());
            let s_srv_int =
                ((&a_int * v_int.modpow(&u_int, &n_int)) % &n_int).modpow(&b_exp, &n_int);
            let sb = s_srv_int.to_bytes_be();
            let mut s_srv = [0u8; 512];
            s_srv[512 - sb.len()..].copy_from_slice(&sb);
            let k_srv: [u8; 64] = Sha512::digest(s_srv).into();
            let wrap_digest = Sha256::digest(k_srv);
            let mut wrap_key = [0u8; 16];
            wrap_key.copy_from_slice(&wrap_digest[..16]);

            s.write_all(&0u32.to_be_bytes())?;
            s.write_all(&0u32.to_be_bytes())?;
            s.flush()?;

            // ClientInit -> ServerInit
            let mut ci = [0u8; 1];
            s.read_exact(&mut ci)?;
            assert_eq!(ci[0], 0xc1);
            s.write_all(&[0u8; 20])?;
            s.write_all(&4u32.to_be_bytes())?;
            s.write_all(b"Mac!")?;
            s.flush()?;

            // Read client info (78), 0x1d (308), SetEncodings (56).
            let mut info = [0u8; 78];
            let mut vd = [0u8; 308];
            let mut enc = [0u8; 56];
            s.read_exact(&mut info)?;
            s.read_exact(&mut vd)?;
            s.read_exact(&mut enc)?;
            assert_eq!(&vd[168..172], &3840u32.to_be_bytes());

            // Send type 20 (7 skipped bytes), then FramebufferUpdate with 1010 + 1103 wrapped key.
            s.write_all(&[20, 1, 2, 3, 4, 5, 6, 7])?;
            let cipher = Aes128::new(GenericArray::from_slice(&wrap_key));
            let mut b0 = GenericArray::clone_from_slice(&ctrl_key);
            let mut b1 = GenericArray::clone_from_slice(&ctrl_iv);
            cipher.encrypt_block(&mut b0);
            cipher.encrypt_block(&mut b1);
            let mut wrapped_block = [0u8; 36];
            wrapped_block[4..20].copy_from_slice(&b0);
            wrapped_block[20..36].copy_from_slice(&b1);

            let mut fbu = vec![0, 0, 0, 2];
            // Rect 1: encoding 1010 with 3 bytes payload
            fbu.extend_from_slice(&[0u8; 8]);
            fbu.extend_from_slice(&1010u32.to_be_bytes());
            fbu.extend_from_slice(&3u16.to_be_bytes());
            fbu.extend_from_slice(&[9, 8, 7]);
            // Rect 2: encoding 1103 with 36-byte wrapped key block
            fbu.extend_from_slice(&[0u8; 8]);
            fbu.extend_from_slice(&1103u32.to_be_bytes());
            fbu.extend_from_slice(&wrapped_block);
            s.write_all(&fbu)?;
            s.flush()?;

            // Plaintext ack
            let mut ack = [0u8; 8];
            s.read_exact(&mut ack)?;
            assert_eq!(ack, [18, 0, 0, 2, 0, 1, 0, 0]);

            // Receive encrypted records from client.
            let mut srv_rx = Rx::new(&ctrl_key, &ctrl_iv);
            let rec_enc = srv_rx.receive(&mut s)?;
            assert_eq!(rec_enc, set_encodings_msg());
            let rec_fbur = srv_rx.receive(&mut s)?;
            assert_eq!(rec_fbur, [3, 0, 0, 0, 0, 0, 255, 255, 255, 255]);

            // Send one encrypted server keepalive record to verify client RX.
            let mut srv_tx = Tx::new(&ctrl_key, &ctrl_iv);
            srv_tx.send(&mut s, b"server-ok")?;

            // Receive Shift pulse (2 events) + password burst.
            let mut keys = Vec::new();
            while let Ok(body) = srv_rx.receive(&mut s) {
                if body.len() == 8 && body[0] == 4 {
                    let down = body[1] != 0;
                    let sym = u32::from_be_bytes(body[4..8].try_into().unwrap());
                    keys.push((sym, down));
                    if sym == KEY_RETURN && !down {
                        break;
                    }
                }
            }
            Ok(keys)
        });

        let mut cli_r = TcpStream::connect(addr)?;
        let mut cli_w = cli_r.try_clone()?;
        auth::hello(&mut cli_r, &mut cli_w)?;
        let wrap_key = auth::login(&mut cli_r, &mut cli_w, user, password)?;
        let (mut tx, mut rx) = start(&mut cli_r, &mut cli_w, wrap_key, DEFAULT_DISPLAY_SIZE)?;

        assert_eq!(rx.receive(&mut cli_r)?, b"server-ok");
        tx.shift_pulse(&mut cli_w)?;
        tx.unlock(&mut cli_w, password)?;

        let received = server.join().expect("server panicked")?;
        assert_eq!(received[0], (KEY_SHIFT_L, true));
        assert_eq!(received[1], (KEY_SHIFT_L, false));
        assert_eq!(*received.last().unwrap(), (KEY_RETURN, false));
        Ok(())
    }
}
