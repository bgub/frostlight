#![cfg_attr(all(target_os = "macos", feature = "mac-client"), allow(dead_code))]
// Optional SSH-bootstrapped QUIC transport for FROST2 sessions.
//
// SSH authenticates the peer, launches the Mac worker and exchanges an
// ephemeral UDP port plus the SHA-256 fingerprint of an in-memory TLS 1.3
// certificate. Audio (and small cursors) use unreliable QUIC datagrams;
// video, control/input/ACKs and bulk clipboard transfers use separate
// prioritized QUIC streams. If UDP cannot connect, the session falls back
// transparently to the already-open SSH pipe.
use crate::protocol::wire::{AUDIO, CHUNK, CURSOR, HEADER};
#[cfg(any(target_os = "macos", test))]
use crate::protocol::wire::{CLIP, DRAG, VIDEO};
#[cfg(any(target_os = "linux", feature = "mac-client", test))]
use anyhow::{Context, anyhow, bail};
use anyhow::{Result, ensure};
#[cfg(any(target_os = "linux", feature = "mac-client", test))]
use quinn::{ClientConfig, crypto::rustls::QuicClientConfig};
use quinn::{Endpoint, TransportConfig, congestion::CubicConfig};
#[cfg(any(target_os = "macos", test))]
use quinn::{ServerConfig, crypto::rustls::QuicServerConfig};
#[cfg(all(target_os = "macos", not(feature = "mac-client"), not(test)))]
use rustls::pki_types::CertificateDer;
#[cfg(any(target_os = "macos", test))]
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
#[cfg(any(target_os = "linux", feature = "mac-client", test))]
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use sha2::{Digest, Sha256};
#[cfg(any(target_os = "macos", test))]
use std::io::{BufRead, BufReader};
use std::{
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::unix::net::UnixStream as StdUnixStream,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader as AsyncBufReader},
    net::UnixStream as TokioUnixStream,
    sync::Mutex as AsyncMutex,
};

const MAX_CONTROL_FRAME: usize = 64 * 1024;
#[cfg(target_os = "macos")]
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(any(target_os = "linux", feature = "mac-client", test))]
const CONNECT_TIMEOUT: Duration = Duration::from_millis(2500);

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

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex_encode(&h.finalize())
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

#[cfg(any(target_os = "linux", feature = "mac-client", test))]
#[derive(Debug)]
struct PinnedCertVerifier {
    expected_sha256: String,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

#[cfg(any(target_os = "linux", feature = "mac-client", test))]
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
) -> Result<Option<([u8; 4], usize, usize, Vec<u8>)>> {
    let mut h = [0u8; HEADER];
    match r.read_exact(&mut h).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let kind: [u8; 4] = h[0..4].try_into().unwrap();
    let len = u32::from_be_bytes(h[4..8].try_into().unwrap()) as usize;
    let total = u32::from_be_bytes(h[32..36].try_into().unwrap()) as usize;
    let offset = u32::from_be_bytes(h[36..40].try_into().unwrap()) as usize;
    ensure!(
        len <= CHUNK && offset + len <= total,
        "Invalid FROST2 chunk"
    );
    let mut buf = vec![0u8; HEADER + len];
    buf[..HEADER].copy_from_slice(&h);
    if len > 0 {
        r.read_exact(&mut buf[HEADER..]).await?;
    }
    Ok(Some((kind, offset, total, buf)))
}

#[cfg(target_os = "macos")]
fn ssh_server_ip() -> Option<IpAddr> {
    let raw = std::env::var("SSH_CONNECTION").ok()?;
    let ip = raw.split_ascii_whitespace().nth(2)?;
    ip.parse::<IpAddr>().ok().filter(|a| !a.is_unspecified())
}

