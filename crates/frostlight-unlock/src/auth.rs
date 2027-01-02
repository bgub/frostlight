use anyhow::{Context, Result, bail, ensure};
use num_bigint::BigUint;
use rand::{RngCore, rngs::OsRng};
use rsa::{Pkcs1v15Encrypt, RsaPublicKey, pkcs8::DecodePublicKey, traits::PublicKeyParts};
use sha2::{Digest, Sha256, Sha512};
use std::io::{Read, Write};
use std::sync::OnceLock;
use zeroize::Zeroizing;

pub const RFB_VERSION: &[u8; 12] = b"RFB 003.889\n";
pub const SECURITY_TYPE_APPLE_SRP: u8 = 33;
pub const MAX_SERVER_FRAME: usize = 65535;
const MAX_PBKDF2_ROUNDS: u64 = 1_000_000;
const MAX_COOKIE_LEN: usize = 466;
const USERNAME_FRAME_LEN: usize = 650;
const SRP_RESPONSE_FRAME_LEN: usize = 1076;
const GROUP_BYTES: usize = 512;

/// Computes the exact RFC 3526 Group 16 (4096-bit MODP) prime from its closed-form
/// definition: 2^4096 - 2^4032 - 1 + 2^64 * (floor(2^3966 * pi) + 240904).
pub fn rfc3526_group16_prime() -> &'static [u8; GROUP_BYTES] {
    static PRIME: OnceLock<[u8; GROUP_BYTES]> = OnceLock::new();
    PRIME.get_or_init(|| {
        const BITS: usize = 4200;
        let one = BigUint::from(1u8) << BITS;
        let arccot = |x: u32| -> BigUint {
            let x2 = BigUint::from(x * x);
            let mut term = &one / x;
            let mut total = term.clone();
            let mut n = 1u32;
            let mut subtract = true;
            while term > BigUint::ZERO {
                term /= &x2;
                n += 2;
                let part = &term / n;
                if subtract {
                    total -= part;
                } else {
                    total += part;
                }
                subtract = !subtract;
            }
            total
        };
        // Machin's formula: pi/4 = 4*arccot(5) - arccot(239)
        let pi_scaled = ((arccot(5) << 2) - arccot(239)) << 2;
        let floor_term: BigUint = pi_scaled >> (BITS - 3966);
        let p: BigUint = (BigUint::from(1u8) << 4096)
            - (BigUint::from(1u8) << 4032)
            - BigUint::from(1u8)
            + ((floor_term + BigUint::from(240_904u32)) << 64);
        let bytes = p.to_bytes_be();
        assert_eq!(bytes.len(), GROUP_BYTES);
        let mut out = [0u8; GROUP_BYTES];
        out.copy_from_slice(&bytes);
        out
    })
}

pub fn validate_user(user: &str) -> Result<()> {
    ensure!(
        !user.is_empty()
            && user.len() <= 64
            && user
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && !user.starts_with(['.', '-']),
        "invalid macOS username"
    );
    Ok(())
}

pub fn validate_password_bytes(password: &[u8]) -> Result<()> {
    ensure!(
        !password.is_empty() && password.len() <= 256,
        "password must be 1..=256 bytes"
    );
    ensure!(
        password.iter().all(|&b| (32..=126).contains(&b)),
        "password must contain only printable ASCII characters"
    );
    Ok(())
}

/// Performs RFB 003.889 version negotiation and verifies security type 33 is offered.
pub fn hello<R: Read, W: Write>(reader: &mut R, writer: &mut W) -> Result<()> {
    let mut version = [0u8; 12];
    reader
        .read_exact(&mut version)
        .context("reading RFB server version")?;
    ensure!(&version == RFB_VERSION, "unexpected RFB server version");

    writer
        .write_all(RFB_VERSION)
        .context("writing RFB client version")?;
    writer.flush().context("flushing RFB client version")?;

    let mut count_buf = [0u8; 1];
    reader
        .read_exact(&mut count_buf)
        .context("reading RFB security type count")?;
    let count = count_buf[0] as usize;
    ensure!(count > 0, "RFB server offered no security types");

    let mut types = vec![0u8; count];
    reader
        .read_exact(&mut types)
        .context("reading RFB security types")?;
    ensure!(
        types.contains(&SECURITY_TYPE_APPLE_SRP),
        "RFB server does not support Apple SRP security type 33"
    );
    Ok(())
}

