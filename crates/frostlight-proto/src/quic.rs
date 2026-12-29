// Optional SSH-bootstrapped QUIC transport for FROST2 sessions.
//
// SSH authenticates the peer, launches the Mac worker and exchanges an
// ephemeral UDP port, a TLS certificate pin and a per-session viewer secret.
// Audio (and small cursors) use unreliable QUIC datagrams;
// video, control/input/ACKs and bulk clipboard transfers use separate
// prioritized QUIC streams. If UDP cannot connect, the session falls back
// transparently to the already-open SSH pipe.
use crate::protocol::wire::{AUDIO, CHUNK, CURSOR, HEADER, Header};
#[cfg(any(target_os = "macos", test))]
use crate::protocol::wire::{CLIP, DRAG, VIDEO};
#[cfg(any(target_os = "linux", test))]
use anyhow::{Context, anyhow, bail};
use anyhow::{Result, ensure};
#[cfg(any(target_os = "linux", test))]
use quinn::{ClientConfig, crypto::rustls::QuicClientConfig};
use quinn::{Endpoint, TransportConfig, congestion::CubicConfig};
#[cfg(any(target_os = "macos", test))]
use quinn::{ServerConfig, crypto::rustls::QuicServerConfig};
use rustls::pki_types::CertificateDer;
#[cfg(any(target_os = "macos", test))]
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
#[cfg(any(target_os = "linux", test))]
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{ServerName, UnixTime},
};
use sha2::{Digest, Sha256};
#[cfg(any(target_os = "macos", test))]
use std::io::{BufRead, BufReader};
#[cfg(any(target_os = "linux", test))]
use std::net::{Ipv4Addr, Ipv6Addr};
use std::{
    io::{self, Read, Write},
    net::{IpAddr, SocketAddr},
    os::unix::net::UnixStream as StdUnixStream,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader as AsyncBufReader},
    net::{UnixStream as TokioUnixStream, unix::OwnedWriteHalf},
    sync::Mutex as AsyncMutex,
};

const MAX_CONTROL_FRAME: usize = 64 * 1024;
#[cfg(target_os = "macos")]
const HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(1500);
#[cfg(any(target_os = "linux", test))]
const CONNECT_TIMEOUT: Duration = Duration::from_millis(800);

// Stream kinds sent as a 1-byte header on host -> viewer uni-streams.
const UNI_VIDEO: u8 = b'V';
const UNI_BULK: u8 = b'B';

// Frame tags on the high-priority control bi-stream.
const TAG_LINE: u8 = b'H';
const TAG_CHUNK: u8 = b'C';
const TAG_CMD: u8 = b'A';

// Frame tags on the low-priority viewer -> host transfer uni-stream.
const TAG_XFER_CHUNK: u8 = b'X';
const TAG_XFER_LINE: u8 = b'L';

#[allow(deprecated)]
fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(64);
    for b in Sha256::digest(bytes) {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn build_runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?)
}

#[cfg(any(target_os = "linux", test))]
fn unspecified_addr(ip: IpAddr) -> SocketAddr {
    match ip {
        IpAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        IpAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    }
}

fn handshake_outcome(line: &[u8]) -> Option<bool> {
    if line.starts_with(b"FROST2 ") {
        Some(true)
    } else if line.starts_with(b"FAIL2 ") || line == b"CHOOSE\n" {
        Some(false)
    } else {
        None
    }
}

async fn write_unix(w: &AsyncMutex<OwnedWriteHalf>, data: &[u8]) -> bool {
    w.lock().await.write_all(data).await.is_ok()
}

async fn forward_frames(
    mut recv: quinn::RecvStream,
    unix_write: Arc<AsyncMutex<OwnedWriteHalf>>,
    allowed: &'static [u8],
) {
    while let Ok(Some((tag, payload))) = read_frame(&mut recv).await {
        if !allowed.contains(&tag) || !write_unix(&unix_write, &payload).await {
            break;
        }
    }
}