#[cfg(any(target_os = "linux", feature = "mac-client", test))]
fn parse_bootstrap(line: &str) -> Option<(SocketAddr, String)> {
    let rest = line.strip_prefix("QUIC1 ")?.trim_end_matches(['\r', '\n']);
    let mut parts = rest.split(' ');
    let ip: IpAddr = parts.next()?.parse().ok()?;
    let port: u16 = parts.next()?.parse().ok()?;
    let fp = parts.next()?;
    if parts.next().is_some()
        || port == 0
        || ip.is_unspecified()
        || fp.len() != 64
        || !fp.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    Some((SocketAddr::new(ip, port), fp.to_owned()))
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
    let tls_server = rustls::ServerConfig::builder_with_provider(crypto_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)?;
    let mut server_config =
        ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls_server)?));
    server_config.transport_config(make_transport()?);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;

    let bind_addr: SocketAddr = match advertised_ip {
        IpAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        IpAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    let endpoint = rt.block_on(async { Endpoint::server(server_config, bind_addr) })?;
    let port = endpoint.local_addr()?.port();

    writeln!(ctrl_out, "QUIC1 {advertised_ip} {port} {fingerprint}")?;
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

    let conn = rt.block_on(async {
        tokio::select! {
            incoming = tokio::time::timeout(timeout, endpoint.accept()) => {
                match incoming {
                    Ok(Some(inc)) => inc.await.ok(),
                    _ => None,
                }
            }
            msg = ssh_rx.recv() => {
                match msg {
                    Some(true) => None, // explicit FALLBACK
                    _ => None,
                }
            }
        }
    });

    let Some(conn) = conn else {
        drop(endpoint);
        return Ok(ServeOutcome::Fallback(socket));
    };

    socket.set_nonblocking(true)?;
    let result = rt.block_on(async move {
        let unix = TokioUnixStream::from_std(socket)?;
        let (unix_read, unix_write) = unix.into_split();
        let unix_write = Arc::new(AsyncMutex::new(unix_write));

        let (ctrl_send, mut ctrl_recv) = conn.accept_bi().await?;
        let mut hello = [0u8; 1];
        ctrl_recv.read_exact(&mut hello).await?;
        ensure!(hello == *b"Q", "Unexpected QUIC control handshake");
        let _ = ctrl_send.set_priority(10);
        let ctrl_send = Arc::new(AsyncMutex::new(ctrl_send));

        let mut video_send = conn.open_uni().await?;
        let _ = video_send.set_priority(0);
        video_send.write_all(&[UNI_VIDEO]).await?;

        let mut bulk_send = conn.open_uni().await?;
        let _ = bulk_send.set_priority(-10);
        bulk_send.write_all(&[UNI_BULK]).await?;

        // Reverse high-priority control commands (I, A, PING).
        let uw_ctrl = unix_write.clone();
        let ctrl_rx_task = tokio::spawn(async move {
            while let Ok(Some((tag, payload))) = read_frame(&mut ctrl_recv).await {
                if tag != TAG_CMD {
                    break;
                }
                let mut w = uw_ctrl.lock().await;
                if w.write_all(&payload).await.is_err() {
                    break;
                }
            }
        });

        // Reverse low-priority transfer uni-stream (X + raw bytes, COMMIT, CANCEL).
        let conn_xfer = conn.clone();
        let uw_xfer = unix_write.clone();
        let xfer_rx_task = tokio::spawn(async move {
            while let Ok(mut stream) = conn_xfer.accept_uni().await {
                let uw = uw_xfer.clone();
                tokio::spawn(async move {
                    while let Ok(Some((tag, payload))) = read_frame(&mut stream).await {
                        match tag {
                            TAG_XFER_LINE | TAG_XFER_CHUNK => {
                                let mut w = uw.lock().await;
                                if w.write_all(&payload).await.is_err() {
                                    break;
                                }
                            }
                            _ => break,
                        }
                    }
                });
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
            let mut w = uw_close.lock().await;
            let _ = w.shutdown().await;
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
            if n == 0 {
                break;
            }
            {
                let mut guard = ctrl_send.lock().await;
                if write_frame(&mut guard, TAG_LINE, line.as_bytes())
                    .await
                    .is_err()
                {
                    break;
                }
            }
            if line.starts_with("FROST2 ") {
                started = true;
                break;
            }
            if line.starts_with("FAIL2 ") || line == "CHOOSE\n" {
                break;
            }
        }

        if started {
            loop {
                let chunk_opt = tokio::select! {
                    res = read_frost_chunk(&mut reader) => res.ok().flatten(),
                    _ = conn.closed() => None,
                };
                let Some((kind, offset, total, chunk)) = chunk_opt else {
                    break;
                };
                match kind {
                    VIDEO => {
                        if video_send.write_all(&chunk).await.is_err() {
                            break;
                        }
                    }
                    AUDIO => {
                        let max_dg = conn.max_datagram_size().unwrap_or(0);
                        if chunk.len() <= max_dg {
                            if conn.send_datagram(chunk.into()).is_err() {
                                break;
                            }
                        } else {
                            let mut guard = ctrl_send.lock().await;
                            if write_frame(&mut guard, TAG_CHUNK, &chunk).await.is_err() {
                                break;
                            }
                        }
                    }
                    CURSOR if offset == 0 && total == chunk.len() - HEADER => {
                        let max_dg = conn.max_datagram_size().unwrap_or(0);
                        if chunk.len() <= max_dg {
                            if conn.send_datagram(chunk.into()).is_err() {
                                break;
                            }
                        } else {
                            let mut guard = ctrl_send.lock().await;
                            if write_frame(&mut guard, TAG_CHUNK, &chunk).await.is_err() {
                                break;
                            }
                        }
                    }
                    CLIP | DRAG => {
                        if bulk_send.write_all(&chunk).await.is_err() {
                            break;
                        }
                    }
                    _ => {
                        let mut guard = ctrl_send.lock().await;
                        if write_frame(&mut guard, TAG_CHUNK, &chunk).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }

        let _ = video_send.finish();
        let _ = bulk_send.finish();
        {
            let mut guard = ctrl_send.lock().await;
            let _ = guard.finish();
        }
        ctrl_rx_task.abort();
        xfer_rx_task.abort();
        ssh_watch.abort();
        close_watch.abort();
        {
            let mut w = unix_write.lock().await;
            let _ = w.shutdown().await;
        }
        conn.close(0u32.into(), b"done");
        drop(endpoint);
        Ok::<(), anyhow::Error>(())
    });

    let _ = result;
    Ok(ServeOutcome::Done)
}

#[cfg(any(target_os = "linux", feature = "mac-client", test))]
pub enum ConnectOutcome {
    /// Connected over QUIC; read/write FROST2 on the returned local socketpair.
    Quic(StdUnixStream),
    /// QUIC bootstrap failed or timed out; continue over SSH on the returned socket.
    Fallback(StdUnixStream),
    /// Host replied with a non-QUIC line (e.g. `FAIL2 ...` or legacy host error).
    NonQuic(String, StdUnixStream),
}

#[cfg(any(target_os = "linux", feature = "mac-client", test))]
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

/// Linux viewer side: read the `QUIC1` bootstrap line from `ssh_sock`, connect
/// directly over QUIC with exact SHA-256 certificate pinning, and return a
/// local `UnixStream` speaking standard FROST2 to `view()`.
#[cfg(any(target_os = "linux", feature = "mac-client", test))]
pub fn connect(mut ssh_sock: StdUnixStream) -> Result<ConnectOutcome> {
    let prev_timeout = ssh_sock.read_timeout().ok().flatten();
    let _ = ssh_sock.set_read_timeout(Some(Duration::from_secs(10)));
    let line = read_line_unbuffered(&mut ssh_sock)?;
    let _ = ssh_sock.set_read_timeout(prev_timeout);

    if line.trim_end_matches(['\r', '\n']) == "QUIC_UNAVAILABLE" {
        return Ok(ConnectOutcome::Fallback(ssh_sock));
    }
    let Some((addr, fingerprint)) = parse_bootstrap(&line) else {
        return Ok(ConnectOutcome::NonQuic(line, ssh_sock));
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;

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

        let bind_addr: SocketAddr = match addr {
            SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
            SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
        };
        let mut endpoint = Endpoint::client(bind_addr)?;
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
            let _ = rt.block_on(run_client_bridge(endpoint, conn, bridge_sock));
        })?;

    Ok(ConnectOutcome::Quic(viewer_sock))
}

#[cfg(any(target_os = "linux", feature = "mac-client", test))]
async fn run_client_bridge(
    endpoint: Endpoint,
    conn: quinn::Connection,
    bridge_sock: StdUnixStream,
) -> Result<()> {
    let unix = TokioUnixStream::from_std(bridge_sock)?;
    let (unix_read, unix_write) = unix.into_split();
    let unix_write = Arc::new(AsyncMutex::new(unix_write));

    let (mut ctrl_send, mut ctrl_recv) = conn.open_bi().await?;
    let _ = ctrl_send.set_priority(10);
    // QUIC open_bi() is lazy; write 1 byte so accept_bi() wakes immediately.
    ctrl_send.write_all(b"Q").await?;
    let ctrl_send = Arc::new(AsyncMutex::new(ctrl_send));

    let mut xfer_send = conn.open_uni().await?;
    let _ = xfer_send.set_priority(-10);

    // Wait for pre-stream handshake lines on the control stream before starting
    // concurrent video/audio/bulk forwarding so FROST2 always arrives first.
    let mut started = false;
    while let Ok(Some((tag, payload))) = read_frame(&mut ctrl_recv).await {
        if tag != TAG_LINE {
            bail!("unexpected pre-stream QUIC control frame");
        }
        {
            let mut w = unix_write.lock().await;
            w.write_all(&payload).await?;
        }
        if payload.starts_with(b"FROST2 ") {
            started = true;
            break;
        }
        if payload.starts_with(b"FAIL2 ") || payload == b"CHOOSE\n" {
            break;
        }
    }

    if !started {
        let mut w = unix_write.lock().await;
        let _ = w.shutdown().await;
        conn.close(0u32.into(), b"handshake done");
        endpoint.wait_idle().await;
        return Ok(());
    }

    // Forward ongoing control stream chunks (PNG2, NAK2, ERR2, END2, large CUR2).
    let uw_ctrl = unix_write.clone();
    let ctrl_rx_task = tokio::spawn(async move {
        while let Ok(Some((tag, payload))) = read_frame(&mut ctrl_recv).await {
            if tag != TAG_CHUNK {
                break;
            }
            let mut w = uw_ctrl.lock().await;
            if w.write_all(&payload).await.is_err() {
                break;
            }
        }
    });

    // Forward host -> viewer uni-streams (video and bulk clipboard/drag).
    let conn_uni = conn.clone();
    let uw_uni = unix_write.clone();
    let uni_rx_task = tokio::spawn(async move {
        while let Ok(mut stream) = conn_uni.accept_uni().await {
            let uw = uw_uni.clone();
            tokio::spawn(async move {
                let mut kind_byte = [0u8; 1];
                if stream.read_exact(&mut kind_byte).await.is_err() {
                    return;
                }
                if !matches!(kind_byte[0], UNI_VIDEO | UNI_BULK) {
                    return;
                }
                while let Ok(Some((_kind, _off, _total, chunk))) =
                    read_frost_chunk(&mut stream).await
                {
                    let mut w = uw.lock().await;
                    if w.write_all(&chunk).await.is_err() {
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
            if dg.len() < HEADER {
                continue;
            }
            let kind: [u8; 4] = dg[0..4].try_into().unwrap();
            let payload_len = u32::from_be_bytes(dg[4..8].try_into().unwrap()) as usize;
            if dg.len() != HEADER + payload_len {
                continue;
            }
            if kind == AUDIO {
                let orig_id = u64::from_be_bytes(dg[8..16].try_into().unwrap());
                if orig_id <= last_seen_audio {
                    continue; // drop late/reordered audio datagram
                }
                last_seen_audio = orig_id;
                delivered_audio += 1;
                let mut chunk = dg.to_vec();
                chunk[8..16].copy_from_slice(&delivered_audio.to_be_bytes());
                let mut w = uw_dg.lock().await;
                if w.write_all(&chunk).await.is_err() {
                    break;
                }
            } else if kind == CURSOR {
                let mut w = uw_dg.lock().await;
                if w.write_all(&dg).await.is_err() {
                    break;
                }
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
        if let Some(rest) = line.strip_prefix("X ") {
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
            if write_frame(&mut xfer_send, TAG_XFER_CHUNK, &payload)
                .await
                .is_err()
            {
                break;
            }
        } else if line.starts_with("COMMIT ") || line.starts_with("CANCEL ") {
            if write_frame(&mut xfer_send, TAG_XFER_LINE, line.as_bytes())
                .await
                .is_err()
            {
                break;
            }
        } else {
            let mut guard = ctrl_send.lock().await;
            if write_frame(&mut guard, TAG_CMD, line.as_bytes())
                .await
                .is_err()
            {
                break;
            }
        }
    }

    let _ = xfer_send.finish();
    {
        let mut guard = ctrl_send.lock().await;
        let _ = guard.finish();
    }
    ctrl_rx_task.abort();
    uni_rx_task.abort();
    dg_rx_task.abort();
    {
        let mut w = unix_write.lock().await;
        let _ = w.shutdown().await;
    }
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
        let line = format!("QUIC1 127.0.0.1 45678 {fp}\n");
        let (addr, parsed_fp) = parse_bootstrap(&line).unwrap();
        assert_eq!(
            addr,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 45678)
        );
        assert_eq!(parsed_fp, fp);
        assert!(parse_bootstrap("QUIC1 0.0.0.0 45678 aaaa\n").is_none());
        assert!(parse_bootstrap("FAIL2 locked Apple session unavailable\n").is_none());
        assert!(parse_bootstrap(&format!("QUIC1 127.0.0.1 0 {fp}\n")).is_none());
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
            let kind: [u8; 4] = hb[0..4].try_into().unwrap();
            let len = u32::from_be_bytes(hb[4..8].try_into().unwrap()) as usize;
            let id = u64::from_be_bytes(hb[8..16].try_into().unwrap());
            let mut body = vec![0u8; len];
            v_read.read_exact(&mut body)?;
            match kind {
                VIDEO => vid_bytes += len,
                AUDIO => audio_ids.push(id),
                PONG => got_pong = true,
                _ => {}
            }
        }
        assert_eq!(vid_bytes, CHUNK + 17);
        assert_eq!(audio_ids, vec![1, 2, 3]); // gap (1,2,4) rewritten monotonically to (1,2,3)!

        // Verify host worker received all reverse commands cleanly without splicing.
        host_send.join().unwrap()?;
        let _ = v_write.shutdown(Shutdown::Both);
        drop(v_read);
        let mut hr = BufReader::new(host_worker);
        let mut seen_ping = false;
        let mut seen_ack = false;
        let mut seen_x = false;
        let mut seen_commit = false;
        let mut line = String::new();
        while hr.read_line(&mut line)? > 0 {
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
            line.clear();
        }
        assert!(seen_ping && seen_ack && seen_x && seen_commit);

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
        host.write_all(b"FAIL2 locked Apple session unavailable\n")?;
        drop(host);
        match connect(client)? {
            ConnectOutcome::NonQuic(line, mut sock) => {
                assert_eq!(line, "FAIL2 locked Apple session unavailable\n");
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