/// The Mac explicitly rejected the supplied credentials.
#[derive(Debug)]
pub struct CredentialRejected(pub u32);

impl std::fmt::Display for CredentialRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Mac sign-in rejected (RFB status {})", self.0)
    }
}
impl std::error::Error for CredentialRejected {}

pub fn check_security_result(result: u32) -> Result<()> {
    match result {
        0 => Ok(()),
        // RFC 6143: 1 means authentication failed.
        1 => Err(CredentialRejected(result).into()),
        other => bail!("unexpected RFB SecurityResult {other}"),
    }
}

/// A warmed connection closed before any credentials were sent.
#[derive(Debug)]
pub struct TransportClosed;

impl std::fmt::Display for TransportClosed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Screen Sharing connection closed before authentication")
    }
}
impl std::error::Error for TransportClosed {}

pub fn is_transport_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        if cause.downcast_ref::<TransportClosed>().is_some() {
            return true;
        }
        cause.downcast_ref::<std::io::Error>().is_some_and(|e| {
            matches!(
                e.kind(),
                std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::NotConnected
                    | std::io::ErrorKind::TimedOut
            )
        })
    })
}

/// Runs Apple RFB security type 33 (RSA username encryption + SRP-6a SHA-512) and
/// returns the 16-byte AES key-wrapping key derived from SHA-256(K)[0..16].
#[cfg(test)]
pub fn login<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    user: &str,
    password: &[u8],
) -> Result<Zeroizing<[u8; 16]>> {
    login_with(reader, writer, user, password, &mut || Ok(()))
}