fn make_transport() -> Result<Arc<TransportConfig>> {
    let mut transport = TransportConfig::default();
    transport.datagram_receive_buffer_size(Some(512 * 1024));
    transport.datagram_send_buffer_size(512 * 1024);
    transport.max_idle_timeout(Some(Duration::from_secs(15).try_into()?));
    transport.keep_alive_interval(Some(Duration::from_secs(2)));
    transport.receive_window((16 * 1024 * 1024u32).into());
    transport.stream_receive_window((4 * 1024 * 1024u32).into());
    transport.send_window(16 * 1024 * 1024);
    transport.congestion_controller_factory(Arc::new(CubicConfig::default()));
    Ok(Arc::new(transport))
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug)]
struct PinnedCertVerifier {
    expected_sha256: String,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

#[cfg(any(target_os = "linux", test))]
impl ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        if sha256_hex(end_entity.as_ref()) == self.expected_sha256 {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::Other(rustls::OtherError(Arc::new(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "QUIC certificate fingerprint mismatch",
                )))),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

async fn write_frame(w: &mut quinn::SendStream, tag: u8, payload: &[u8]) -> Result<()> {
    let mut header = [0u8; 5];
    header[0] = tag;
    header[1..5].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    w.write_all(&header).await?;
    w.write_all(payload).await?;
    Ok(())
}

async fn read_frame(r: &mut quinn::RecvStream) -> Result<Option<(u8, Vec<u8>)>> {
    let mut header = [0u8; 5];
    match r.read_exact(&mut header).await {
        Ok(()) => {}
        Err(quinn::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let tag = header[0];
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
    ensure!(len <= MAX_CONTROL_FRAME, "QUIC frame too large");
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).await?;
    Ok(Some((tag, buf)))
}

async fn read_frost_chunk<R: tokio::io::AsyncRead + Unpin>(
    r: &mut R,
) -> Result<Option<(Header, Vec<u8>)>> {
    let mut raw = [0u8; HEADER];
    match r.read_exact(&mut raw).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let h = Header::from_bytes(&raw);
    ensure!(
        h.len <= CHUNK && h.offset + h.len <= h.total,
        "Invalid FROST2 chunk"
    );
    let mut buf = vec![0u8; HEADER + h.len];
    buf[..HEADER].copy_from_slice(&raw);
    if h.len > 0 {
        r.read_exact(&mut buf[HEADER..]).await?;
    }
    Ok(Some((h, buf)))
}

#[cfg(target_os = "macos")]
fn ssh_server_ip() -> Option<IpAddr> {
    let raw = std::env::var("SSH_CONNECTION").ok()?;
    let ip = raw.split_ascii_whitespace().nth(2)?;
    ip.parse::<IpAddr>().ok().filter(|a| !a.is_unspecified())
}

#[cfg(any(target_os = "linux", test))]
fn parse_bootstrap(line: &str) -> Option<(SocketAddr, String, [u8; 32])> {
    let rest = line.strip_prefix("QUIC2 ")?.trim_end_matches(['\r', '\n']);
    let mut parts = rest.split(' ');
    let ip: IpAddr = parts.next()?.parse().ok()?;
    let port: u16 = parts.next()?.parse().ok()?;
    let fp = parts.next()?;
    let mut secret = [0; 32];
    hex::decode_to_slice(parts.next()?, &mut secret).ok()?;
    if parts.next().is_some()
        || port == 0
        || ip.is_unspecified()
        || fp.len() != 64
        || !fp.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    Some((SocketAddr::new(ip, port), fp.to_owned(), secret))
}

// Only a viewer that received the SSH bootstrap may reach the worker. Keep
// accepting while other candidates are incomplete, under one global deadline.
#[cfg(any(target_os = "macos", test))]
async fn authenticated_viewer(
    endpoint: &Endpoint,
    secret: [u8; 32],
) -> Option<(quinn::Connection, quinn::SendStream, quinn::RecvStream)> {
    use subtle::ConstantTimeEq;
    let mut pending = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            incoming = endpoint.accept(), if pending.len() < 16 => {
                let incoming = incoming?;
                pending.spawn(async move {
                    let conn = incoming.await.ok()?;
                    let (send, mut recv) = conn.accept_bi().await.ok()?;
                    let mut proof = [0; 32];
                    recv.read_exact(&mut proof).await.ok()?;
                    if !bool::from(secret.ct_eq(&proof)) {
                        conn.close(1u32.into(), b"authentication failed");
                        return None;
                    }
                    Some((conn, send, recv))
                });
            }
            result = pending.join_next(), if !pending.is_empty() => {
                if let Some(Ok(Some(viewer))) = result {
                    return Some(viewer);
                }
            }
        }
    }
}

#[cfg(any(target_os = "macos", test))]
pub enum ServeOutcome {
    Done,
    Fallback(StdUnixStream),
}

/// Mac host side: bootstrap an ephemeral QUIC server over SSH stdout, then
/// bridge the already-open worker `UnixStream` across QUIC streams and
/// unreliable datagrams. Returns `Fallback(socket)` if the client falls back
/// to SSH or fails to connect over UDP within `HANDSHAKE_TIMEOUT`.
#[cfg(target_os = "macos")]
pub fn serve(socket: StdUnixStream) -> Result<ServeOutcome> {
    let Some(bind_ip) = ssh_server_ip() else {
        let mut out = io::stdout().lock();
        writeln!(out, "QUIC_UNAVAILABLE")?;
        out.flush()?;
        return Ok(ServeOutcome::Fallback(socket));
    };
    serve_with_io(
        socket,
        bind_ip,
        io::stdin(),
        io::stdout(),
        HANDSHAKE_TIMEOUT,
    )
}

#[cfg(any(target_os = "macos", test))]
fn serve_with_io<R, W>(
    socket: StdUnixStream,
    advertised_ip: IpAddr,
    mut ctrl_in: R,
    mut ctrl_out: W,
    timeout: Duration,
) -> Result<ServeOutcome>
where
    R: Read + Send + 'static,
    W: Write,
{
    let certified = rcgen::generate_simple_self_signed(vec!["frostlight.local".into()])?;
    let cert_der: CertificateDer<'static> = certified.cert.der().clone();
    let fingerprint = sha256_hex(cert_der.as_ref());
    let key_der =
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(certified.key_pair.serialize_der()));
    let provider = crypto_provider();
    let mut secret = [0; 32];
    provider.secure_random.fill(&mut secret)
        .map_err(|_| anyhow::anyhow!("QUIC random generation failed"))?;
    let tls_server = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)?;
    let mut server_config =
        ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls_server)?));
    server_config.transport_config(make_transport()?);

    let rt = build_runtime()?;
    let endpoint = rt.block_on(async {
        Endpoint::server(server_config, SocketAddr::new(advertised_ip, 0))
    })?;
    let port = endpoint.local_addr()?.port();

    writeln!(
        ctrl_out,
        "QUIC2 {advertised_ip} {port} {fingerprint} {}",
        hex::encode(secret)
    )?;
    ctrl_out.flush()?;

    // Watch SSH stdin for FALLBACK or early disconnect.
    let (ssh_tx, mut ssh_rx) = tokio::sync::mpsc::unbounded_channel::<bool>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(&mut ctrl_in);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    let _ = ssh_tx.send(false);
                    return;
                }
                Ok(_) => {
                    if line.trim_end_matches(['\r', '\n']) == "FALLBACK" {
                        let _ = ssh_tx.send(true);
                        return;
                    }
                }
            }
        }
    });

    let viewer = rt.block_on(async {
        let auth = authenticated_viewer(&endpoint, secret);
        tokio::select! {
            viewer = tokio::time::timeout(timeout, auth) => viewer.ok().flatten(),
            _ = ssh_rx.recv() => None,
        }
    });

    let Some((conn, mut ctrl_send, ctrl_recv)) = viewer else {
        drop(endpoint);
        return Ok(ServeOutcome::Fallback(socket));
    };

    socket.set_nonblocking(true)?;
    let result = rt.block_on(async move {
        let unix = TokioUnixStream::from_std(socket)?;
        let (unix_read, unix_write) = unix.into_split();
        let unix_write = Arc::new(AsyncMutex::new(unix_write));

        let _ = ctrl_send.set_priority(10);

        let mut video_send = conn.open_uni().await?;
        let _ = video_send.set_priority(0);
        video_send.write_all(&[UNI_VIDEO]).await?;

        let mut bulk_send = conn.open_uni().await?;
        let _ = bulk_send.set_priority(-10);
        bulk_send.write_all(&[UNI_BULK]).await?;

        // Reverse high-priority control commands (I, A, PING).
        let ctrl_rx_task = tokio::spawn(forward_frames(
            ctrl_recv,
            unix_write.clone(),
            &[TAG_CMD],
        ));

        // Reverse low-priority transfer uni-stream (X + raw bytes, COMMIT, CANCEL).
        let conn_xfer = conn.clone();
        let uw_xfer = unix_write.clone();
        let xfer_rx_task = tokio::spawn(async move {
            while let Ok(stream) = conn_xfer.accept_uni().await {
                tokio::spawn(forward_frames(
                    stream,
                    uw_xfer.clone(),
                    &[TAG_XFER_LINE, TAG_XFER_CHUNK],
                ));
            }
        });

        // If the bootstrapping SSH channel closes, tear down the QUIC session.
        let conn_ssh = conn.clone();
        let ssh_watch = tokio::spawn(async move {
            while let Some(fallback) = ssh_rx.recv().await {
                if !fallback {
                    conn_ssh.close(0u32.into(), b"ssh closed");
                    break;
                }
            }
        });

        // If the QUIC peer disconnects, shut down the host worker's input so it exits cleanly.
        let conn_close = conn.clone();
        let uw_close = unix_write.clone();
        let close_watch = tokio::spawn(async move {
            conn_close.closed().await;
            let _ = uw_close.lock().await.shutdown().await;
        });

        // Forward pre-stream handshake lines, then FROST2 binary chunks.
        let mut reader = AsyncBufReader::new(unix_read);
        let mut started = false;
        loop {
            let mut line = String::new();
            let n = tokio::select! {
                res = reader.read_line(&mut line) => res?,
                _ = conn.closed() => 0,
            };
            if n == 0 || write_frame(&mut ctrl_send, TAG_LINE, line.as_bytes()).await.is_err() {
                break;
            }
            if let Some(ok) = handshake_outcome(line.as_bytes()) {
                started = ok;
                break;
            }
        }

        if started {
            loop {
                let chunk_opt = tokio::select! {
                    res = read_frost_chunk(&mut reader) => res.ok().flatten(),
                    _ = conn.closed() => None,
                };
                let Some((h, chunk)) = chunk_opt else {
                    break;
                };
                let use_datagram = h.kind == AUDIO
                    || (h.kind == CURSOR && h.offset == 0 && h.total == chunk.len() - HEADER);
                let ok = match h.kind {
                    VIDEO => video_send.write_all(&chunk).await.is_ok(),
                    CLIP | DRAG => bulk_send.write_all(&chunk).await.is_ok(),
                    _ if use_datagram && chunk.len() <= conn.max_datagram_size().unwrap_or(0) => {
                        conn.send_datagram(chunk.into()).is_ok()
                    }
                    _ => write_frame(&mut ctrl_send, TAG_CHUNK, &chunk).await.is_ok(),
                };
                if !ok {
                    break;
                }
            }
        }

        let _ = video_send.finish();
        let _ = bulk_send.finish();
        let _ = ctrl_send.finish();
        let _ = tokio::time::timeout(Duration::from_secs(1), ctrl_send.stopped()).await;
        ctrl_rx_task.abort();
        xfer_rx_task.abort();
        ssh_watch.abort();
        close_watch.abort();
        let _ = unix_write.lock().await.shutdown().await;
        conn.close(0u32.into(), b"done");
        drop(endpoint);
        Ok::<(), anyhow::Error>(())
    });

    let _ = result;
    Ok(ServeOutcome::Done)
}