/// Like `login`, calling `before_credentials` immediately before the first
/// credential-bearing write. An error from that callback prevents the write.
pub fn login_with<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    user: &str,
    password: &[u8],
    before_credentials: &mut dyn FnMut() -> Result<()>,
) -> Result<Zeroizing<[u8; 16]>> {
    validate_user(user)?;
    validate_password_bytes(password)?;

    // 2.2.1 Select security type 33 and request server RSA public key (15 bytes).
    const SELECT_AND_KEY_REQ: &[u8; 15] = b"\x21\x00\x00\x00\x0a\x01\x00RSA1\x00\x00\x00\x00";
    writer
        .write_all(SELECT_AND_KEY_REQ)
        .context("writing security type 33 key request")?;
    writer.flush()?;

    // 2.2.2 Read u32-length-prefixed reply containing X.509 SPKI DER RSA public key.
    let reply = read_u32_framed(reader).context("reading RSA public key reply")?;
    let mut cur = SliceReader::new(&reply);
    cur.skip(2)?;
    let der = cur.take_u32_bytes()?;
    let pub_key =
        RsaPublicKey::from_public_key_der(der).context("parsing server RSA public key")?;
    ensure!(
        pub_key.size() == 256,
        "expected 2048-bit server RSA key, got {} bytes",
        pub_key.size()
    );

    // 2.2.4-2.2.7 Encrypt username block with PKCS#1 v1.5 and submit 650-byte frame.
    let mut user_block = Vec::with_capacity(8 + user.len() + 3);
    user_block.extend_from_slice(&((user.len() + 7) as u32).to_be_bytes());
    user_block.extend_from_slice(&(user.len() as u32).to_be_bytes());
    user_block.extend_from_slice(user.as_bytes());
    user_block.extend_from_slice(&[0u8; 3]);

    let ciphertext = pub_key
        .encrypt(&mut OsRng, Pkcs1v15Encrypt, &user_block)
        .context("encrypting username block")?;
    ensure!(ciphertext.len() == 256, "unexpected RSA ciphertext length");

    let mut req = [0u8; USERNAME_FRAME_LEN];
    req[0..10].copy_from_slice(b"\x01\x00RSA1\x00\x02\x01\x00");
    req[10..266].copy_from_slice(&ciphertext);

    before_credentials()?;
    writer.write_all(&(USERNAME_FRAME_LEN as u32).to_be_bytes())?;
    writer.write_all(&req)?;
    writer.flush()?;

    // 2.3.1 Read SRP-6a challenge packet.
    let challenge_pkt = read_u32_framed(reader).context("reading SRP challenge packet")?;
    let challenge = parse_srp_challenge(&challenge_pkt)?;

    // 2.3.3 Compute SRP-6a client public value, proof M1, and wrap key.
    let mut a_bytes = Zeroizing::new([0u8; 64]);
    OsRng.fill_bytes(&mut *a_bytes);
    a_bytes[0] |= 0x80;

    let proof = compute_srp_proof(&challenge, password, &a_bytes)?;

    // 2.3.4-2.3.6 Build and send 1076-byte SRP response frame.
    let mut nonce = [0u8; 16];
    OsRng.fill_bytes(&mut nonce);

    let mut resp = Vec::with_capacity(2 + GROUP_BYTES + 1 + 64 + 2 + challenge.cookie.len() + 1 + 16);
    resp.extend_from_slice(&(GROUP_BYTES as u16).to_be_bytes());
    resp.extend_from_slice(&proof.client_pub);
    resp.push(64);
    resp.extend_from_slice(&proof.m1);
    resp.extend_from_slice(&(challenge.cookie.len() as u16).to_be_bytes());
    resp.extend_from_slice(challenge.cookie);
    resp.push(16);
    resp.extend_from_slice(&nonce);

    let mut frame = Vec::with_capacity(SRP_RESPONSE_FRAME_LEN);
    frame.extend_from_slice(b"\x01\x00RSA1\x00\x02");
    let outer_len: u16 = (resp.len() + 4)
        .try_into()
        .context("SRP response length overflow")?;
    frame.extend_from_slice(&outer_len.to_be_bytes());
    frame.extend_from_slice(&(resp.len() as u32).to_be_bytes());
    frame.extend_from_slice(&resp);
    ensure!(
        frame.len() <= SRP_RESPONSE_FRAME_LEN,
        "SRP response frame exceeds {SRP_RESPONSE_FRAME_LEN} bytes"
    );
    frame.resize(SRP_RESPONSE_FRAME_LEN, 0);

    writer.write_all(&(SRP_RESPONSE_FRAME_LEN as u32).to_be_bytes())?;
    writer.write_all(&frame)?;
    writer.flush()?;

    // 2.3.7 Consume server SRP reply frame.
    let _server_reply = read_u32_framed(reader).context("reading SRP server reply")?;

    // 2.3.8 Read RFB SecurityResult.
    let mut res_buf = [0u8; 4];
    reader
        .read_exact(&mut res_buf)
        .context("reading RFB SecurityResult")?;
    let result = u32::from_be_bytes(res_buf);
    check_security_result(result)?;

    Ok(proof.wrap_key)
}

struct SrpProof {
    client_pub: [u8; GROUP_BYTES],
    m1: [u8; 64],
    wrap_key: Zeroizing<[u8; 16]>,
}

#[derive(Debug)]
struct SrpChallenge<'a> {
    modulus: &'a [u8; GROUP_BYTES],
    generator: u8,
    salt: &'a [u8],
    server_pub: &'a [u8; GROUP_BYTES],
    rounds: u64,
    cookie: &'a [u8],
}

fn parse_srp_challenge(pkt: &[u8]) -> Result<SrpChallenge<'_>> {
    let mut cur = SliceReader::new(pkt);
    cur.skip(12)?;
    let status = cur.take_u8()?;
    ensure!(status == 0, "SRP challenge status error ({status})");

    let modulus_slice = cur.take(GROUP_BYTES)?;
    let modulus: &[u8; GROUP_BYTES] = modulus_slice.try_into().unwrap();
    ensure!(
        modulus == rfc3526_group16_prime(),
        "SRP modulus does not match RFC 3526 Group 16"
    );

    let gen_raw = cur.take_u16_bytes()?;
    let gen_trimmed = match gen_raw.iter().position(|&b| b != 0) {
        Some(pos) => &gen_raw[pos..],
        None => &[],
    };
    ensure!(
        gen_trimmed.len() == 1 && matches!(gen_trimmed[0], 2 | 5),
        "unsupported SRP generator"
    );
    let generator = gen_trimmed[0];

    let salt = cur.take_u8_bytes()?;
    ensure!(!salt.is_empty(), "empty SRP salt");

    let server_pub_slice = cur.take_u16_bytes()?;
    ensure!(
        server_pub_slice.len() == GROUP_BYTES,
        "invalid SRP server public key length"
    );
    let server_pub: &[u8; GROUP_BYTES] = server_pub_slice.try_into().unwrap();

    let n_int = BigUint::from_bytes_be(modulus);
    let b_int = BigUint::from_bytes_be(server_pub);
    ensure!(
        b_int > BigUint::ZERO && b_int < n_int,
        "invalid SRP server public value"
    );

    let rounds = cur.take_u64()?;
    ensure!(
        (1..=MAX_PBKDF2_ROUNDS).contains(&rounds),
        "SRP PBKDF2 rounds out of range: {rounds}"
    );

    let cookie = cur.take_u16_bytes()?;
    ensure!(cookie.len() <= MAX_COOKIE_LEN, "SRP cookie too large");

    Ok(SrpChallenge {
        modulus,
        generator,
        salt,
        server_pub,
        rounds,
        cookie,
    })
}