#[cfg(any(target_os = "linux", test))]
pub enum ConnectOutcome {
    /// Connected over QUIC; read/write FROST2 on the returned local socketpair.
    Quic(StdUnixStream),
    /// QUIC bootstrap failed or timed out; continue over SSH on the returned socket.
    Fallback(StdUnixStream),
    /// Host replied with a non-QUIC line (e.g. `FAIL2 ...` or legacy host error).
    NonQuic(String, StdUnixStream),
}

#[cfg(any(target_os = "linux", test))]
fn read_line_unbuffered(sock: &mut StdUnixStream) -> io::Result<String> {
    let mut bytes = Vec::with_capacity(128);
    let mut b = [0u8; 1];
    while bytes.len() < 16384 {
        match sock.read(&mut b)? {
            0 => break,
            _ => {
                bytes.push(b[0]);
                if b[0] == b'\n' {
                    break;
                }
            }
        }
    }
    String::from_utf8(bytes).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF8"))
}

/// Linux viewer side: read the `QUIC2` bootstrap line from `ssh_sock`, connect
/// directly over QUIC with exact SHA-256 certificate pinning, and return a
/// local `UnixStream` speaking standard FROST2 to `view()`.
#[cfg(any(target_os = "linux", test))]
pub fn connect(mut ssh_sock: StdUnixStream) -> Result<ConnectOutcome> {
    let prev_timeout = ssh_sock.read_timeout().ok().flatten();
    let _ = ssh_sock.set_read_timeout(Some(Duration::from_secs(10)));
    let line = read_line_unbuffered(&mut ssh_sock)?;
    let _ = ssh_sock.set_read_timeout(prev_timeout);

    if line.trim_end_matches(['\r', '\n']) == "QUIC_UNAVAILABLE" {
        return Ok(ConnectOutcome::Fallback(ssh_sock));
    }
    let Some((addr, fingerprint, secret)) = parse_bootstrap(&line) else {
        return Ok(ConnectOutcome::NonQuic(line, ssh_sock));
    };

    let rt = build_runtime()?;

    let connect_res: Result<(Endpoint, quinn::Connection)> = rt.block_on(async {
        let provider = crypto_provider();
        let verifier = Arc::new(PinnedCertVerifier {
            expected_sha256: fingerprint,
            provider: provider.clone(),
        });
        let tls_client = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        let mut client_config =
            ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls_client)?));
        client_config.transport_config(make_transport()?);

        let mut endpoint = Endpoint::client(unspecified_addr(addr.ip()))?;
        endpoint.set_default_client_config(client_config);

        let conn =
            tokio::time::timeout(CONNECT_TIMEOUT, endpoint.connect(addr, "frostlight.local")?)
                .await
                .context("QUIC connect timed out")?
                .context("QUIC connect failed")?;
        Ok((endpoint, conn))
    });

    let (endpoint, conn) = match connect_res {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("QUIC unavailable ({e}), falling back to SSH");
            let _ = ssh_sock.write_all(b"FALLBACK\n");
            let _ = ssh_sock.flush();
            return Ok(ConnectOutcome::Fallback(ssh_sock));
        }
    };

    let (viewer_sock, bridge_sock) = StdUnixStream::pair()?;
    bridge_sock.set_nonblocking(true)?;

    std::thread::Builder::new()
        .name("quic-client".into())
        .spawn(move || {
            let _keep_ssh_alive = ssh_sock;
            let _ = rt.block_on(run_client_bridge(endpoint, conn, bridge_sock, secret));
        })?;

    Ok(ConnectOutcome::Quic(viewer_sock))
}

#[cfg(any(target_os = "linux", test))]
async fn run_client_bridge(
    endpoint: Endpoint,
    conn: quinn::Connection,
    bridge_sock: StdUnixStream,
    secret: [u8; 32],
) -> Result<()> {
    let unix = TokioUnixStream::from_std(bridge_sock)?;
    let (unix_read, unix_write) = unix.into_split();
    let unix_write = Arc::new(AsyncMutex::new(unix_write));

    let (mut ctrl_send, mut ctrl_recv) = conn.open_bi().await?;
    let _ = ctrl_send.set_priority(10);
    // Send the SSH secret only after the pinned TLS handshake has succeeded.
    ctrl_send.write_all(&secret).await?;

    let mut xfer_send = conn.open_uni().await?;
    let _ = xfer_send.set_priority(-10);

    // Wait for pre-stream handshake lines on the control stream before starting
    // concurrent video/audio/bulk forwarding so FROST2 always arrives first.
    let mut started = false;
    while let Ok(Some((tag, payload))) = read_frame(&mut ctrl_recv).await {
        if tag != TAG_LINE {
            bail!("unexpected pre-stream QUIC control frame");
        }
        unix_write.lock().await.write_all(&payload).await?;
        if let Some(ok) = handshake_outcome(&payload) {
            started = ok;
            break;
        }
    }

    if !started {
        let _ = unix_write.lock().await.shutdown().await;
        conn.close(0u32.into(), b"handshake done");
        endpoint.wait_idle().await;
        return Ok(());
    }

    // Forward ongoing control stream chunks (PNG2, NAK2, ERR2, END2, large CUR2).
    let ctrl_rx_task = tokio::spawn(forward_frames(
        ctrl_recv,
        unix_write.clone(),
        &[TAG_CHUNK],
    ));

    // Forward host -> viewer uni-streams (video and bulk clipboard/drag).
    let conn_uni = conn.clone();
    let uw_uni = unix_write.clone();
    let uni_rx_task = tokio::spawn(async move {
        while let Ok(mut stream) = conn_uni.accept_uni().await {
            let uw = uw_uni.clone();
            tokio::spawn(async move {
                let mut kind_byte = [0u8; 1];
                if stream.read_exact(&mut kind_byte).await.is_err()
                    || !matches!(kind_byte[0], UNI_VIDEO | UNI_BULK)
                {
                    return;
                }
                while let Ok(Some((_h, chunk))) = read_frost_chunk(&mut stream).await {
                    if !write_unix(&uw, &chunk).await {
                        break;
                    }
                }
            });
        }
    });

    // Forward unreliable QUIC datagrams (AUD2 audio and small CUR2 cursors).
    // Rewrite AUD2 IDs monotonically when datagrams are lost so the viewer's
    // strict audio sequence check accepts natural UDP drops cleanly.
    let conn_dg = conn.clone();
    let uw_dg = unix_write.clone();
    let dg_rx_task = tokio::spawn(async move {
        let mut last_seen_audio: u64 = 0;
        let mut delivered_audio: u64 = 0;
        while let Ok(dg) = conn_dg.read_datagram().await {
            let Ok(raw): std::result::Result<&[u8; HEADER], _> =
                dg.get(..HEADER).unwrap_or(&[]).try_into()
            else {
                continue;
            };
            let h = Header::from_bytes(raw);
            if dg.len() != HEADER + h.len {
                continue;
            }
            let ok = if h.kind == AUDIO {
                if h.id <= last_seen_audio {
                    continue; // drop late/reordered audio datagram
                }
                last_seen_audio = h.id;
                delivered_audio += 1;
                let mut chunk = dg.to_vec();
                chunk[8..16].copy_from_slice(&delivered_audio.to_be_bytes());
                write_unix(&uw_dg, &chunk).await
            } else if h.kind == CURSOR {
                write_unix(&uw_dg, &dg).await
            } else {
                continue;
            };
            if !ok {
                break;
            }
        }
    });

    // Read viewer -> host commands from local UnixStream and route:
    // - X <id> <total> <offset> <len>\n + <len> bytes, COMMIT, CANCEL -> low-priority transfer stream
    // - I, A, PING -> high-priority control stream
    let mut reader = AsyncBufReader::new(unix_read);
    loop {
        let mut line = String::new();
        let n = tokio::select! {
            res = reader.read_line(&mut line) => res?,
            _ = conn.closed() => 0,
        };
        if n == 0 {
            break;
        }
        let ok = if let Some(rest) = line.strip_prefix("X ") {
            let len: usize = rest
                .split_ascii_whitespace()
                .nth(3)
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| anyhow!("Invalid X chunk header"))?;
            ensure!(len <= CHUNK, "Oversized X chunk");
            let mut payload = Vec::with_capacity(line.len() + len);
            payload.extend_from_slice(line.as_bytes());
            let start = payload.len();
            payload.resize(start + len, 0);
            reader.read_exact(&mut payload[start..]).await?;
            write_frame(&mut xfer_send, TAG_XFER_CHUNK, &payload)
                .await
                .is_ok()
        } else if line.starts_with("COMMIT ") || line.starts_with("CANCEL ") {
            write_frame(&mut xfer_send, TAG_XFER_LINE, line.as_bytes())
                .await
                .is_ok()
        } else {
            write_frame(&mut ctrl_send, TAG_CMD, line.as_bytes())
                .await
                .is_ok()
        };
        if !ok {
            break;
        }
    }

    let _ = xfer_send.finish();
    let _ = ctrl_send.finish();
    ctrl_rx_task.abort();
    uni_rx_task.abort();
    dg_rx_task.abort();
    let _ = unix_write.lock().await.shutdown().await;
    conn.close(0u32.into(), b"viewer closed");
    drop(endpoint);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::wire::{Header, PONG};
    use std::net::Shutdown;

    #[test]
    fn parse_bootstrap_validation() {
        let fp = "a".repeat(64);
        let line = format!("QUIC2 127.0.0.1 45678 {fp} {fp}\n");
        let (addr, parsed_fp, secret) = parse_bootstrap(&line).unwrap();
        assert_eq!(
            addr,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 45678)
        );
        assert_eq!(parsed_fp, fp);
        assert_eq!(secret, [0xaa; 32]);
        assert!(parse_bootstrap(&format!("QUIC1 127.0.0.1 45678 {fp}\n")).is_none());
        assert!(parse_bootstrap(&format!("QUIC2 127.0.0.1 45678 {fp}\n")).is_none());
        for bad in ["ab", &"z".repeat(64), &"a".repeat(66), &format!("{fp} extra")] {
            assert!(parse_bootstrap(&format!("QUIC2 127.0.0.1 45678 {fp} {bad}\n")).is_none());
        }
        assert!(parse_bootstrap(&format!("QUIC2 0.0.0.0 45678 {fp} {fp}\n")).is_none());
        assert!(parse_bootstrap("FAIL2 locked Wake and unlock the Mac\n").is_none());
        assert!(parse_bootstrap(&format!("QUIC2 127.0.0.1 0 {fp} {fp}\n")).is_none());
    }

    #[test]
    fn wrong_secret_cannot_read_worker_or_claim_session() -> Result<()> {
        let (mut worker, bridge) = StdUnixStream::pair()?;
        let (ssh, mut client) = StdUnixStream::pair()?;
        let output = ssh.try_clone()?;
        let server = std::thread::spawn(move || {
            serve_with_io(bridge, Ipv4Addr::LOCALHOST.into(), ssh, output, Duration::from_secs(5))
        });
        let bootstrap = read_line_unbuffered(&mut client)?;
        let (addr, pin, mut wrong) = parse_bootstrap(&bootstrap).unwrap();
        wrong[31] ^= 1;
        const GREETING: &[u8] = b"FROST2 1280 800 1 640 400 0\n";
        worker.write_all(GREETING)?;

        // Give both local clients the correct server pin, but only one the SSH secret.
        let connect_with = |line: &str| -> Result<StdUnixStream> {
            let (mut out, input) = StdUnixStream::pair()?;
            out.write_all(line.as_bytes())?;
            let ConnectOutcome::Quic(sock) = connect(input)? else {
                bail!("expected a pinned TLS connection");
            };
            sock.set_read_timeout(Some(Duration::from_secs(2)))?;
            Ok(sock)
        };
        let mut rejected = connect_with(&format!(
            "QUIC2 {} {} {pin} {}\n", addr.ip(), addr.port(), hex::encode(wrong)
        ))?;
        assert_eq!(rejected.read(&mut [0; 1])?, 0);
        let mut accepted = connect_with(&bootstrap)?;
        let mut received = [0; GREETING.len()];
        accepted.read_exact(&mut received)?;
        assert_eq!(&received, GREETING);
        drop(accepted);
        drop(worker);
        drop(client);
        assert!(matches!(server.join().unwrap()?, ServeOutcome::Done));
        Ok(())
    }

    #[test]
    fn loopback_round_trip_streams_and_datagrams() -> Result<()> {
        let (host_worker, host_bridge) = StdUnixStream::pair()?;
        let (ssh_host, ssh_client) = StdUnixStream::pair()?;
        let ssh_host_out = ssh_host.try_clone()?;

        let server_thread = std::thread::spawn(move || {
            serve_with_io(
                host_bridge,
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                ssh_host,
                ssh_host_out,
                Duration::from_secs(5),
            )
        });

        let viewer = match connect(ssh_client)? {
            ConnectOutcome::Quic(s) => s,
            _ => bail!("expected QUIC connection"),
        };

        // Host worker sends greeting + video + audio datagrams (with a gap to test monotonic ID rewrite) + pong.
        let mut hw = host_worker.try_clone()?;
        let host_send = std::thread::spawn(move || -> Result<()> {
            hw.write_all(b"FROST2 1280 800 1 640 400 0\n")?;
            let vid = vec![0x55u8; CHUNK + 17];
            for (offset, part) in [(0, &vid[..CHUNK]), (CHUNK, &vid[CHUNK..])] {
                let h = Header {
                    kind: VIDEO,
                    id: 1,
                    total: vid.len(),
                    offset,
                    len: part.len(),
                    ..Default::default()
                };
                hw.write_all(&h.bytes())?;
                hw.write_all(part)?;
            }
            for id in [1u64, 2, 4] {
                let payload = vec![id as u8; 120];
                let h = Header {
                    kind: AUDIO,
                    id,
                    total: payload.len(),
                    offset: 0,
                    len: payload.len(),
                    ..Default::default()
                };
                hw.write_all(&h.bytes())?;
                hw.write_all(&payload)?;
            }
            let pong = Header {
                kind: PONG,
                id: 1,
                ..Default::default()
            };
            hw.write_all(&pong.bytes())?;
            hw.flush()?;
            Ok(())
        });

        // Viewer reads greeting + chunks (in any cross-stream order) and sends reverse commands + paste.
        let mut v_write = viewer.try_clone()?;
        let mut v_read = BufReader::new(viewer);
        let mut greeting = String::new();
        v_read.read_line(&mut greeting)?;
        assert_eq!(greeting, "FROST2 1280 800 1 640 400 0\n");

        v_write.write_all(b"PING 1\nA 1 4200\nX 1 3 0 3\nabcCOMMIT 1 1\n")?;
        v_write.flush()?;

        let mut vid_bytes = 0usize;
        let mut audio_ids = Vec::new();
        let mut got_pong = false;
        while vid_bytes < CHUNK + 17 || audio_ids.len() < 3 || !got_pong {
            let mut hb = [0u8; HEADER];
            v_read.read_exact(&mut hb)?;
            let h = Header::from_bytes(&hb);
            let mut body = vec![0u8; h.len];
            v_read.read_exact(&mut body)?;
            match h.kind {
                VIDEO => vid_bytes += h.len,
                AUDIO => audio_ids.push(h.id),
                PONG => got_pong = true,
                _ => {}
            }
        }
        assert_eq!(vid_bytes, CHUNK + 17);
        assert_eq!(audio_ids, vec![1, 2, 3]); // gap (1,2,4) rewritten monotonically to (1,2,3)!

        // Verify host worker received all reverse commands cleanly without splicing
        // before shutting down the client side of the QUIC bridge.
        host_send.join().unwrap()?;
        let mut hr = BufReader::new(host_worker);
        let mut seen_ping = false;
        let mut seen_ack = false;
        let mut seen_x = false;
        let mut seen_commit = false;
        let mut line = String::new();
        while !(seen_ping && seen_ack && seen_x && seen_commit) {
            line.clear();
            let n = hr.read_line(&mut line)?;
            ensure!(n > 0, "host_worker closed before all reverse commands arrived");
            if line == "PING 1\n" {
                seen_ping = true;
            } else if line == "A 1 4200\n" {
                seen_ack = true;
            } else if line == "X 1 3 0 3\n" {
                let mut data = [0u8; 3];
                hr.read_exact(&mut data)?;
                assert_eq!(&data, b"abc");
                seen_x = true;
            } else if line == "COMMIT 1 1\n" {
                assert!(seen_x, "COMMIT arrived before X chunk");
                seen_commit = true;
            }
        }
        let _ = v_write.shutdown(Shutdown::Both);
        drop(v_read);
        drop(hr);

        assert!(matches!(server_thread.join().unwrap()?, ServeOutcome::Done));
        Ok(())
    }

    #[test]
    fn non_quic_and_unavailable_outcomes() -> Result<()> {
        let (mut host, client) = StdUnixStream::pair()?;
        host.write_all(b"QUIC_UNAVAILABLE\n")?;
        drop(host);
        match connect(client)? {
            ConnectOutcome::Fallback(mut sock) => {
                let mut rest = Vec::new();
                sock.read_to_end(&mut rest)?;
                assert!(rest.is_empty());
            }
            _ => bail!("expected Fallback"),
        }

        let (mut host, client) = StdUnixStream::pair()?;
        host.write_all(b"FAIL2 locked Wake and unlock the Mac\n")?;
        drop(host);
        match connect(client)? {
            ConnectOutcome::NonQuic(line, mut sock) => {
                assert_eq!(line, "FAIL2 locked Wake and unlock the Mac\n");
                let mut rest = Vec::new();
                sock.read_to_end(&mut rest)?;
                assert!(rest.is_empty());
            }
            _ => bail!("expected NonQuic"),
        }
        Ok(())
    }

    #[test]
    fn fallback_when_udp_unreachable() -> Result<()> {
        let (_host_worker, host_bridge) = StdUnixStream::pair()?;
        let (ssh_host, mut ssh_client) = StdUnixStream::pair()?;
        let ssh_host_out = ssh_host.try_clone()?;

        let server_thread = std::thread::spawn(move || {
            serve_with_io(
                host_bridge,
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                ssh_host,
                ssh_host_out,
                Duration::from_secs(5),
            )
        });

        let line = read_line_unbuffered(&mut ssh_client)?;
        assert!(parse_bootstrap(&line).is_some());
        ssh_client.write_all(b"FALLBACK\n")?;
        ssh_client.flush()?;

        match server_thread.join().unwrap()? {
            ServeOutcome::Fallback(sock) => {
                assert!(sock.peer_addr().is_ok());
            }
            ServeOutcome::Done => bail!("expected Fallback"),
        }
        Ok(())
    }
}