fn compute_srp_proof(
    ch: &SrpChallenge<'_>,
    password: &[u8],
    client_secret: &[u8; 64],
) -> Result<SrpProof> {
    let n_int = BigUint::from_bytes_be(ch.modulus);
    let g_int = BigUint::from(ch.generator);
    let mut g_pad = [0u8; GROUP_BYTES];
    g_pad[GROUP_BYTES - 1] = ch.generator;

    let a_int = BigUint::from_bytes_be(client_secret);
    let client_pub_int = g_int.modpow(&a_int, &n_int);
    let client_pub = to_be_512(&client_pub_int)?;

    let u_hash = sha512_parts(&[&client_pub, ch.server_pub]);
    let u_int = BigUint::from_bytes_be(&u_hash);
    ensure!(u_int > BigUint::ZERO, "degenerate SRP scrambling parameter");

    let k_hash = sha512_parts(&[ch.modulus, &g_pad]);
    let k_int = BigUint::from_bytes_be(&k_hash);

    let mut dk = Zeroizing::new([0u8; 128]);
    pbkdf2::pbkdf2_hmac::<Sha512>(password, ch.salt, ch.rounds as u32, &mut *dk);

    let inner = Zeroizing::new(sha512_parts(&[b":", &*dk]));
    let x_hash = Zeroizing::new(sha512_parts(&[ch.salt, &*inner]));
    let x_int = BigUint::from_bytes_be(&*x_hash);

    let v_int = g_int.modpow(&x_int, &n_int);
    let b_int = BigUint::from_bytes_be(ch.server_pub);
    let kv = (&k_int * &v_int) % &n_int;
    let base = if b_int >= kv {
        &b_int - &kv
    } else {
        &b_int + &n_int - &kv
    };
    ensure!(base > BigUint::ZERO, "degenerate SRP shared base");

    let exp = &a_int + &u_int * &x_int;
    let s_int = base.modpow(&exp, &n_int);
    let s_bytes = Zeroizing::new(to_be_512(&s_int)?);
    let session_key = Zeroizing::new(sha512_parts(&[&*s_bytes]));

    let h_n = sha512_parts(&[ch.modulus]);
    let h_g = sha512_parts(&[&g_pad]);
    let mut group_xor = [0u8; 64];
    for i in 0..64 {
        group_xor[i] = h_n[i] ^ h_g[i];
    }
    let h_empty = sha512_parts(&[b""]);
    let m1 = sha512_parts(&[
        &group_xor,
        &h_empty,
        ch.salt,
        &client_pub,
        ch.server_pub,
        &*session_key,
    ]);

    let key_sha256: Zeroizing<[u8; 32]> = Zeroizing::new(Sha256::digest(*session_key).into());
    let mut wrap_key = Zeroizing::new([0u8; 16]);
    wrap_key.copy_from_slice(&key_sha256[..16]);

    Ok(SrpProof {
        client_pub,
        m1,
        wrap_key,
    })
}

fn sha512_parts(parts: &[&[u8]]) -> [u8; 64] {
    let mut hasher = Sha512::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

fn to_be_512(v: &BigUint) -> Result<[u8; GROUP_BYTES]> {
    let bytes = v.to_bytes_be();
    ensure!(bytes.len() <= GROUP_BYTES, "group element exceeds 512 bytes");
    let mut out = [0u8; GROUP_BYTES];
    out[GROUP_BYTES - bytes.len()..].copy_from_slice(&bytes);
    Ok(out)
}

pub(crate) fn read_u32_framed<R: Read>(reader: &mut R) -> Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    ensure!(
        len <= MAX_SERVER_FRAME,
        "server frame length {len} exceeds {MAX_SERVER_FRAME}"
    );
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    Ok(buf)
}

struct SliceReader<'a> {
    data: &'a [u8],
}

impl<'a> SliceReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.data.len() < n {
            bail!("unexpected end of server packet");
        }
        let (head, tail) = self.data.split_at(n);
        self.data = tail;
        Ok(head)
    }

    fn skip(&mut self, n: usize) -> Result<()> {
        let _ = self.take(n)?;
        Ok(())
    }

    fn take_u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn take_u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn take_u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn take_u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn take_u8_bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.take_u8()? as usize;
        self.take(n)
    }

    fn take_u16_bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.take_u16()? as usize;
        self.take(n)
    }

    fn take_u32_bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.take_u32()? as usize;
        ensure!(n <= MAX_SERVER_FRAME, "nested field exceeds {MAX_SERVER_FRAME}");
        self.take(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::{RsaPrivateKey, pkcs8::EncodePublicKey};
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    fn build_challenge_pkt(
        status: u8,
        modulus: &[u8; 512],
        generator: &[u8],
        salt: &[u8],
        server_pub: &[u8],
        rounds: u64,
        cookie: &[u8],
    ) -> Vec<u8> {
        let mut pkt = vec![0u8; 12];
        pkt.push(status);
        pkt.extend_from_slice(modulus);
        pkt.extend_from_slice(&(generator.len() as u16).to_be_bytes());
        pkt.extend_from_slice(generator);
        pkt.push(salt.len() as u8);
        pkt.extend_from_slice(salt);
        pkt.extend_from_slice(&(server_pub.len() as u16).to_be_bytes());
        pkt.extend_from_slice(server_pub);
        pkt.extend_from_slice(&rounds.to_be_bytes());
        pkt.extend_from_slice(&(cookie.len() as u16).to_be_bytes());
        pkt.extend_from_slice(cookie);
        pkt
    }

    #[test]
    fn rfc3526_group16_prime_edges() {
        let p = rfc3526_group16_prime();
        assert_eq!(p.len(), 512);
        assert_eq!(&p[..8], &[0xff; 8]);
        assert_eq!(&p[8..16], &[0xc9, 0x0f, 0xda, 0xa2, 0x21, 0x68, 0xc2, 0x34]);
        assert_eq!(&p[504..], &[0xff; 8]);
    }

    #[test]
    fn user_and_password_validation() {
        assert!(validate_user("alice").is_ok());
        assert!(validate_user("alice_1-2.3").is_ok());
        for bad in ["", ".hidden", "-dash", "alice bob", "a/b", "a;id", &"a".repeat(65)] {
            assert!(validate_user(bad).is_err(), "should reject {bad:?}");
        }
        assert!(validate_password_bytes(b"Pass!123 ~").is_ok());
        assert!(validate_password_bytes(b"").is_err());
        assert!(validate_password_bytes(&[b'a'; 257]).is_err());
        assert!(validate_password_bytes(b"line\nbreak").is_err());
        assert!(validate_password_bytes(&[0x7f]).is_err());
    }

    #[test]
    fn srp_challenge_parameter_validation() {
        let prime = rfc3526_group16_prime();
        let mut valid_b = [0u8; 512];
        valid_b[511] = 7;

        let ok = build_challenge_pkt(0, prime, &[0, 2], b"salt", &valid_b, 1000, b"ck");
        assert!(parse_srp_challenge(&ok).is_ok());

        // Non-zero status.
        let bad = build_challenge_pkt(1, prime, &[2], b"salt", &valid_b, 1000, b"ck");
        assert!(parse_srp_challenge(&bad).is_err());

        // Wrong modulus.
        let mut wrong_n = *prime;
        wrong_n[100] ^= 1;
        let bad = build_challenge_pkt(0, &wrong_n, &[2], b"salt", &valid_b, 1000, b"ck");
        assert!(parse_srp_challenge(&bad).is_err());

        // Bad generator.
        let bad = build_challenge_pkt(0, prime, &[3], b"salt", &valid_b, 1000, b"ck");
        assert!(parse_srp_challenge(&bad).is_err());

        // Generator 5 allowed.
        let ok5 = build_challenge_pkt(0, prime, &[5], b"salt", &valid_b, 1000, b"ck");
        assert!(parse_srp_challenge(&ok5).is_ok());

        // Zero or >= N server_pub.
        let zero_b = [0u8; 512];
        let bad = build_challenge_pkt(0, prime, &[2], b"salt", &zero_b, 1000, b"ck");
        assert!(parse_srp_challenge(&bad).is_err());
        let bad = build_challenge_pkt(0, prime, &[2], b"salt", prime, 1000, b"ck");
        assert!(parse_srp_challenge(&bad).is_err());

        // Rounds out of range.
        let bad = build_challenge_pkt(0, prime, &[2], b"salt", &valid_b, 0, b"ck");
        assert!(parse_srp_challenge(&bad).is_err());
        let bad = build_challenge_pkt(0, prime, &[2], b"salt", &valid_b, 1_000_001, b"ck");
        assert!(parse_srp_challenge(&bad).is_err());

        // Empty salt.
        let bad = build_challenge_pkt(0, prime, &[2], b"", &valid_b, 1000, b"ck");
        assert!(parse_srp_challenge(&bad).is_err());

        // Oversized cookie.
        let big_cookie = vec![0xaa; 467];
        let bad = build_challenge_pkt(0, prime, &[2], b"salt", &valid_b, 1000, &big_cookie);
        assert!(parse_srp_challenge(&bad).is_err());
    }

    #[test]
    fn loopback_mock_rfb_auth_round_trip() -> Result<()> {
        let priv_key = RsaPrivateKey::new(&mut OsRng, 2048)?;
        let spki = priv_key.to_public_key().to_public_key_der()?;
        let expected_user = "alice";
        let expected_pass = b"Correct-Horse!42";
        let salt = b"0123456789abcdef";
        let rounds = 100u64;
        let cookie = b"mock-cookie-data";

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;

        let server = thread::spawn(move || -> Result<[u8; 16]> {
            let (mut s, _) = listener.accept()?;
            s.write_all(RFB_VERSION)?;
            s.flush()?;
            let mut cli_ver = [0u8; 12];
            s.read_exact(&mut cli_ver)?;
            assert_eq!(&cli_ver, RFB_VERSION);

            // Offer security types including 33.
            s.write_all(&[2, 30, SECURITY_TYPE_APPLE_SRP])?;
            s.flush()?;

            // Read 15-byte select + RSA1 key request.
            let mut key_req = [0u8; 15];
            s.read_exact(&mut key_req)?;
            assert_eq!(&key_req, b"\x21\x00\x00\x00\x0a\x01\x00RSA1\x00\x00\x00\x00");

            // Send u32-framed reply: 2 pad bytes + u32 der len + SPKI DER.
            let der_bytes = spki.as_bytes();
            let mut reply = vec![0u8; 2];
            reply.extend_from_slice(&(der_bytes.len() as u32).to_be_bytes());
            reply.extend_from_slice(der_bytes);
            s.write_all(&(reply.len() as u32).to_be_bytes())?;
            s.write_all(&reply)?;
            s.flush()?;

            // Read 650-byte username frame.
            let user_frame = read_u32_framed(&mut s)?;
            assert_eq!(user_frame.len(), USERNAME_FRAME_LEN);
            assert_eq!(&user_frame[..10], b"\x01\x00RSA1\x00\x02\x01\x00");
            let decrypted = priv_key.decrypt(Pkcs1v15Encrypt, &user_frame[10..266])?;
            let block_len = u32::from_be_bytes(decrypted[0..4].try_into().unwrap()) as usize;
            let name_len = u32::from_be_bytes(decrypted[4..8].try_into().unwrap()) as usize;
            assert_eq!(block_len, name_len + 7);
            assert_eq!(&decrypted[8..8 + name_len], expected_user.as_bytes());
            assert_eq!(&decrypted[8 + name_len..8 + name_len + 3], &[0, 0, 0]);

            // Compute server SRP-6a parameters and public key B = (k*v + g^b) mod N.
            let prime = rfc3526_group16_prime();
            let n_int = BigUint::from_bytes_be(prime);
            let g_int = BigUint::from(2u8);
            let mut g_pad = [0u8; 512];
            g_pad[511] = 2;

            let mut dk = [0u8; 128];
            pbkdf2::pbkdf2_hmac::<Sha512>(expected_pass, salt, rounds as u32, &mut dk);
            let inner = sha512_parts(&[b":", &dk]);
            let x_hash = sha512_parts(&[salt, &inner]);
            let x_int = BigUint::from_bytes_be(&x_hash);
            let v_int = g_int.modpow(&x_int, &n_int);

            let k_int = BigUint::from_bytes_be(&sha512_parts(&[prime, &g_pad]));
            let mut b_sec = [0u8; 64];
            OsRng.fill_bytes(&mut b_sec);
            b_sec[0] |= 0x80;
            let b_exp = BigUint::from_bytes_be(&b_sec);
            let server_pub_int = (&k_int * &v_int + g_int.modpow(&b_exp, &n_int)) % &n_int;
            let server_pub = to_be_512(&server_pub_int)?;

            let ch_pkt = build_challenge_pkt(0, prime, &[2], salt, &server_pub, rounds, cookie);
            s.write_all(&(ch_pkt.len() as u32).to_be_bytes())?;
            s.write_all(&ch_pkt)?;
            s.flush()?;

            // Read 1076-byte SRP response.
            let resp_frame = read_u32_framed(&mut s)?;
            assert_eq!(resp_frame.len(), SRP_RESPONSE_FRAME_LEN);
            assert_eq!(&resp_frame[..8], b"\x01\x00RSA1\x00\x02");
            let mut cur = SliceReader::new(&resp_frame[8..]);
            let outer_len = cur.take_u16()? as usize;
            let inner_len = cur.take_u32()? as usize;
            assert_eq!(outer_len, inner_len + 4);
            let mut inner_cur = SliceReader::new(cur.take(inner_len)?);
            let client_pub = inner_cur.take_u16_bytes()?;
            assert_eq!(client_pub.len(), 512);
            let client_m1 = inner_cur.take_u8_bytes()?;
            assert_eq!(client_m1.len(), 64);
            let got_cookie = inner_cur.take_u16_bytes()?;
            assert_eq!(got_cookie, cookie);
            let got_nonce = inner_cur.take_u8_bytes()?;
            assert_eq!(got_nonce.len(), 16);

            // Server verifies M1 independently.
            let a_pub_int = BigUint::from_bytes_be(client_pub);
            let u_int = BigUint::from_bytes_be(&sha512_parts(&[client_pub, &server_pub]));
            let s_srv_int =
                ((&a_pub_int * v_int.modpow(&u_int, &n_int)) % &n_int).modpow(&b_exp, &n_int);
            let s_srv = to_be_512(&s_srv_int)?;
            let k_srv = sha512_parts(&[&s_srv]);

            let h_n = sha512_parts(&[prime]);
            let h_g = sha512_parts(&[&g_pad]);
            let mut group_xor = [0u8; 64];
            for i in 0..64 {
                group_xor[i] = h_n[i] ^ h_g[i];
            }
            let h_empty = sha512_parts(&[b""]);
            let expected_m1 =
                sha512_parts(&[&group_xor, &h_empty, salt, client_pub, &server_pub, &k_srv]);
            assert_eq!(client_m1, expected_m1);

            // Send server reply + SecurityResult = 0.
            s.write_all(&4u32.to_be_bytes())?;
            s.write_all(&[0, 0, 0, 0])?;
            s.write_all(&0u32.to_be_bytes())?;
            s.flush()?;

            let digest = Sha256::digest(k_srv);
            let mut wrap_key = [0u8; 16];
            wrap_key.copy_from_slice(&digest[..16]);
            Ok(wrap_key)
        });

        let mut client_r = TcpStream::connect(addr)?;
        let mut client_w = client_r.try_clone()?;
        hello(&mut client_r, &mut client_w)?;
        let client_wrap_key = login(&mut client_r, &mut client_w, expected_user, expected_pass)?;
        let server_wrap_key = server.join().expect("server thread panicked")?;
        assert_eq!(*client_wrap_key, server_wrap_key);
        Ok(())
    }
}
