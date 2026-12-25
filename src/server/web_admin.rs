use super::*;
use base::config::keys;
use hbb_common::{
    anyhow,
    config::{
        keys::{OPTION_ALLOW_WEB_ADMIN, OPTION_DIRECT_SERVER},
        option2bool, Config,
    },
    futures::{SinkExt, StreamExt},
    get_time, httparse,
    password_security as password,
    protobuf::EnumOrUnknown,
    rand::RngCore,
    serde_derive::Deserialize,
    serde_json::{self, json, Value},
    sleep, sysinfo,
    tokio::{
        io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
        net::TcpStream,
        sync::{broadcast, mpsc, watch, Semaphore},
    },
    tokio_tungstenite::{accept_async, tungstenite::protocol::Message as WsMessage},
};
use scrap::TraitPixelBuffer;
use std::{
    collections::{HashMap, VecDeque},
    io::{self, Cursor},
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    pin::Pin,
    sync::{
        atomic::{AtomicI64, AtomicU32, AtomicUsize, Ordering},
        mpsc as std_mpsc, Arc, Mutex, RwLock,
    },
    task::{Context as TaskContext, Poll},
    time::{Duration, Instant, UNIX_EPOCH},
};

const WEB_UI_HTML: &[u8] = include_bytes!("web_admin_ui.html");
const FAVICON_PNG: &[u8] = include_bytes!("../../res/32x32.png");
const LOGO_PNG: &[u8] = include_bytes!("../../res/128x128.png");

const SESSION_COOKIE_NAME: &str = "lld_web_sid";
const MAX_CONCURRENT_CONNS: usize = 48;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_JSON_BODY_BYTES: usize = 128 * 1024;
const MAX_UPLOAD_BODY_BYTES: usize = 64 * 1024 * 1024; // 64 MB per upload request
const CHALLENGE_TTL: Duration = Duration::from_secs(120);
const MAX_CHALLENGES: usize = 256;
const DEFAULT_SESSION_IDLE_SECS: u64 = 30 * 60;
const MAX_WEB_SESSIONS: usize = 32;

#[derive(Clone)]
struct PendingChallenge {
    ip: IpAddr,
    salt: String,
    challenge: String,
    created_at: Instant,
}

#[derive(Clone)]
struct WebSession {
    id: String,
    csrf_token: String,
    ip: IpAddr,
    auth_kind: String,
    created_at_unix: u64,
    last_active: Instant,
}

struct RawRgbFrame {
    display_idx: usize,
    logical_w: u16,
    logical_h: u16,
    origin: (i32, i32),
    scaled_w: u32,
    scaled_h: u32,
    quality: u8,
    rgb: Vec<u8>,
}

struct DisplayFrameHub {
    subscribers: AtomicUsize,
    last_capture_ms: AtomicI64,
    min_interval_ms: AtomicI64,
    target_quality: AtomicU32,
    target_scale_pct: AtomicU32,
    latest_packet: RwLock<Option<Bytes>>,
    tx_packets: broadcast::Sender<Bytes>,
}

impl Default for DisplayFrameHub {
    fn default() -> Self {
        let (tx_packets, _) = broadcast::channel(4);
        Self {
            subscribers: AtomicUsize::new(0),
            last_capture_ms: AtomicI64::new(0),
            min_interval_ms: AtomicI64::new(66), // ~15 FPS default
            target_quality: AtomicU32::new(72),
            target_scale_pct: AtomicU32::new(100),
            latest_packet: RwLock::new(None),
            tx_packets,
        }
    }
}

static WEB_DESKTOP_TOTAL_SUBS: AtomicUsize = AtomicUsize::new(0);

lazy_static::lazy_static! {
    static ref WEB_CHALLENGES: Mutex<HashMap<String, PendingChallenge>> = Mutex::new(HashMap::new());
    static ref WEB_SESSIONS: Mutex<HashMap<String, WebSession>> = Mutex::new(HashMap::new());
    static ref WEB_EPOCH: (watch::Sender<u64>, watch::Receiver<u64>) = watch::channel(0);
    static ref DISPLAY_HUBS: RwLock<HashMap<usize, Arc<DisplayFrameHub>>> = RwLock::new(HashMap::new());
    static ref FRAME_ENCODER_TX: std_mpsc::SyncSender<RawRgbFrame> = start_jpeg_encoder_worker();
    static ref HOST_TELEMETRY: Mutex<HostTelemetryState> = Mutex::new(HostTelemetryState::new());
}

fn start_jpeg_encoder_worker() -> std_mpsc::SyncSender<RawRgbFrame> {
    let (tx, rx) = std_mpsc::sync_channel::<RawRgbFrame>(2);
    std::thread::Builder::new()
        .name("web-vnc-jpeg".to_owned())
        .spawn(move || {
            while let Ok(frame) = rx.recv() {
                if let Ok(packet) = encode_web_desktop_jpeg_packet(&frame) {
                    let packet = Bytes::from(packet);
                    let hub = get_or_create_display_hub(frame.display_idx);
                    *hub.latest_packet.write().unwrap() = Some(packet.clone());
                    let _ = hub.tx_packets.send(packet);
                }
            }
        })
        .expect("spawn web-vnc-jpeg thread");
    tx
}

fn encode_web_desktop_jpeg_packet(frame: &RawRgbFrame) -> ResultType<Vec<u8>> {
    let mut out = Vec::with_capacity((frame.scaled_w as usize * frame.scaled_h as usize) / 4 + 64);
    out.push(0x01); // Frame packet magic v1
    out.extend_from_slice(&frame.logical_w.to_be_bytes());
    out.extend_from_slice(&frame.logical_h.to_be_bytes());
    out.extend_from_slice(&frame.origin.0.to_be_bytes());
    out.extend_from_slice(&frame.origin.1.to_be_bytes());
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, frame.quality);
    encoder.encode(
        &frame.rgb,
        frame.scaled_w,
        frame.scaled_h,
        image::ColorType::Rgb8,
    )?;
    Ok(out)
}

fn get_or_create_display_hub(display_idx: usize) -> Arc<DisplayFrameHub> {
    if let Some(h) = DISPLAY_HUBS.read().unwrap().get(&display_idx) {
        return h.clone();
    }
    let mut write = DISPLAY_HUBS.write().unwrap();
    write
        .entry(display_idx)
        .or_insert_with(|| Arc::new(DisplayFrameHub::default()))
        .clone()
}

#[inline]
pub fn should_capture_web_desktop_frame(display_idx: usize) -> bool {
    if WEB_DESKTOP_TOTAL_SUBS.load(Ordering::Relaxed) == 0 {
        return false;
    }
    let Some(hub) = DISPLAY_HUBS.read().unwrap().get(&display_idx).cloned() else {
        return false;
    };
    if hub.subscribers.load(Ordering::Relaxed) == 0 {
        return false;
    }
    let now = get_time();
    let last = hub.last_capture_ms.load(Ordering::Relaxed);
    let interval = hub.min_interval_ms.load(Ordering::Relaxed).max(40);
    now.saturating_sub(last) >= interval
}

pub fn on_video_service_pixelbuf(
    display_idx: usize,
    origin: (i32, i32),
    pixbuf: &scrap::PixelBuffer<'_>,
) {
    let Some(hub) = DISPLAY_HUBS.read().unwrap().get(&display_idx).cloned() else {
        return;
    };
    if hub.subscribers.load(Ordering::Relaxed) == 0 {
        return;
    }
    let now = get_time();
    let scale_pct = hub.target_scale_pct.load(Ordering::Relaxed).clamp(50, 100);
    let quality = hub.target_quality.load(Ordering::Relaxed).clamp(35, 92) as u8;
    let Ok((scaled_w, scaled_h, rgb)) = extract_scaled_rgb_from_pixelbuf(pixbuf, scale_pct) else {
        return;
    };
    hub.last_capture_ms.store(now, Ordering::Relaxed);
    let raw = RawRgbFrame {
        display_idx,
        logical_w: pixbuf.width().min(u16::MAX as usize) as u16,
        logical_h: pixbuf.height().min(u16::MAX as usize) as u16,
        origin,
        scaled_w,
        scaled_h,
        quality,
        rgb,
    };
    // Non-blocking: drop frame if encoder worker is busy so video_service never stalls.
    let _ = FRAME_ENCODER_TX.try_send(raw);
}

fn extract_scaled_rgb_from_pixelbuf(
    pixbuf: &scrap::PixelBuffer<'_>,
    scale_pct: u32,
) -> ResultType<(u32, u32, Vec<u8>)> {
    let src_w = pixbuf.width();
    let src_h = pixbuf.height();
    if src_w == 0 || src_h == 0 {
        bail!("Empty pixel buffer");
    }
    let stride = *pixbuf
        .stride()
        .first()
        .ok_or_else(|| anyhow::anyhow!("Missing stride"))?;
    let scale_pct = scale_pct.clamp(25, 100) as usize;
    let dst_w = ((src_w * scale_pct) / 100).max(1);
    let dst_h = ((src_h * scale_pct) / 100).max(1);
    let mut rgb = Vec::with_capacity(dst_w * dst_h * 3);
    let data = pixbuf.data();

    match pixbuf.pixfmt() {
        scrap::Pixfmt::BGRA => {
            if stride < src_w * 4 || data.len() < stride * (src_h - 1) + src_w * 4 {
                bail!("Invalid BGRA buffer bounds");
            }
            for dy in 0..dst_h {
                let sy = (dy * src_h) / dst_h;
                let row = &data[sy * stride..];
                for dx in 0..dst_w {
                    let sx = (dx * src_w) / dst_w;
                    let i = sx * 4;
                    rgb.extend_from_slice(&[row[i + 2], row[i + 1], row[i]]);
                }
            }
        }
        scrap::Pixfmt::RGBA => {
            if stride < src_w * 4 || data.len() < stride * (src_h - 1) + src_w * 4 {
                bail!("Invalid RGBA buffer bounds");
            }
            for dy in 0..dst_h {
                let sy = (dy * src_h) / dst_h;
                let row = &data[sy * stride..];
                for dx in 0..dst_w {
                    let sx = (dx * src_w) / dst_w;
                    let i = sx * 4;
                    rgb.extend_from_slice(&[row[i], row[i + 1], row[i + 2]]);
                }
            }
        }
        scrap::Pixfmt::RGB565LE => {
            if stride < src_w * 2 || data.len() < stride * (src_h - 1) + src_w * 2 {
                bail!("Invalid RGB565LE buffer bounds");
            }
            for dy in 0..dst_h {
                let sy = (dy * src_h) / dst_h;
                let row = &data[sy * stride..];
                for dx in 0..dst_w {
                    let sx = (dx * src_w) / dst_w;
                    let i = sx * 2;
                    let px = u16::from_le_bytes([row[i], row[i + 1]]);
                    let r = ((px >> 11) & 0x1f) as u8;
                    let g = ((px >> 5) & 0x3f) as u8;
                    let b = (px & 0x1f) as u8;
                    rgb.extend_from_slice(&[
                        (r << 3) | (r >> 2),
                        (g << 2) | (g >> 4),
                        (b << 3) | (b >> 2),
                    ]);
                }
            }
        }
        _ => {
            let mut rgba = Vec::new();
            scrap::convert(pixbuf, scrap::Pixfmt::RGBA, &mut rgba)?;
            if rgba.len() < src_w * src_h * 4 {
                bail!("Converted RGBA buffer too small");
            }
            for dy in 0..dst_h {
                let sy = (dy * src_h) / dst_h;
                let row = &rgba[sy * src_w * 4..];
                for dx in 0..dst_w {
                    let sx = (dx * src_w) / dst_w;
                    let i = sx * 4;
                    rgb.extend_from_slice(&[row[i], row[i + 1], row[i + 2]]);
                }
            }
        }
    }

    Ok((dst_w as u32, dst_h as u32, rgb))
}

fn bump_web_epoch_and_clear_sessions() {
    WEB_SESSIONS.lock().unwrap().clear();
    WEB_CHALLENGES.lock().unwrap().clear();
    let next = *WEB_EPOCH.1.borrow() + 1;
    let _ = WEB_EPOCH.0.send(next);
}

pub async fn web_admin_server(server: ServerPtr) {
    let mut listener = None;
    let mut port = 0i32;
    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_CONNS));

    loop {
        let enabled = option2bool(
            OPTION_ALLOW_WEB_ADMIN,
            &Config::get_option(OPTION_ALLOW_WEB_ADMIN),
        ) && !option2bool("stop-service", &Config::get_option("stop-service"));

        let configured_port = crate::common::get_web_admin_port();
        let direct_enabled = option2bool(
            OPTION_DIRECT_SERVER,
            &Config::get_option(OPTION_DIRECT_SERVER),
        );
        let port_conflict = direct_enabled && configured_port == crate::common::get_direct_port();

        if (!enabled || port_conflict || (listener.is_some() && port != configured_port))
            && listener.is_some()
        {
            log::info!("Stopping Web management server on port {}", port);
            listener = None;
            bump_web_epoch_and_clear_sessions();
        }

        if enabled && listener.is_none() {
            if port_conflict {
                log::error!(
                    "Web management port {} conflicts with direct P2P access port; waiting for port change",
                    configured_port
                );
                sleep(1.0).await;
                continue;
            }
            port = configured_port;
            match hbb_common::tcp::listen_any(port as _).await {
                Ok(l) => {
                    log::info!(
                        "Web management server listening on {:?}",
                        l.local_addr().ok()
                    );
                    listener = Some(l);
                }
                Err(err) => {
                    log::error!(
                        "Failed to start Web management server on port {}: {}",
                        port,
                        err
                    );
                    for _ in 0..3 {
                        if crate::common::get_web_admin_port() != port
                            || !option2bool(
                                OPTION_ALLOW_WEB_ADMIN,
                                &Config::get_option(OPTION_ALLOW_WEB_ADMIN),
                            )
                        {
                            break;
                        }
                        sleep(1.0).await;
                    }
                }
            }
        }

        if let Some(l) = listener.as_mut() {
            maybe_background_sample_telemetry();
            if let Ok(Ok((stream, addr))) = hbb_common::timeout(1000, l.accept()).await {
                let Ok(permit) = semaphore.clone().try_acquire_owned() else {
                    log::warn!("Web management connection limit reached, dropping {}", addr);
                    continue;
                };
                stream.set_nodelay(true).ok();
                let peer_addr = hbb_common::try_into_v4(addr);
                let server_cloned = server.clone();
                let epoch_rx = WEB_EPOCH.1.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    if let Err(err) =
                        handle_http_or_ws_conn(stream, peer_addr, server_cloned, epoch_rx).await
                    {
                        log::debug!("Web admin connection {} ended: {}", peer_addr, err);
                    }
                });
            }
        } else {
            sleep(1.0).await;
        }
    }
}

struct ParsedHttpHead {
    method: String,
    raw_target: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    header_len: usize,
}

struct PrefixedStream {
    prefix: Cursor<Vec<u8>>,
    inner: TcpStream,
}

impl AsyncRead for PrefixedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let pos = self.prefix.position() as usize;
        let slice = self.prefix.get_ref();
        if pos < slice.len() {
            let n = (slice.len() - pos).min(buf.remaining());
            buf.put_slice(&slice[pos..pos + n]);
            self.prefix.set_position((pos + n) as u64);
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for PrefixedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

fn parse_query_map(query_str: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query_str.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        let k_dec = hbb_common::percent_encoding::percent_decode_str(&k.replace('+', " "))
            .decode_utf8_lossy()
            .into_owned();
        let v_dec = hbb_common::percent_encoding::percent_decode_str(&v.replace('+', " "))
            .decode_utf8_lossy()
            .into_owned();
        map.insert(k_dec, v_dec);
    }
    map
}

fn parse_http_head(buf: &[u8]) -> ResultType<Option<ParsedHttpHead>> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut req = httparse::Request::new(&mut headers);
    match req.parse(buf)? {
        httparse::Status::Partial => Ok(None),
        httparse::Status::Complete(header_len) => {
            let method = req.method.unwrap_or("GET").to_uppercase();
            let raw_target = req.path.unwrap_or("/").to_owned();
            let (raw_path, query_str) = match raw_target.split_once('?') {
                Some((p, q)) => (p, q),
                None => (raw_target.as_str(), ""),
            };
            let path = hbb_common::percent_encoding::percent_decode_str(raw_path)
                .decode_utf8_lossy()
                .into_owned();
            let query = parse_query_map(query_str);
            let mut hdr_map = HashMap::new();
            for h in req.headers.iter() {
                hdr_map.insert(
                    h.name.to_ascii_lowercase(),
                    String::from_utf8_lossy(h.value).trim().to_owned(),
                );
            }
            Ok(Some(ParsedHttpHead {
                method,
                raw_target,
                path,
                query,
                headers: hdr_map,
                header_len,
            }))
        }
    }
}

fn constant_time_str_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..ab.len() {
        diff |= ab[i] ^ bb[i];
    }
    diff == 0
}

fn random_hex(num_bytes: usize) -> String {
    let mut bytes = vec![0u8; num_bytes];
    hbb_common::rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn extract_cookie(headers: &HashMap<String, String>, name: &str) -> Option<String> {
    let raw = headers.get("cookie")?;
    for part in raw.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k.trim() == name {
                return Some(v.trim().to_owned());
            }
        }
    }
    None
}

fn origin_matches_host(headers: &HashMap<String, String>) -> bool {
    let Some(host) = headers.get("host").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(origin) = headers.get("origin").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        // Non-browser CLI clients may omit Origin when using explicit CSRF header,
        // except on WebSocket upgrades where browsers ALWAYS send Origin.
        return true;
    };
    let Ok(parsed) = hbb_common::url::Url::parse(origin) else {
        return false;
    };
    let Some(origin_host) = parsed.host_str() else {
        return false;
    };
    let origin_authority = match parsed.port() {
        Some(p) => {
            if origin_host.contains(':') && !origin_host.starts_with('[') {
                format!("[{}]:{}", origin_host, p)
            } else {
                format!("{}:{}", origin_host, p)
            }
        }
        None => {
            if origin_host.contains(':') && !origin_host.starts_with('[') {
                format!("[{}]", origin_host)
            } else {
                origin_host.to_owned()
            }
        }
    };
    origin_authority.eq_ignore_ascii_case(host)
}

fn ws_origin_matches_host(headers: &HashMap<String, String>) -> bool {
    headers.contains_key("origin") && origin_matches_host(headers)
}

fn session_idle_timeout() -> Duration {
    if option2bool(
        keys::OPTION_ALLOW_AUTO_DISCONNECT,
        &Config::get_option(keys::OPTION_ALLOW_AUTO_DISCONNECT),
    ) {
        let mins = Config::get_option(keys::OPTION_AUTO_DISCONNECT_TIMEOUT)
            .parse::<u64>()
            .unwrap_or(10)
            .clamp(1, 1440);
        Duration::from_secs(mins * 60)
    } else {
        Duration::from_secs(DEFAULT_SESSION_IDLE_SECS)
    }
}

fn authenticate_request(
    peer_ip: IpAddr,
    head: &ParsedHttpHead,
    require_csrf: bool,
    csrf_override: Option<&str>,
) -> Result<WebSession, (u16, &'static str)> {
    if let Err(msg) = super::connection::check_ip_access_for_peer(peer_ip) {
        return Err((403, msg));
    }
    if require_csrf && !origin_matches_host(&head.headers) {
        return Err((403, "Cross-origin request blocked"));
    }
    let Some(cookie_sid) = extract_cookie(&head.headers, SESSION_COOKIE_NAME) else {
        return Err((401, "Authentication required"));
    };
    let idle_limit = session_idle_timeout();
    let mut sessions = WEB_SESSIONS.lock().unwrap();
    sessions.retain(|_, s| s.last_active.elapsed() < idle_limit);
    let found_key = sessions
        .keys()
        .find(|k| constant_time_str_eq(k, &cookie_sid))
        .cloned();
    let Some(key) = found_key else {
        return Err((401, "Session expired or invalid"));
    };
    let Some(sess) = sessions.get_mut(&key) else {
        return Err((401, "Session expired or invalid"));
    };
    if sess.ip != peer_ip {
        return Err((401, "Session IP mismatch"));
    }
    if require_csrf {
        let provided = csrf_override
            .map(str::to_owned)
            .or_else(|| head.headers.get("x-csrf-token").cloned())
            .unwrap_or_default();
        if provided.is_empty() || !constant_time_str_eq(&provided, &sess.csrf_token) {
            return Err((403, "Invalid CSRF token"));
        }
    }
    sess.last_active = Instant::now();
    Ok(sess.clone())
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    extra_headers: &[(&str, String)],
    body: &[u8],
) -> ResultType<()> {
    let mut hdr = format!(
        "HTTP/1.1 {} {}\r\n\
         Content-Type: {}\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         X-Frame-Options: DENY\r\n\
         Referrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'self'; img-src 'self' blob: data:; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'; connect-src 'self' ws: wss:; frame-ancestors 'none'\r\n",
        status,
        reason,
        content_type,
        body.len()
    );
    for (k, v) in extra_headers {
        hdr.push_str(k);
        hdr.push_str(": ");
        hdr.push_str(v);
        hdr.push_str("\r\n");
    }
    hdr.push_str("\r\n");
    stream.write_all(hdr.as_bytes()).await?;
    if !body.is_empty() {
        stream.write_all(body).await?;
    }
    stream.flush().await?;
    Ok(())
}

async fn write_json_response(
    stream: &mut TcpStream,
    status: u16,
    extra_headers: &[(&str, String)],
    payload: Value,
) -> ResultType<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        _ => "Internal Server Error",
    };
    let bytes = serde_json::to_vec(&payload)?;
    write_http_response(
        stream,
        status,
        reason,
        "application/json; charset=utf-8",
        extra_headers,
        &bytes,
    )
    .await
}

async fn handle_http_or_ws_conn(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    server: ServerPtr,
    epoch_rx: watch::Receiver<u64>,
) -> ResultType<()> {
    let peer_ip = peer_addr.ip();
    let local_ip = stream
        .local_addr()
        .ok()
        .map(|a| hbb_common::try_into_v4(a).ip());
    if let Err(msg) = super::connection::check_ip_access_for_peer_and_local(peer_ip, local_ip) {
        let _ = write_json_response(&mut stream, 403, &[], json!({ "error": msg })).await;
        return Ok(());
    }

    let mut raw_buf = Vec::with_capacity(4096);
    let head = hbb_common::timeout(10_000, async {
        let mut chunk = [0u8; 4096];
        loop {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                bail!("EOF reading HTTP headers");
            }
            raw_buf.extend_from_slice(&chunk[..n]);
            if let Some(parsed) = parse_http_head(&raw_buf)? {
                return Ok::<ParsedHttpHead, anyhow::Error>(parsed);
            }
            if raw_buf.len() >= MAX_HEADER_BYTES {
                bail!("HTTP headers exceeded maximum size");
            }
        }
    })
    .await??;

    let is_ws_upgrade = head
        .headers
        .get("upgrade")
        .map(|u| u.eq_ignore_ascii_case("websocket"))
        .unwrap_or(false);

    if is_ws_upgrade {
        if !ws_origin_matches_host(&head.headers) {
            write_json_response(
                &mut stream,
                403,
                &[],
                json!({ "error": "WebSocket Origin mismatch" }),
            )
            .await?;
            return Ok(());
        }
        let csrf_q = head.query.get("csrf").map(String::as_str);
        if let Err((code, msg)) = authenticate_request(peer_ip, &head, true, csrf_q) {
            write_json_response(&mut stream, code, &[], json!({ "error": msg })).await?;
            return Ok(());
        }
        return handle_websocket_upgrade(stream, raw_buf, head, peer_ip, local_ip, server, epoch_rx)
            .await;
    }

    let max_body = if head.path == "/api/fs/upload" {
        MAX_UPLOAD_BODY_BYTES
    } else {
        MAX_JSON_BODY_BYTES
    };
    let content_len = head
        .headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    if content_len > max_body {
        write_json_response(
            &mut stream,
            413,
            &[],
            json!({ "error": "Request payload too large" }),
        )
        .await?;
        return Ok(());
    }

    let mut body = raw_buf[head.header_len..].to_vec();
    if body.len() < content_len {
        let remaining = content_len - body.len();
        body.reserve(remaining);
        let read_timeout_ms = if head.path == "/api/fs/upload" {
            120_000
        } else {
            10_000
        };
        hbb_common::timeout(read_timeout_ms, async {
            let mut take_buf = vec![0u8; 16 * 1024];
            while body.len() < content_len {
                let want = (content_len - body.len()).min(take_buf.len());
                let n = stream.read(&mut take_buf[..want]).await?;
                if n == 0 {
                    bail!("Unexpected EOF reading HTTP request body");
                }
                body.extend_from_slice(&take_buf[..n]);
            }
            Ok::<(), anyhow::Error>(())
        })
        .await??;
    } else if body.len() > content_len {
        body.truncate(content_len);
    }

    route_http_request(&mut stream, peer_ip, &head, body, server).await
}

async fn route_http_request(
    stream: &mut TcpStream,
    peer_ip: IpAddr,
    head: &ParsedHttpHead,
    body: Vec<u8>,
    server: ServerPtr,
) -> ResultType<()> {
    match (head.method.as_str(), head.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => {
            write_http_response(
                stream,
                200,
                "OK",
                "text/html; charset=utf-8",
                &[],
                WEB_UI_HTML,
            )
            .await
        }
        ("GET", "/favicon.png") | ("GET", "/favicon.ico") => {
            write_http_response(stream, 200, "OK", "image/png", &[], FAVICON_PNG).await
        }
        ("GET", "/logo.png") => {
            write_http_response(stream, 200, "OK", "image/png", &[], LOGO_PNG).await
        }
        ("GET", "/api/auth/status") => {
            match authenticate_request(peer_ip, head, false, None) {
                Ok(sess) => {
                    write_json_response(
                        stream,
                        200,
                        &[],
                        json!({
                            "authenticated": true,
                            "csrf_token": sess.csrf_token,
                            "auth_kind": sess.auth_kind,
                        }),
                    )
                    .await
                }
                Err(_) => {
                    write_json_response(stream, 200, &[], json!({ "authenticated": false })).await
                }
            }
        }
        ("GET", "/api/auth/challenge") => handle_auth_challenge(stream, peer_ip).await,
        ("POST", "/api/auth/login") => handle_auth_login(stream, peer_ip, head, &body).await,
        ("POST", "/api/auth/logout") => handle_auth_logout(stream, peer_ip, head).await,
        ("GET", "/api/host/info") => match authenticate_request(peer_ip, head, false, None) {
            Ok(sess) => handle_host_info(stream, &sess).await,
            Err((code, msg)) => write_json_response(stream, code, &[], json!({ "error": msg })).await,
        },
        ("GET", "/api/host/metrics") => match authenticate_request(peer_ip, head, false, None) {
            Ok(sess) => handle_host_metrics(stream, &sess).await,
            Err((code, msg)) => write_json_response(stream, code, &[], json!({ "error": msg })).await,
        },
        ("POST", "/api/host/sessions/disconnect") => {
            match authenticate_request(peer_ip, head, true, None) {
                Ok(sess) => handle_disconnect_session(stream, &sess, &body).await,
                Err((code, msg)) => {
                    write_json_response(stream, code, &[], json!({ "error": msg })).await
                }
            }
        }
        ("POST", "/api/host/rotate-temp-password") => {
            match authenticate_request(peer_ip, head, true, None) {
                Ok(_) => handle_rotate_temp_password(stream).await,
                Err((code, msg)) => {
                    write_json_response(stream, code, &[], json!({ "error": msg })).await
                }
            }
        }
        ("POST", "/api/host/lock-screen") => {
            match authenticate_request(peer_ip, head, true, None) {
                Ok(_) => handle_lock_screen(stream).await,
                Err((code, msg)) => {
                    write_json_response(stream, code, &[], json!({ "error": msg })).await
                }
            }
        }
        ("POST", "/api/host/reboot") => {
            match authenticate_request(peer_ip, head, true, None) {
                Ok(_) => handle_host_reboot(stream, peer_ip, &body).await,
                Err((code, msg)) => {
                    write_json_response(stream, code, &[], json!({ "error": msg })).await
                }
            }
        }
        ("POST", "/api/terminal/exec") => {
            match authenticate_request(peer_ip, head, true, None) {
                Ok(_) => handle_web_terminal_exec(stream, &body).await,
                Err((code, msg)) => {
                    write_json_response(stream, code, &[], json!({ "error": msg })).await
                }
            }
        }
        ("GET", "/api/desktop/screenshot") => {
            match authenticate_request(peer_ip, head, false, None) {
                Ok(_) => handle_web_desktop_screenshot(stream, head, server).await,
                Err((code, msg)) => {
                    write_json_response(stream, code, &[], json!({ "error": msg })).await
                }
            }
        }
        ("GET", "/api/fs/list") => match authenticate_request(peer_ip, head, false, None) {
            Ok(_) => handle_fs_list(stream, head).await,
            Err((code, msg)) => write_json_response(stream, code, &[], json!({ "error": msg })).await,
        },
        ("GET", "/api/fs/download") => match authenticate_request(peer_ip, head, false, None) {
            Ok(_) => handle_fs_download(stream, head).await,
            Err((code, msg)) => write_json_response(stream, code, &[], json!({ "error": msg })).await,
        },
        ("POST", "/api/fs/mkdir") => match authenticate_request(peer_ip, head, true, None) {
            Ok(_) => handle_fs_mkdir(stream, &body).await,
            Err((code, msg)) => write_json_response(stream, code, &[], json!({ "error": msg })).await,
        },
        ("POST", "/api/fs/delete") => match authenticate_request(peer_ip, head, true, None) {
            Ok(_) => handle_fs_delete(stream, &body).await,
            Err((code, msg)) => write_json_response(stream, code, &[], json!({ "error": msg })).await,
        },
        ("POST", "/api/fs/upload") => match authenticate_request(peer_ip, head, true, None) {
            Ok(_) => handle_fs_upload(stream, head, body).await,
            Err((code, msg)) => write_json_response(stream, code, &[], json!({ "error": msg })).await,
        },
        _ => write_json_response(stream, 404, &[], json!({ "error": "Not found" })).await,
    }
}

async fn handle_auth_challenge(stream: &mut TcpStream, peer_ip: IpAddr) -> ResultType<()> {
    let challenge_id = random_hex(16);
    let challenge = random_hex(24);
    let salt = Config::get_effective_permanent_password_salt();
    {
        let mut map = WEB_CHALLENGES.lock().unwrap();
        map.retain(|_, c| c.created_at.elapsed() < CHALLENGE_TTL);
        if map.len() >= MAX_CHALLENGES {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, c)| c.created_at)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
        map.insert(
            challenge_id.clone(),
            PendingChallenge {
                ip: peer_ip,
                salt: salt.clone(),
                challenge: challenge.clone(),
                created_at: Instant::now(),
            },
        );
    }
    let (password_login_allowed, reason) = match super::connection::host_password_login_allowed() {
        Ok(_) => (true, String::new()),
        Err(msg) => (false, msg.to_owned()),
    };
    write_json_response(
        stream,
        200,
        &[],
        json!({
            "challenge_id": challenge_id,
            "salt": salt,
            "challenge": challenge,
            "hostname": crate::common::whoami_hostname(),
            "requires_2fa": crate::auth_2fa::get_2fa(None).is_some(),
            "password_login_allowed": password_login_allowed,
            "reason": reason,
        }),
    )
    .await
}

#[derive(Deserialize)]
struct LoginReqBody {
    challenge_id: String,
    #[serde(default)]
    response_hex: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    totp_code: String,
}

async fn handle_auth_login(
    stream: &mut TcpStream,
    peer_ip: IpAddr,
    head: &ParsedHttpHead,
    body: &[u8],
) -> ResultType<()> {
    if !origin_matches_host(&head.headers) {
        return write_json_response(
            stream,
            403,
            &[],
            json!({ "error": "Cross-origin login blocked" }),
        )
        .await;
    }
    let Ok(req) = serde_json::from_slice::<LoginReqBody>(body) else {
        return write_json_response(stream, 400, &[], json!({ "error": "Invalid JSON body" }))
            .await;
    };
    let pending = {
        let mut map = WEB_CHALLENGES.lock().unwrap();
        map.retain(|_, c| c.created_at.elapsed() < CHALLENGE_TTL);
        map.remove(&req.challenge_id)
    };
    let Some(pending) = pending.filter(|c| c.ip == peer_ip) else {
        return write_json_response(
            stream,
            400,
            &[],
            json!({ "error": "认证挑战已过期，请重试" }),
        )
        .await;
    };

    let response_bytes: Vec<u8> = if !req.response_hex.is_empty() {
        hex::decode(req.response_hex.trim()).unwrap_or_default()
    } else if !req.password.is_empty() {
        super::connection::compute_plain_password_challenge_response(
            &req.password,
            &pending.salt,
            &pending.challenge,
        )
        .to_vec()
    } else {
        Vec::new()
    };

    let auth_kind = match super::connection::verify_password_challenge_for_ip(
        peer_ip,
        &pending.salt,
        &pending.challenge,
        &response_bytes,
    ) {
        Ok(kind) => kind,
        Err(err) => {
            let status = if err.contains("Too many") || err.contains("1 minute") {
                429
            } else {
                401
            };
            return write_json_response(stream, status, &[], json!({ "error": err })).await;
        }
    };

    if crate::auth_2fa::get_2fa(None).is_some() {
        if req.totp_code.trim().is_empty() {
            return write_json_response(
                stream,
                401,
                &[],
                json!({
                    "error": "需要输入 2FA 动态验证码",
                    "requires_2fa": true,
                }),
            )
            .await;
        }
        if let Err(err) = super::connection::verify_2fa_code_for_ip(peer_ip, &req.totp_code) {
            let status = if err.contains("Too many") || err.contains("1 minute") {
                429
            } else {
                401
            };
            return write_json_response(
                stream,
                status,
                &[],
                json!({
                    "error": err,
                    "requires_2fa": true,
                }),
            )
            .await;
        }
    }

    let sid = random_hex(32);
    let csrf = random_hex(32);
    let now_unix = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    {
        let mut sessions = WEB_SESSIONS.lock().unwrap();
        let idle_limit = session_idle_timeout();
        sessions.retain(|_, s| s.last_active.elapsed() < idle_limit);
        if sessions.len() >= MAX_WEB_SESSIONS {
            if let Some(oldest_key) = sessions
                .iter()
                .min_by_key(|(_, s)| s.last_active)
                .map(|(k, _)| k.clone())
            {
                sessions.remove(&oldest_key);
            }
        }
        sessions.insert(
            sid.clone(),
            WebSession {
                id: sid.clone(),
                csrf_token: csrf.clone(),
                ip: peer_ip,
                auth_kind: auth_kind.to_owned(),
                created_at_unix: now_unix,
                last_active: Instant::now(),
            },
        );
    }

    let cookie = format!(
        "{}={}; HttpOnly; SameSite=Strict; Path=/",
        SESSION_COOKIE_NAME, sid
    );
    log::info!("Web management login succeeded from {} ({})", peer_ip, auth_kind);
    write_json_response(
        stream,
        200,
        &[("Set-Cookie", cookie)],
        json!({
            "ok": true,
            "csrf_token": csrf,
            "auth_kind": auth_kind,
        }),
    )
    .await
}

async fn handle_auth_logout(
    stream: &mut TcpStream,
    peer_ip: IpAddr,
    head: &ParsedHttpHead,
) -> ResultType<()> {
    if let Ok(sess) = authenticate_request(peer_ip, head, true, None) {
        WEB_SESSIONS.lock().unwrap().remove(&sess.id);
    }
    let clear_cookie = format!(
        "{}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0",
        SESSION_COOKIE_NAME
    );
    write_json_response(
        stream,
        200,
        &[("Set-Cookie", clear_cookie)],
        json!({ "ok": true }),
    )
    .await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DesktopPermState {
    host_can_control: bool,
    host_can_clipboard: bool,
    can_inject_input: bool,
    can_write_clipboard: bool,
    can_read_clipboard: bool,
}

fn evaluate_desktop_permissions_from(
    access_mode: &str,
    enable_keyboard_opt: bool,
    enable_clipboard_opt: bool,
    session_view_only: bool,
) -> DesktopPermState {
    let host_can_control = if access_mode == "full" {
        true
    } else if access_mode == "view" {
        false
    } else {
        enable_keyboard_opt
    };
    let host_can_clipboard = if access_mode == "full" {
        true
    } else if access_mode == "view" {
        false
    } else {
        enable_clipboard_opt
    };
    DesktopPermState {
        host_can_control,
        host_can_clipboard,
        can_inject_input: host_can_control && !session_view_only,
        can_write_clipboard: host_can_control && host_can_clipboard && !session_view_only,
        can_read_clipboard: host_can_clipboard,
    }
}

fn current_desktop_permissions(session_view_only: bool) -> DesktopPermState {
    let access_mode = Config::get_option(keys::OPTION_ACCESS_MODE);
    let enable_kb = option2bool(
        keys::OPTION_ENABLE_KEYBOARD,
        &Config::get_option(keys::OPTION_ENABLE_KEYBOARD),
    );
    let enable_cb = option2bool(
        keys::OPTION_ENABLE_CLIPBOARD,
        &Config::get_option(keys::OPTION_ENABLE_CLIPBOARD),
    );
    evaluate_desktop_permissions_from(&access_mode, enable_kb, enable_cb, session_view_only)
}

const TELEMETRY_HISTORY_CAPACITY: usize = 60;
const TELEMETRY_MIN_SAMPLE_MS: u128 = 900;
const TELEMETRY_BG_SAMPLE_MS: u128 = 2000;

#[derive(Clone)]
struct TelemetrySnapshot {
    cpu_brand: String,
    cpu_cores: usize,
    cpu_physical_cores: usize,
    cpu_frequency_mhz: u64,
    cpu_usage_percent: f32,
    cpu_per_core: Vec<f32>,
    os_desc: String,
    kernel_version: String,
    uptime_secs: u64,
    boot_time_unix: u64,
    load_one: f64,
    load_five: f64,
    load_fifteen: f64,
    mem_total: u64,
    mem_used: u64,
    mem_available: u64,
    swap_total: u64,
    swap_used: u64,
    disk_total: u64,
    disk_used: u64,
    disk_usage_percent: f32,
    disk_read_bps: u64,
    disk_write_bps: u64,
    disks: Vec<Value>,
    net_rx_bps: u64,
    net_tx_bps: u64,
    net_total_rx: u64,
    net_total_tx: u64,
    network_interfaces: Vec<Value>,
    network_addresses: Vec<String>,
    history: Vec<Value>,
}

struct HostTelemetryState {
    sys: sysinfo::System,
    networks: sysinfo::Networks,
    disks: sysinfo::Disks,
    last_sample_at: Option<Instant>,
    last_list_refresh_at: Instant,
    prev_net_rx_total: u64,
    prev_net_tx_total: u64,
    prev_disk_read_total: u64,
    prev_disk_write_total: u64,
    history: VecDeque<Value>,
    latest: Option<TelemetrySnapshot>,
}

impl HostTelemetryState {
    fn new() -> Self {
        let mut sys = sysinfo::System::new();
        sys.refresh_cpu();
        sys.refresh_memory();
        let networks = sysinfo::Networks::new_with_refreshed_list();
        let disks = sysinfo::Disks::new_with_refreshed_list();
        let (net_rx, net_tx) = sum_non_loopback_network_totals(&networks);
        let (disk_r, disk_w) = read_cumulative_disk_io_bytes();
        Self {
            sys,
            networks,
            disks,
            last_sample_at: None,
            last_list_refresh_at: Instant::now(),
            prev_net_rx_total: net_rx,
            prev_net_tx_total: net_tx,
            prev_disk_read_total: disk_r,
            prev_disk_write_total: disk_w,
            history: VecDeque::with_capacity(TELEMETRY_HISTORY_CAPACITY),
            latest: None,
        }
    }
}

fn compute_rate_bps(prev: u64, curr: u64, elapsed_secs: f64) -> u64 {
    if curr <= prev || elapsed_secs < 0.05 {
        return 0;
    }
    (((curr - prev) as f64) / elapsed_secs).round() as u64
}

fn is_loopback_iface_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "lo" || lower == "lo0" || lower.starts_with("loopback")
}

fn sum_non_loopback_network_totals(networks: &sysinfo::Networks) -> (u64, u64) {
    let mut rx = 0u64;
    let mut tx = 0u64;
    for (name, data) in networks.list() {
        if is_loopback_iface_name(name) {
            continue;
        }
        rx = rx.saturating_add(data.total_received());
        tx = tx.saturating_add(data.total_transmitted());
    }
    (rx, tx)
}

fn is_primary_linux_block_dev(name: &str) -> bool {
    if let Some(rest) = name.strip_prefix("nvme") {
        if let Some((ctrl, ns)) = rest.split_once('n') {
            return !ctrl.is_empty()
                && ctrl.chars().all(|c| c.is_ascii_digit())
                && !ns.is_empty()
                && ns.chars().all(|c| c.is_ascii_digit());
        }
        return false;
    }
    if let Some(rest) = name.strip_prefix("mmcblk") {
        return !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
    }
    for prefix in ["xvd", "vd", "sd", "hd"] {
        if let Some(rest) = name.strip_prefix(prefix) {
            return !rest.is_empty() && rest.chars().all(|c| c.is_ascii_lowercase());
        }
    }
    false
}

fn parse_linux_proc_diskstats(content: &str) -> (u64, u64) {
    let mut primary_read = 0u64;
    let mut primary_write = 0u64;
    let mut found_primary = false;
    let mut md_read = 0u64;
    let mut md_write = 0u64;

    for line in content.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 {
            continue;
        }
        let dev = cols[2];
        let Ok(sectors_read) = cols[5].parse::<u64>() else {
            continue;
        };
        let Ok(sectors_written) = cols[9].parse::<u64>() else {
            continue;
        };
        if is_primary_linux_block_dev(dev) {
            found_primary = true;
            primary_read = primary_read.saturating_add(sectors_read.saturating_mul(512));
            primary_write = primary_write.saturating_add(sectors_written.saturating_mul(512));
        } else if let Some(rest) = dev.strip_prefix("md") {
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                md_read = md_read.saturating_add(sectors_read.saturating_mul(512));
                md_write = md_write.saturating_add(sectors_written.saturating_mul(512));
            }
        }
    }

    if found_primary {
        (primary_read, primary_write)
    } else {
        (md_read, md_write)
    }
}

fn read_cumulative_disk_io_bytes() -> (u64, u64) {
    #[cfg(target_os = "linux")]
    {
        if let Ok(content) = std::fs::read_to_string("/proc/diskstats") {
            return parse_linux_proc_diskstats(&content);
        }
    }
    (0, 0)
}

fn collect_network_interfaces_and_ips(
    networks: &sysinfo::Networks,
) -> (Vec<String>, Vec<Value>) {
    let mut all_ips = Vec::new();
    let mut iface_ips_map: HashMap<String, Vec<String>> = HashMap::new();
    for iface in default_net::get_interfaces() {
        let mut ips = Vec::new();
        for ipv4 in iface.ipv4 {
            let ip = ipv4.addr;
            if !ip.is_loopback() && !ip.is_unspecified() {
                let s = ip.to_string();
                if !all_ips.contains(&s) {
                    all_ips.push(s.clone());
                }
                if !ips.contains(&s) {
                    ips.push(s);
                }
            }
        }
        if !ips.is_empty() {
            iface_ips_map.insert(iface.name.clone(), ips);
        }
    }

    let mut rows: Vec<(bool, u64, String, Value)> = Vec::new();
    for (name, data) in networks.list() {
        if is_loopback_iface_name(name) {
            continue;
        }
        let ips = iface_ips_map.remove(name).unwrap_or_default();
        let rx = data.total_received();
        let tx = data.total_transmitted();
        if ips.is_empty() && rx == 0 && tx == 0 {
            continue;
        }
        rows.push((
            ips.is_empty(),
            rx.saturating_add(tx),
            name.clone(),
            json!({
                "name": name,
                "ips": ips,
                "rx_bytes": rx,
                "tx_bytes": tx,
            }),
        ));
    }
    for (name, ips) in iface_ips_map {
        if is_loopback_iface_name(&name) {
            continue;
        }
        rows.push((
            false,
            0,
            name.clone(),
            json!({
                "name": name,
                "ips": ips,
                "rx_bytes": 0,
                "tx_bytes": 0,
            }),
        ));
    }
    rows.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    let list = rows.into_iter().take(12).map(|(_, _, _, v)| v).collect();
    (all_ips, list)
}

fn collect_mounted_disks_summary(disks: &mut sysinfo::Disks) -> (u64, u64, f32, Vec<Value>) {
    for d in &mut *disks {
        d.refresh();
    }
    struct RawMount {
        dev_name: String,
        mount_point: String,
        fs_type: String,
        total: u64,
        avail: u64,
        is_removable: bool,
    }
    let mut candidates = Vec::new();
    for d in &*disks {
        let total = d.total_space();
        if total == 0 {
            continue;
        }
        let mount_str = d.mount_point().to_string_lossy().into_owned();
        if mount_str.starts_with("/proc")
            || mount_str.starts_with("/sys")
            || mount_str.starts_with("/dev")
            || mount_str.starts_with("/run/user")
            || mount_str.starts_with("/var/lib/docker")
            || mount_str.starts_with("/snap/")
        {
            continue;
        }
        let fs_type = d.file_system().to_string_lossy().into_owned();
        let fs_lower = fs_type.to_ascii_lowercase();
        if matches!(
            fs_lower.as_str(),
            "tmpfs"
                | "devtmpfs"
                | "squashfs"
                | "overlay"
                | "proc"
                | "sysfs"
                | "cgroup2"
                | "autofs"
                | "efivarfs"
                | "nsfs"
                | "tracefs"
        ) {
            continue;
        }
        candidates.push(RawMount {
            dev_name: d.name().to_string_lossy().into_owned(),
            mount_point: mount_str,
            fs_type,
            total,
            avail: d.available_space().min(total),
            is_removable: d.is_removable(),
        });
    }
    candidates.sort_by(|a, b| {
        a.mount_point
            .len()
            .cmp(&b.mount_point.len())
            .then_with(|| a.mount_point.cmp(&b.mount_point))
    });

    let mut seen_volumes: HashMap<(String, u64), usize> = HashMap::new();
    let mut grouped: Vec<(RawMount, Vec<String>)> = Vec::new();
    let mut agg_total = 0u64;
    let mut agg_used = 0u64;

    for m in candidates {
        let used = m.total.saturating_sub(m.avail);
        if !m.dev_name.is_empty() {
            let key = (m.dev_name.clone(), m.total);
            if let Some(&idx) = seen_volumes.get(&key) {
                if grouped[idx].1.len() < 3 && !grouped[idx].1.contains(&m.mount_point) {
                    grouped[idx].1.push(m.mount_point);
                }
                continue;
            }
            seen_volumes.insert(key, grouped.len());
        }
        agg_total = agg_total.saturating_add(m.total);
        agg_used = agg_used.saturating_add(used);
        grouped.push((m, Vec::new()));
    }

    let overall_pct = if agg_total > 0 {
        ((agg_used as f64 / agg_total as f64) * 100.0) as f32
    } else {
        0.0
    };

    let items: Vec<Value> = grouped
        .into_iter()
        .take(10)
        .map(|(m, submounts)| {
            let used = m.total.saturating_sub(m.avail);
            let pct = if m.total > 0 {
                ((used as f64 / m.total as f64) * 100.0) as f32
            } else {
                0.0
            };
            json!({
                "name": m.dev_name,
                "mount_point": m.mount_point,
                "submounts": submounts,
                "fs_type": m.fs_type,
                "total_bytes": m.total,
                "used_bytes": used,
                "available_bytes": m.avail,
                "usage_percent": (pct * 10.0).round() / 10.0,
                "is_removable": m.is_removable,
            })
        })
        .collect();

    (
        agg_total,
        agg_used,
        (overall_pct * 10.0).round() / 10.0,
        items,
    )
}

fn sample_host_telemetry(min_interval_ms: u128) -> TelemetrySnapshot {
    let mut st = HOST_TELEMETRY.lock().unwrap();
    let now = Instant::now();
    if let (Some(prev_at), Some(cached)) = (st.last_sample_at, st.latest.as_ref()) {
        if now.duration_since(prev_at).as_millis() < min_interval_ms {
            return cached.clone();
        }
    }

    let elapsed_secs = st
        .last_sample_at
        .map(|t| now.duration_since(t).as_secs_f64())
        .unwrap_or(0.0);
    st.last_sample_at = Some(now);

    if now.duration_since(st.last_list_refresh_at) >= Duration::from_secs(15) {
        st.networks.refresh_list();
        st.disks.refresh_list();
        st.last_list_refresh_at = now;
    }

    st.sys.refresh_cpu();
    st.sys.refresh_memory();
    st.networks.refresh();

    let cpus = st.sys.cpus();
    let cpu_brand = cpus
        .first()
        .map(|c| c.brand().trim().to_owned())
        .unwrap_or_default();
    let cpu_cores = cpus.len().max(num_cpus::get());
    let cpu_physical_cores = st.sys.physical_core_count().unwrap_or(cpu_cores);
    let cpu_frequency_mhz = cpus.first().map(|c| c.frequency()).unwrap_or(0);
    let cpu_per_core: Vec<f32> = cpus
        .iter()
        .map(|c| (c.cpu_usage() * 10.0).round() / 10.0)
        .collect();
    let avg_cpu = if cpus.is_empty() {
        0.0
    } else {
        let raw = cpus.iter().map(|c| c.cpu_usage()).sum::<f32>() / (cpus.len() as f32);
        (raw * 10.0).round() / 10.0
    };

    let os_desc = format!(
        "{} {}",
        st.sys.distribution_id(),
        st.sys.long_os_version().unwrap_or_default()
    )
    .trim()
    .to_owned();
    let kernel_version = st.sys.kernel_version().unwrap_or_default();
    let uptime_secs = st.sys.uptime();
    let boot_time_unix = st.sys.boot_time();
    let load = st.sys.load_average();

    let mem_total = st.sys.total_memory();
    let mem_used = st.sys.used_memory();
    let mem_available = st.sys.available_memory();
    let swap_total = st.sys.total_swap();
    let swap_used = st.sys.used_swap();

    let (net_rx_total, net_tx_total) = sum_non_loopback_network_totals(&st.networks);
    let net_rx_bps = compute_rate_bps(st.prev_net_rx_total, net_rx_total, elapsed_secs);
    let net_tx_bps = compute_rate_bps(st.prev_net_tx_total, net_tx_total, elapsed_secs);
    st.prev_net_rx_total = net_rx_total;
    st.prev_net_tx_total = net_tx_total;

    let (disk_read_bps, disk_write_bps) = {
        #[cfg(target_os = "linux")]
        {
            let (dr, dw) = read_cumulative_disk_io_bytes();
            let r_bps = compute_rate_bps(st.prev_disk_read_total, dr, elapsed_secs);
            let w_bps = compute_rate_bps(st.prev_disk_write_total, dw, elapsed_secs);
            st.prev_disk_read_total = dr;
            st.prev_disk_write_total = dw;
            (r_bps, w_bps)
        }
        #[cfg(not(target_os = "linux"))]
        {
            st.sys.refresh_processes_specifics(
                sysinfo::ProcessRefreshKind::new().with_disk_usage(),
            );
            let mut delta_r = 0u64;
            let mut delta_w = 0u64;
            for p in st.sys.processes().values() {
                let du = p.disk_usage();
                delta_r = delta_r.saturating_add(du.read_bytes);
                delta_w = delta_w.saturating_add(du.written_bytes);
            }
            if elapsed_secs >= 0.05 {
                (
                    ((delta_r as f64) / elapsed_secs).round() as u64,
                    ((delta_w as f64) / elapsed_secs).round() as u64,
                )
            } else {
                (0, 0)
            }
        }
    };

    let (disk_total, disk_used, disk_usage_percent, disks) =
        collect_mounted_disks_summary(&mut st.disks);
    let (network_addresses, network_interfaces) =
        collect_network_interfaces_and_ips(&st.networks);

    let mem_pct = if mem_total > 0 {
        (((mem_used as f64 / mem_total as f64) * 1000.0).round() / 10.0) as f32
    } else {
        0.0
    };
    let swap_pct = if swap_total > 0 {
        (((swap_used as f64 / swap_total as f64) * 1000.0).round() / 10.0) as f32
    } else {
        0.0
    };
    let ts_unix = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let point = json!({
        "ts": ts_unix,
        "cpu": avg_cpu,
        "mem": mem_pct,
        "swap": swap_pct,
        "disk_pct": disk_usage_percent,
        "disk_r": disk_read_bps,
        "disk_w": disk_write_bps,
        "net_rx": net_rx_bps,
        "net_tx": net_tx_bps,
    });
    if st.history.len() >= TELEMETRY_HISTORY_CAPACITY {
        st.history.pop_front();
    }
    st.history.push_back(point);
    let history: Vec<Value> = st.history.iter().cloned().collect();

    let snap = TelemetrySnapshot {
        cpu_brand,
        cpu_cores,
        cpu_physical_cores,
        cpu_frequency_mhz,
        cpu_usage_percent: avg_cpu,
        cpu_per_core,
        os_desc,
        kernel_version,
        uptime_secs,
        boot_time_unix,
        load_one: (load.one * 100.0).round() / 100.0,
        load_five: (load.five * 100.0).round() / 100.0,
        load_fifteen: (load.fifteen * 100.0).round() / 100.0,
        mem_total,
        mem_used,
        mem_available,
        swap_total,
        swap_used,
        disk_total,
        disk_used,
        disk_usage_percent,
        disk_read_bps,
        disk_write_bps,
        disks,
        net_rx_bps,
        net_tx_bps,
        net_total_rx: net_rx_total,
        net_total_tx: net_tx_total,
        network_interfaces,
        network_addresses,
        history,
    };
    st.latest = Some(snap.clone());
    snap
}

fn maybe_background_sample_telemetry() {
    let should_sample = {
        let st = HOST_TELEMETRY.lock().unwrap();
        match st.last_sample_at {
            None => true,
            Some(prev) => prev.elapsed().as_millis() >= TELEMETRY_BG_SAMPLE_MS,
        }
    };
    if should_sample {
        let _ = sample_host_telemetry(TELEMETRY_BG_SAMPLE_MS);
    }
}

fn build_permissions_json() -> Value {
    json!({
        "keyboard": super::Connection::is_permission_enabled_locally(keys::OPTION_ENABLE_KEYBOARD),
        "clipboard": super::Connection::is_permission_enabled_locally(keys::OPTION_ENABLE_CLIPBOARD),
        "terminal": super::Connection::is_permission_enabled_locally(keys::OPTION_ENABLE_TERMINAL),
        "file_transfer": super::Connection::is_permission_enabled_locally(keys::OPTION_ENABLE_FILE_TRANSFER),
        "remote_restart": super::Connection::is_permission_enabled_locally(keys::OPTION_ENABLE_REMOTE_RESTART),
    })
}

fn list_web_sessions_json(current_sess: &WebSession) -> Vec<Value> {
    WEB_SESSIONS
        .lock()
        .unwrap()
        .values()
        .map(|s| {
            json!({
                "id": &s.id[..12],
                "ip": s.ip.to_string(),
                "auth_kind": s.auth_kind,
                "created_at": s.created_at_unix,
                "current": constant_time_str_eq(&s.id, &current_sess.id),
            })
        })
        .collect()
}

impl TelemetrySnapshot {
    fn insert_metrics_fields(&self, map: &mut serde_json::Map<String, Value>) {
        map.insert("uptime_secs".to_owned(), json!(self.uptime_secs));
        map.insert("boot_time_unix".to_owned(), json!(self.boot_time_unix));
        map.insert(
            "load_avg".to_owned(),
            json!({
                "one": self.load_one,
                "five": self.load_five,
                "fifteen": self.load_fifteen,
            }),
        );
        map.insert("cpu_usage_percent".to_owned(), json!(self.cpu_usage_percent));
        map.insert("cpu_per_core".to_owned(), json!(self.cpu_per_core));
        map.insert("memory_total_bytes".to_owned(), json!(self.mem_total));
        map.insert("memory_used_bytes".to_owned(), json!(self.mem_used));
        map.insert("memory_available_bytes".to_owned(), json!(self.mem_available));
        map.insert("swap_total_bytes".to_owned(), json!(self.swap_total));
        map.insert("swap_used_bytes".to_owned(), json!(self.swap_used));
        map.insert("disk_total_bytes".to_owned(), json!(self.disk_total));
        map.insert("disk_used_bytes".to_owned(), json!(self.disk_used));
        map.insert("disk_usage_percent".to_owned(), json!(self.disk_usage_percent));
        map.insert("disk_read_bps".to_owned(), json!(self.disk_read_bps));
        map.insert("disk_write_bps".to_owned(), json!(self.disk_write_bps));
        map.insert("disks".to_owned(), json!(self.disks));
        map.insert("net_rx_bps".to_owned(), json!(self.net_rx_bps));
        map.insert("net_tx_bps".to_owned(), json!(self.net_tx_bps));
        map.insert("net_total_rx_bytes".to_owned(), json!(self.net_total_rx));
        map.insert("net_total_tx_bytes".to_owned(), json!(self.net_total_tx));
        map.insert("network_interfaces".to_owned(), json!(self.network_interfaces));
        map.insert("network_addresses".to_owned(), json!(self.network_addresses));
        map.insert("metrics_history".to_owned(), json!(self.history));
    }
}

async fn handle_host_info(stream: &mut TcpStream, current_sess: &WebSession) -> ResultType<()> {
    let snap = sample_host_telemetry(TELEMETRY_MIN_SAMPLE_MS);

    let (displays_raw, primary_display) = super::display_service::update_get_sync_displays_on_login()
        .await
        .unwrap_or_else(|_| (Vec::new(), 0));
    let displays: Vec<Value> = displays_raw
        .iter()
        .map(|d| {
            json!({
                "x": d.x,
                "y": d.y,
                "width": d.width,
                "height": d.height,
                "name": d.name,
                "online": d.online,
            })
        })
        .collect();

    let access_mode = {
        let m = Config::get_option(keys::OPTION_ACCESS_MODE);
        if m.is_empty() {
            "custom".to_owned()
        } else {
            m
        }
    };
    let verification_method = {
        let m = Config::get_option(keys::OPTION_VERIFICATION_METHOD);
        if m.is_empty() {
            "use-both-passwords".to_owned()
        } else {
            m
        }
    };

    let web_sessions = list_web_sessions_json(current_sess);

    let home_dir = hbb_common::directories_next::UserDirs::new()
        .map(|u| u.home_dir().to_string_lossy().into_owned())
        .unwrap_or_default();

    let mut payload = serde_json::Map::with_capacity(44);
    payload.insert("hostname".to_owned(), json!(crate::common::whoami_hostname()));
    payload.insert("version".to_owned(), json!(crate::VERSION));
    payload.insert("os".to_owned(), json!(snap.os_desc));
    payload.insert("kernel_version".to_owned(), json!(snap.kernel_version));
    payload.insert("arch".to_owned(), json!(std::env::consts::ARCH));
    payload.insert("username".to_owned(), json!(crate::platform::get_active_username()));
    payload.insert("cpu_brand".to_owned(), json!(snap.cpu_brand));
    payload.insert("cpu_cores".to_owned(), json!(snap.cpu_cores));
    payload.insert("cpu_physical_cores".to_owned(), json!(snap.cpu_physical_cores));
    payload.insert("cpu_frequency_mhz".to_owned(), json!(snap.cpu_frequency_mhz));
    snap.insert_metrics_fields(&mut payload);
    payload.insert(
        "direct_server_enabled".to_owned(),
        json!(option2bool(
            OPTION_DIRECT_SERVER,
            &Config::get_option(OPTION_DIRECT_SERVER)
        )),
    );
    payload.insert("direct_port".to_owned(), json!(crate::common::get_direct_port()));
    payload.insert("web_admin_port".to_owned(), json!(crate::common::get_web_admin_port()));
    payload.insert("access_mode".to_owned(), json!(access_mode));
    payload.insert("verification_method".to_owned(), json!(verification_method));
    payload.insert(
        "temporary_password_enabled".to_owned(),
        json!(password::temporary_enabled()),
    );
    payload.insert(
        "requires_2fa".to_owned(),
        json!(crate::auth_2fa::get_2fa(None).is_some()),
    );
    payload.insert("permissions".to_owned(), build_permissions_json());
    payload.insert("displays".to_owned(), json!(displays));
    payload.insert("primary_display".to_owned(), json!(primary_display));
    payload.insert(
        "native_sessions".to_owned(),
        json!(super::connection::list_active_native_sessions()),
    );
    payload.insert("web_sessions".to_owned(), json!(web_sessions));
    payload.insert("home_dir".to_owned(), json!(home_dir));
    let blocked_nets_csv = Config::get_option(keys::OPTION_BLOCKED_NETWORKS);
    let live_nets = crate::network_access::collect_live_iface_networks();
    let net_entries =
        crate::network_access::build_network_access_entries(&live_nets, &blocked_nets_csv);
    payload.insert("blocked_networks".to_owned(), json!(blocked_nets_csv));
    payload.insert("detected_networks".to_owned(), json!(net_entries));

    write_json_response(stream, 200, &[], Value::Object(payload)).await
}

async fn handle_host_metrics(stream: &mut TcpStream, current_sess: &WebSession) -> ResultType<()> {
    let snap = sample_host_telemetry(TELEMETRY_MIN_SAMPLE_MS);
    let access_mode = {
        let m = Config::get_option(keys::OPTION_ACCESS_MODE);
        if m.is_empty() {
            "custom".to_owned()
        } else {
            m
        }
    };
    let mut payload = serde_json::Map::with_capacity(28);
    snap.insert_metrics_fields(&mut payload);
    payload.insert("access_mode".to_owned(), json!(access_mode));
    payload.insert(
        "temporary_password_enabled".to_owned(),
        json!(password::temporary_enabled()),
    );
    payload.insert("permissions".to_owned(), build_permissions_json());
    payload.insert(
        "native_sessions".to_owned(),
        json!(super::connection::list_active_native_sessions()),
    );
    payload.insert(
        "web_sessions".to_owned(),
        json!(list_web_sessions_json(current_sess)),
    );
    write_json_response(stream, 200, &[], Value::Object(payload)).await
}

#[derive(Deserialize, Default)]
struct RebootHostReq {
    #[serde(default)]
    confirm: bool,
    #[serde(default)]
    step: u8,
}

fn validate_reboot_request(
    remote_restart_allowed: bool,
    req: &RebootHostReq,
) -> Result<(), (u16, &'static str)> {
    if !remote_restart_allowed {
        return Err((
            403,
            "主机当前未开启远程重启权限（处于仅查看模式或安全设置已禁用远程重启）",
        ));
    }
    if !req.confirm || req.step != 2 {
        return Err((400, "远程重启操作必须完成二次确认"));
    }
    Ok(())
}

fn execute_system_reboot() {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        match system_shutdown::reboot() {
            Ok(_) => {
                log::info!("System reboot initiated via system_shutdown::reboot()");
                return;
            }
            Err(e) => {
                log::warn!("system_shutdown::reboot() returned error: {}", e);
            }
        }
        #[cfg(target_os = "linux")]
        {
            if let Ok(status) = std::process::Command::new("systemctl").arg("reboot").status() {
                if status.success() {
                    log::info!("System reboot initiated via systemctl reboot");
                    return;
                }
            }
        }
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        match system_shutdown::force_reboot() {
            Ok(_) => log::info!("System reboot initiated via system_shutdown::force_reboot()"),
            Err(e) => log::error!("Failed to reboot host: {}", e),
        }
    }
}

async fn handle_host_reboot(
    stream: &mut TcpStream,
    peer_ip: IpAddr,
    body: &[u8],
) -> ResultType<()> {
    let Ok(req) = serde_json::from_slice::<RebootHostReq>(body) else {
        return write_json_response(stream, 400, &[], json!({ "error": "Invalid JSON" })).await;
    };
    let can_restart =
        super::Connection::is_permission_enabled_locally(keys::OPTION_ENABLE_REMOTE_RESTART);
    if let Err((code, msg)) = validate_reboot_request(can_restart, &req) {
        return write_json_response(stream, code, &[], json!({ "error": msg })).await;
    }

    log::warn!(
        "Host reboot requested and confirmed (2-step) via Web Management Console from {}",
        peer_ip
    );
    write_json_response(
        stream,
        200,
        &[],
        json!({
            "ok": true,
            "message": "已向主机下发重启指令，系统即将重新启动",
        }),
    )
    .await?;

    std::thread::Builder::new()
        .name("web-admin-reboot".to_owned())
        .spawn(|| {
            std::thread::sleep(Duration::from_millis(600));
            execute_system_reboot();
        })
        .ok();
    Ok(())
}

#[derive(Deserialize, Default)]
struct WebTerminalExecReq {
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    stdin: String,
    #[serde(default)]
    timeout_secs: u32,
    #[serde(default)]
    max_output_bytes: u32,
}

async fn handle_web_terminal_exec(stream: &mut TcpStream, body: &[u8]) -> ResultType<()> {
    if !super::Connection::is_permission_enabled_locally(keys::OPTION_ENABLE_TERMINAL) {
        return write_json_response(
            stream,
            403,
            &[],
            json!({ "error": "No permission of terminal" }),
        )
        .await;
    }
    let Ok(req) = serde_json::from_slice::<WebTerminalExecReq>(body) else {
        return write_json_response(stream, 400, &[], json!({ "error": "Invalid JSON" })).await;
    };
    if req.command.trim().is_empty() {
        return write_json_response(stream, 400, &[], json!({ "error": "Empty command" })).await;
    }
    let user_token = match super::connection::resolve_web_terminal_user_token().await {
        Ok(tok) => tok,
        Err(msg) => {
            return write_json_response(stream, 403, &[], json!({ "error": msg })).await;
        }
    };

    let mut pb_req = ExecTerminal::new();
    pb_req.request_id = random_hex(8);
    pb_req.command = req.command;
    pb_req.args = req.args;
    pb_req.cwd = req.cwd;
    pb_req.env = req.env;
    pb_req.stdin_data = Bytes::from(req.stdin.into_bytes());
    pb_req.timeout_secs = req.timeout_secs;
    pb_req.max_output_bytes = req.max_output_bytes;

    let res = tokio::task::spawn_blocking(move || {
        super::terminal_exec::execute_command(pb_req, user_token)
    })
    .await?;

    let status = if res.error.is_empty() { 200 } else { 400 };
    write_json_response(
        stream,
        status,
        &[],
        json!({
            "ok": res.error.is_empty() && res.exit_code == 0 && !res.timed_out,
            "exit_code": res.exit_code,
            "timed_out": res.timed_out,
            "truncated": res.truncated,
            "duration_ms": res.duration_ms,
            "stdout": String::from_utf8_lossy(&res.stdout_data),
            "stderr": String::from_utf8_lossy(&res.stderr_data),
            "error": res.error,
        }),
    )
    .await
}

struct TempMonitorSubGuard {
    server: ServerPtr,
    conn_inner: ConnInner,
}

impl Drop for TempMonitorSubGuard {
    fn drop(&mut self) {
        self.server.write().unwrap().remove_connection(&self.conn_inner);
    }
}

async fn handle_web_desktop_screenshot(
    stream: &mut TcpStream,
    head: &ParsedHttpHead,
    server: ServerPtr,
) -> ResultType<()> {
    let (displays, primary_idx) = super::display_service::update_get_sync_displays_on_login()
        .await
        .unwrap_or_else(|_| (Vec::new(), 0));
    if displays.is_empty() {
        return write_json_response(
            stream,
            503,
            &[],
            json!({ "error": "No online displays available" }),
        )
        .await;
    }
    let display_idx = head
        .query
        .get("display")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(primary_idx)
        .min(displays.len() - 1);
    let fmt = match head
        .query
        .get("format")
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => ScreenshotFormat::SCREENSHOT_PNG,
        _ => ScreenshotFormat::SCREENSHOT_JPEG,
    };
    let quality = head
        .query
        .get("quality")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(80)
        .clamp(10, 100);
    let max_width = head
        .query
        .get("max_width")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(0);
    let max_height = head
        .query
        .get("max_height")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(0);

    let (tx_svc, mut rx_svc) = mpsc::unbounded_channel::<(tokio::time::Instant, Arc<Message>)>();
    let (tx_vid, _rx_vid) = mpsc::unbounded_channel::<(tokio::time::Instant, Arc<Message>)>();
    let conn_id = server.write().unwrap().get_new_id();
    let conn_inner = ConnInner::new(conn_id, Some(tx_svc.clone()), Some(tx_vid));
    {
        let mut srv = server.write().unwrap();
        srv.try_add_monitor_service(display_idx);
        let noperms = vec![super::audio_service::NAME];
        srv.add_monitor_connection(conn_inner.clone(), &noperms, display_idx);
    }
    let _sub_guard = TempMonitorSubGuard {
        server: server.clone(),
        conn_inner,
    };

    let sid = random_hex(8);
    super::video_service::set_take_screenshot_with_options(
        super::video_service::VideoSource::Monitor,
        display_idx,
        sid.clone(),
        tx_svc,
        super::video_service::ScreenshotOptions {
            format: fmt,
            quality,
            max_width,
            max_height,
        },
    );
    super::video_service::refresh();
    server.read().unwrap().set_video_service_opt(
        Some((super::video_service::VideoSource::Monitor, display_idx)),
        super::video_service::OPTION_REFRESH,
        super::service::SERVICE_OPTION_VALUE_TRUE,
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            return write_json_response(
                stream,
                504,
                &[],
                json!({ "error": "Timed out capturing screenshot" }),
            )
            .await;
        }
        let Ok(Some((_, msg))) = tokio::time::timeout(rem, rx_svc.recv()).await else {
            return write_json_response(
                stream,
                504,
                &[],
                json!({ "error": "Timed out capturing screenshot" }),
            )
            .await;
        };
        if let Some(message::Union::ScreenshotResponse(resp)) = &msg.union {
            if resp.sid == sid {
                if !resp.msg.is_empty() || resp.data.is_empty() {
                    return write_json_response(
                        stream,
                        500,
                        &[],
                        json!({ "error": resp.msg }),
                    )
                    .await;
                }
                let mime = match resp.format.enum_value().unwrap_or(fmt) {
                    ScreenshotFormat::SCREENSHOT_PNG => "image/png",
                    ScreenshotFormat::SCREENSHOT_JPEG => "image/jpeg",
                };
                return write_http_response(
                    stream,
                    200,
                    "OK",
                    mime,
                    &[
                        ("X-Image-Width", resp.width.to_string()),
                        ("X-Image-Height", resp.height.to_string()),
                    ],
                    &resp.data,
                )
                .await;
            }
        }
    }
}

#[derive(Deserialize)]
struct DisconnectReq {
    kind: String,
    #[serde(default)]
    conn_id: i32,
    #[serde(default)]
    session_id: String,
}

async fn handle_disconnect_session(
    stream: &mut TcpStream,
    current_sess: &WebSession,
    body: &[u8],
) -> ResultType<()> {
    let Ok(req) = serde_json::from_slice::<DisconnectReq>(body) else {
        return write_json_response(stream, 400, &[], json!({ "error": "Invalid request" })).await;
    };
    if req.kind == "native" {
        let ok = super::connection::close_active_native_session(req.conn_id);
        return write_json_response(stream, 200, &[], json!({ "ok": ok })).await;
    } else if req.kind == "web" && !req.session_id.is_empty() {
        let removed = {
            let mut sessions = WEB_SESSIONS.lock().unwrap();
            let target = sessions
                .keys()
                .find(|k| {
                    k.starts_with(&req.session_id) && !constant_time_str_eq(k, &current_sess.id)
                })
                .cloned();
            target.and_then(|k| sessions.remove(&k)).is_some()
        };
        return write_json_response(stream, 200, &[], json!({ "ok": removed })).await;
    }
    write_json_response(stream, 400, &[], json!({ "error": "Unknown session kind" })).await
}

async fn handle_rotate_temp_password(stream: &mut TcpStream) -> ResultType<()> {
    if !password::temporary_enabled()
        || !super::Connection::is_permission_enabled_locally(keys::OPTION_ENABLE_KEYBOARD)
    {
        return write_json_response(
            stream,
            403,
            &[],
            json!({ "error": "主机未启用临时密码或当前处于只读模式" }),
        )
        .await;
    }
    password::update_temporary_password();
    write_json_response(stream, 200, &[], json!({ "ok": true })).await
}

async fn handle_lock_screen(stream: &mut TcpStream) -> ResultType<()> {
    if !super::Connection::is_permission_enabled_locally(keys::OPTION_ENABLE_KEYBOARD) {
        return write_json_response(
            stream,
            403,
            &[],
            json!({ "error": "主机当前禁止远程键鼠操作" }),
        )
        .await;
    }
    tokio::task::spawn_blocking(|| {
        let mut ke = KeyEvent::new();
        ke.mode = KeyboardMode::Legacy.into();
        ke.down = true;
        ke.set_control_key(ControlKey::LockScreen);
        super::input_service::handle_key(&ke);
    })
    .await
    .ok();
    write_json_response(stream, 200, &[], json!({ "ok": true })).await
}

// --- File Manager Endpoints (Gated on OPTION_ENABLE_FILE_TRANSFER) ---

fn check_fs_permission() -> Result<(), (u16, &'static str)> {
    if !super::Connection::is_permission_enabled_locally(keys::OPTION_ENABLE_FILE_TRANSFER) {
        Err((403, "No permission of file transfer"))
    } else {
        Ok(())
    }
}

fn resolve_default_dir(requested: &str) -> PathBuf {
    let trimmed = requested.trim();
    if !trimmed.is_empty() {
        return PathBuf::from(trimmed);
    }
    hbb_common::directories_next::UserDirs::new()
        .map(|u| u.home_dir().to_path_buf())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")))
}

fn validate_child_entry_name(name: &str) -> Result<&str, &'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return Err("Invalid file or directory name");
    }
    Ok(trimmed)
}

async fn handle_fs_list(stream: &mut TcpStream, head: &ParsedHttpHead) -> ResultType<()> {
    if let Err((code, msg)) = check_fs_permission() {
        return write_json_response(stream, code, &[], json!({ "error": msg })).await;
    }
    let req_path = head.query.get("path").map(String::as_str).unwrap_or("");
    let dir = resolve_default_dir(req_path);
    let result = tokio::task::spawn_blocking(move || -> ResultType<Value> {
        let canon = std::fs::canonicalize(&dir).unwrap_or(dir);
        let rd = std::fs::read_dir(&canon)?;
        let mut entries = Vec::new();
        for item in rd.flatten() {
            let meta = match item.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            let name = item.file_name().to_string_lossy().into_owned();
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            entries.push((
                !meta.is_dir(),
                name.to_lowercase(),
                json!({
                    "name": name,
                    "path": item.path().to_string_lossy(),
                    "is_dir": meta.is_dir(),
                    "size": meta.len(),
                    "modified": modified,
                }),
            ));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let list: Vec<Value> = entries.into_iter().map(|(_, _, v)| v).collect();
        Ok(json!({
            "path": canon.to_string_lossy(),
            "entries": list,
        }))
    })
    .await?;

    match result {
        Ok(payload) => write_json_response(stream, 200, &[], payload).await,
        Err(err) => {
            write_json_response(stream, 400, &[], json!({ "error": err.to_string() })).await
        }
    }
}

async fn handle_fs_download(stream: &mut TcpStream, head: &ParsedHttpHead) -> ResultType<()> {
    if let Err((code, msg)) = check_fs_permission() {
        return write_json_response(stream, code, &[], json!({ "error": msg })).await;
    }
    let Some(path_str) = head.query.get("path").filter(|p| !p.trim().is_empty()) else {
        return write_json_response(stream, 400, &[], json!({ "error": "Missing path" })).await;
    };
    let path = PathBuf::from(path_str);
    let meta = match tokio::fs::metadata(&path).await {
        Ok(m) if m.is_file() => m,
        _ => {
            return write_json_response(stream, 404, &[], json!({ "error": "File not found" }))
                .await
        }
    };
    let filename = path
        .file_name()
        .map(|s| s.to_string_lossy().replace('"', "_"))
        .unwrap_or_else(|| "download.bin".to_owned());
    let mut file = tokio::fs::File::open(&path).await?;
    let disp = format!("attachment; filename=\"{}\"", filename);
    let hdr = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: application/octet-stream\r\n\
         Content-Length: {}\r\n\
         Content-Disposition: {}\r\n\
         Connection: close\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\r\n",
        meta.len(),
        disp
    );
    stream.write_all(hdr.as_bytes()).await?;
    tokio::io::copy(&mut file, stream).await?;
    stream.flush().await?;
    Ok(())
}

#[derive(Deserialize)]
struct FsMkdirReq {
    dir: String,
    name: String,
}

async fn handle_fs_mkdir(stream: &mut TcpStream, body: &[u8]) -> ResultType<()> {
    if let Err((code, msg)) = check_fs_permission() {
        return write_json_response(stream, code, &[], json!({ "error": msg })).await;
    }
    let Ok(req) = serde_json::from_slice::<FsMkdirReq>(body) else {
        return write_json_response(stream, 400, &[], json!({ "error": "Invalid JSON" })).await;
    };
    let name = match validate_child_entry_name(&req.name) {
        Ok(n) => n.to_owned(),
        Err(msg) => return write_json_response(stream, 400, &[], json!({ "error": msg })).await,
    };
    let target = resolve_default_dir(&req.dir).join(name);
    match tokio::fs::create_dir(&target).await {
        Ok(()) => write_json_response(stream, 200, &[], json!({ "ok": true })).await,
        Err(e) => write_json_response(stream, 400, &[], json!({ "error": e.to_string() })).await,
    }
}

#[derive(Deserialize)]
struct FsDeleteReq {
    path: String,
}

async fn handle_fs_delete(stream: &mut TcpStream, body: &[u8]) -> ResultType<()> {
    if let Err((code, msg)) = check_fs_permission() {
        return write_json_response(stream, code, &[], json!({ "error": msg })).await;
    }
    let Ok(req) = serde_json::from_slice::<FsDeleteReq>(body) else {
        return write_json_response(stream, 400, &[], json!({ "error": "Invalid JSON" })).await;
    };
    let path = PathBuf::from(req.path.trim());
    if path.parent().is_none() || req.path.trim().is_empty() {
        return write_json_response(
            stream,
            400,
            &[],
            json!({ "error": "Refusing to delete root directory" }),
        )
        .await;
    }
    let res = match tokio::fs::symlink_metadata(&path).await {
        Ok(m) if m.is_dir() => tokio::fs::remove_dir_all(&path).await,
        Ok(_) => tokio::fs::remove_file(&path).await,
        Err(e) => Err(e),
    };
    match res {
        Ok(()) => write_json_response(stream, 200, &[], json!({ "ok": true })).await,
        Err(e) => write_json_response(stream, 400, &[], json!({ "error": e.to_string() })).await,
    }
}

async fn handle_fs_upload(
    stream: &mut TcpStream,
    head: &ParsedHttpHead,
    body: Vec<u8>,
) -> ResultType<()> {
    if let Err((code, msg)) = check_fs_permission() {
        return write_json_response(stream, code, &[], json!({ "error": msg })).await;
    }
    let dir_str = head.query.get("dir").map(String::as_str).unwrap_or("");
    let raw_name = head.query.get("name").map(String::as_str).unwrap_or("");
    let name = match validate_child_entry_name(raw_name) {
        Ok(n) => n.to_owned(),
        Err(msg) => return write_json_response(stream, 400, &[], json!({ "error": msg })).await,
    };
    let target = resolve_default_dir(dir_str).join(name);
    match tokio::fs::write(&target, body).await {
        Ok(()) => write_json_response(stream, 200, &[], json!({ "ok": true })).await,
        Err(e) => write_json_response(stream, 400, &[], json!({ "error": e.to_string() })).await,
    }
}

// =========================================================================
// WebSocket Upgrade Router (Web Desktop VNC & Web Terminal PTY)
// =========================================================================

async fn handle_websocket_upgrade(
    mut stream: TcpStream,
    raw_buf: Vec<u8>,
    head: ParsedHttpHead,
    peer_ip: IpAddr,
    local_ip: Option<IpAddr>,
    server: ServerPtr,
    epoch_rx: watch::Receiver<u64>,
) -> ResultType<()> {
    if head.path == "/api/ws/terminal" {
        if !super::Connection::is_permission_enabled_locally(keys::OPTION_ENABLE_TERMINAL) {
            write_json_response(
                &mut stream,
                403,
                &[],
                json!({ "error": "No permission of terminal" }),
            )
            .await?;
            return Ok(());
        }
    } else if head.path != "/api/ws/desktop" {
        write_json_response(&mut stream, 404, &[], json!({ "error": "Unknown WebSocket" })).await?;
        return Ok(());
    }

    let prefixed = PrefixedStream {
        prefix: Cursor::new(raw_buf),
        inner: stream,
    };
    let ws = accept_async(prefixed).await?;

    if head.path == "/api/ws/terminal" {
        run_web_terminal_ws(ws, head, peer_ip, local_ip, epoch_rx).await
    } else {
        run_web_desktop_ws(ws, head, peer_ip, local_ip, server, epoch_rx).await
    }
}

// --- Web Terminal PTY over WebSocket ---

struct TerminalServiceCleanupGuard {
    service_id: String,
    generic_service: super::service::GenericService,
    conn_id: i32,
}

impl Drop for TerminalServiceCleanupGuard {
    fn drop(&mut self) {
        let mut close_act = TerminalAction::new();
        let mut cl = CloseTerminal::new();
        cl.terminal_id = 0;
        close_act.set_close(cl);
        let mut proxy =
            super::terminal_service::TerminalServiceProxy::new(self.service_id.clone(), Some(false), None);
        let _ = proxy.handle_action(&close_act);
        self.generic_service.on_unsubscribe(self.conn_id);
    }
}

async fn run_web_terminal_ws(
    mut ws: hbb_common::tokio_tungstenite::WebSocketStream<PrefixedStream>,
    head: ParsedHttpHead,
    peer_ip: IpAddr,
    local_ip: Option<IpAddr>,
    mut epoch_rx: watch::Receiver<u64>,
) -> ResultType<()> {
    let user_token = match super::connection::resolve_web_terminal_user_token().await {
        Ok(tok) => tok,
        Err(msg) => {
            let _ = ws
                .send(WsMessage::Text(
                    json!({ "type": "error", "message": msg }).to_string().into(),
                ))
                .await;
            let _ = ws.close(None).await;
            return Ok(());
        }
    };

    let cols = head
        .query
        .get("cols")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(100)
        .clamp(20, 400);
    let rows = head
        .query
        .get("rows")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(30)
        .clamp(6, 200);

    let service_id = super::terminal_service::generate_service_id();
    let conn_id = (hbb_common::rand::random::<u32>() % 1_000_000 + 2_000_000) as i32;
    let (tx, mut rx) = mpsc::unbounded_channel::<(tokio::time::Instant, Arc<Message>)>();
    let conn_inner = ConnInner::new(conn_id, Some(tx), None);
    let svc = super::terminal_service::new(service_id.clone(), false, user_token.clone());
    svc.on_subscribe(conn_inner);
    let _cleanup = TerminalServiceCleanupGuard {
        service_id: service_id.clone(),
        generic_service: svc,
        conn_id,
    };

    let mut proxy = super::terminal_service::TerminalServiceProxy::new(
        service_id,
        Some(false),
        user_token,
    );

    let mut open_act = TerminalAction::new();
    let mut open = OpenTerminal::new();
    open.terminal_id = 0;
    open.rows = rows;
    open.cols = cols;
    open_act.set_open(open);
    if let Ok(Some(resp)) = proxy.handle_action(&open_act) {
        if !forward_terminal_response(&mut ws, resp).await? {
            return Ok(());
        }
    }

    let mut perm_ticker = tokio::time::interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            _ = epoch_rx.changed() => {
                break;
            }
            _ = perm_ticker.tick() => {
                if super::connection::check_ip_access_for_peer_and_local(peer_ip, local_ip).is_err()
                    || !super::Connection::is_permission_enabled_locally(keys::OPTION_ENABLE_TERMINAL)
                {
                    let _ = ws.send(WsMessage::Text(
                        json!({ "type": "error", "message": "Terminal permission revoked" }).to_string().into()
                    )).await;
                    break;
                }
            }
            Some((_, msg)) = rx.recv() => {
                if let Some(message::Union::TerminalResponse(resp)) = &msg.union {
                    if !forward_terminal_response(&mut ws, resp.clone()).await? {
                        break;
                    }
                }
            }
            ws_item = ws.next() => {
                let Some(Ok(ws_msg)) = ws_item else {
                    break;
                };
                match ws_msg {
                    WsMessage::Text(txt) => {
                        if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                            match v.get("type").and_then(Value::as_str).unwrap_or("") {
                                "input" => {
                                    if let Some(s) = v.get("data").and_then(Value::as_str) {
                                        let mut act = TerminalAction::new();
                                        let mut td = TerminalData::new();
                                        td.terminal_id = 0;
                                        td.data = Bytes::copy_from_slice(s.as_bytes());
                                        act.set_data(td);
                                        let _ = proxy.handle_action(&act);
                                    }
                                }
                                "resize" => {
                                    let c = v.get("cols").and_then(Value::as_u64).unwrap_or(80).clamp(20, 400) as u32;
                                    let r = v.get("rows").and_then(Value::as_u64).unwrap_or(24).clamp(6, 200) as u32;
                                    let mut act = TerminalAction::new();
                                    let mut rs = ResizeTerminal::new();
                                    rs.terminal_id = 0;
                                    rs.cols = c;
                                    rs.rows = r;
                                    act.set_resize(rs);
                                    let _ = proxy.handle_action(&act);
                                }
                                _ => {}
                            }
                        }
                    }
                    WsMessage::Binary(bin) => {
                        let mut act = TerminalAction::new();
                        let mut td = TerminalData::new();
                        td.terminal_id = 0;
                        td.data = bin;
                        act.set_data(td);
                        let _ = proxy.handle_action(&act);
                    }
                    WsMessage::Ping(p) => {
                        ws.send(WsMessage::Pong(p)).await?;
                    }
                    WsMessage::Close(_) => break,
                    _ => {}
                }
            }
        }
    }
    let _ = ws.close(None).await;
    Ok(())
}

async fn forward_terminal_response(
    ws: &mut hbb_common::tokio_tungstenite::WebSocketStream<PrefixedStream>,
    resp: TerminalResponse,
) -> ResultType<bool> {
    match resp.union {
        Some(terminal_response::Union::Data(d)) => {
            let raw = if d.compressed {
                hbb_common::compress::decompress(&d.data)
            } else {
                d.data.to_vec()
            };
            if !raw.is_empty() {
                ws.send(WsMessage::Binary(raw.into())).await?;
            }
        }
        Some(terminal_response::Union::Closed(c)) => {
            ws.send(WsMessage::Text(
                json!({ "type": "closed", "exit_code": c.exit_code })
                    .to_string()
                    .into(),
            ))
            .await?;
            return Ok(false);
        }
        Some(terminal_response::Union::Error(e)) => {
            ws.send(WsMessage::Text(
                json!({ "type": "error", "message": e.message })
                    .to_string()
                    .into(),
            ))
            .await?;
        }
        Some(terminal_response::Union::Opened(o)) => {
            if !o.success {
                ws.send(WsMessage::Text(
                    json!({ "type": "error", "message": o.message })
                        .to_string()
                        .into(),
                ))
                .await?;
                return Ok(false);
            }
        }
        _ => {}
    }
    Ok(true)
}

// --- Web Desktop (Web VNC) over WebSocket ---

enum WebInputCmd {
    Mouse(MouseEvent, i32),
    Key(KeyEvent, bool),
    ReleaseAll,
}

struct WebDesktopCleanupGuard {
    server: ServerPtr,
    conn_inner: ConnInner,
    display_idx: usize,
    hub: Arc<DisplayFrameHub>,
    tx_input: std_mpsc::Sender<WebInputCmd>,
}

impl Drop for WebDesktopCleanupGuard {
    fn drop(&mut self) {
        let _ = self.tx_input.send(WebInputCmd::ReleaseAll);
        self.hub.subscribers.fetch_sub(1, Ordering::Relaxed);
        WEB_DESKTOP_TOTAL_SUBS.fetch_sub(1, Ordering::Relaxed);
        self.server.write().unwrap().remove_connection(&self.conn_inner);
        let _ = self.display_idx;
    }
}

fn spawn_web_input_worker() -> std_mpsc::Sender<WebInputCmd> {
    let (tx, rx) = std_mpsc::channel::<WebInputCmd>();
    std::thread::Builder::new()
        .name("web-vnc-input".to_owned())
        .spawn(move || {
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            {
                rdev::set_mouse_extra_info(enigo::ENIGO_INPUT_EXTRA_VALUE);
                rdev::set_keyboard_extra_info(enigo::ENIGO_INPUT_EXTRA_VALUE);
            }
            while let Ok(cmd) = rx.recv() {
                match cmd {
                    WebInputCmd::Mouse(me, conn_id) => {
                        if super::input_service::is_left_up(&me) {
                            super::connection::CLICK_TIME.store(get_time(), Ordering::SeqCst);
                        } else {
                            super::connection::MOUSE_MOVE_TIME.store(get_time(), Ordering::SeqCst);
                        }
                        super::input_service::handle_mouse(
                            &me,
                            conn_id,
                            "WebConsole".to_owned(),
                            0,
                            true,
                            false,
                        );
                    }
                    WebInputCmd::Key(mut ke, click_press) => {
                        super::connection::MOUSE_MOVE_TIME.store(get_time(), Ordering::SeqCst);
                        super::connection::CLICK_TIME.store(get_time(), Ordering::SeqCst);
                        ke.press = false;
                        if click_press {
                            ke.down = true;
                            super::input_service::handle_key(&ke);
                            ke.down = false;
                            super::input_service::handle_key(&ke);
                        } else {
                            super::input_service::handle_key(&ke);
                        }
                    }
                    WebInputCmd::ReleaseAll => {
                        super::input_service::release_pressed_keys();
                    }
                }
            }
            super::input_service::release_pressed_keys();
        })
        .expect("spawn web-vnc-input");
    tx
}

fn parse_control_key(name: &str) -> Option<ControlKey> {
    Some(match name {
        "Alt" => ControlKey::Alt,
        "RAlt" => ControlKey::RAlt,
        "Backspace" => ControlKey::Backspace,
        "CapsLock" => ControlKey::CapsLock,
        "Control" => ControlKey::Control,
        "RControl" => ControlKey::RControl,
        "Delete" => ControlKey::Delete,
        "Insert" => ControlKey::Insert,
        "DownArrow" => ControlKey::DownArrow,
        "UpArrow" => ControlKey::UpArrow,
        "LeftArrow" => ControlKey::LeftArrow,
        "RightArrow" => ControlKey::RightArrow,
        "End" => ControlKey::End,
        "Home" => ControlKey::Home,
        "Escape" => ControlKey::Escape,
        "PageDown" => ControlKey::PageDown,
        "PageUp" => ControlKey::PageUp,
        "Return" => ControlKey::Return,
        "Shift" => ControlKey::Shift,
        "RShift" => ControlKey::RShift,
        "Space" => ControlKey::Space,
        "Tab" => ControlKey::Tab,
        "Meta" => ControlKey::Meta,
        "F1" => ControlKey::F1,
        "F2" => ControlKey::F2,
        "F3" => ControlKey::F3,
        "F4" => ControlKey::F4,
        "F5" => ControlKey::F5,
        "F6" => ControlKey::F6,
        "F7" => ControlKey::F7,
        "F8" => ControlKey::F8,
        "F9" => ControlKey::F9,
        "F10" => ControlKey::F10,
        "F11" => ControlKey::F11,
        "F12" => ControlKey::F12,
        "CtrlAltDel" => ControlKey::CtrlAltDel,
        "LockScreen" => ControlKey::LockScreen,
        _ => return None,
    })
}

fn parse_modifiers_array(v: &Value) -> Vec<EnumOrUnknown<ControlKey>> {
    let mut out = Vec::new();
    if let Some(arr) = v.get("modifiers").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                if let Some(ck) = parse_control_key(s) {
                    out.push(EnumOrUnknown::new(ck));
                }
            }
        }
    }
    out
}

async fn run_web_desktop_ws(
    mut ws: hbb_common::tokio_tungstenite::WebSocketStream<PrefixedStream>,
    head: ParsedHttpHead,
    peer_ip: IpAddr,
    local_ip: Option<IpAddr>,
    server: ServerPtr,
    mut epoch_rx: watch::Receiver<u64>,
) -> ResultType<()> {
    let (displays, primary_idx) = super::display_service::update_get_sync_displays_on_login()
        .await
        .unwrap_or_else(|_| (Vec::new(), 0));
    if displays.is_empty() {
        let _ = ws
            .send(WsMessage::Text(
                json!({ "type": "error", "message": "未检测到可用显示器画面" })
                    .to_string()
                    .into(),
            ))
            .await;
        let _ = ws.close(None).await;
        return Ok(());
    }

    let requested_idx = head
        .query
        .get("display")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(primary_idx);
    let display_idx = if requested_idx < displays.len() {
        requested_idx
    } else {
        primary_idx.min(displays.len() - 1)
    };

    let mut session_view_only = head
        .query
        .get("view_only")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);
    let quality = head
        .query
        .get("quality")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(72)
        .clamp(35, 92);
    let fps = head
        .query
        .get("fps")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(15)
        .clamp(5, 25);
    let scale = head
        .query
        .get("scale")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(100)
        .clamp(50, 100);

    let hub = get_or_create_display_hub(display_idx);
    hub.target_quality.store(quality, Ordering::Relaxed);
    hub.min_interval_ms
        .store((1000 / fps).max(40) as i64, Ordering::Relaxed);
    hub.target_scale_pct.store(scale, Ordering::Relaxed);
    hub.last_capture_ms.store(0, Ordering::Relaxed);
    hub.subscribers.fetch_add(1, Ordering::Relaxed);
    WEB_DESKTOP_TOTAL_SUBS.fetch_add(1, Ordering::Relaxed);
    let mut rx_frames = hub.tx_packets.subscribe();

    let (tx_svc, mut rx_svc) = mpsc::unbounded_channel::<(tokio::time::Instant, Arc<Message>)>();
    let (tx_vid, _rx_vid) = mpsc::unbounded_channel::<(tokio::time::Instant, Arc<Message>)>();
    let conn_id = server.write().unwrap().get_new_id();
    let conn_inner = ConnInner::new(conn_id, Some(tx_svc), Some(tx_vid));
    {
        let mut srv = server.write().unwrap();
        srv.try_add_monitor_service(display_idx);
        let noperms = vec![super::audio_service::NAME];
        srv.add_monitor_connection(conn_inner.clone(), &noperms, display_idx);
    }
    super::video_service::refresh();
    server.read().unwrap().set_video_service_opt(
        Some((super::video_service::VideoSource::Monitor, display_idx)),
        super::video_service::OPTION_REFRESH,
        super::service::SERVICE_OPTION_VALUE_TRUE,
    );

    let tx_input = spawn_web_input_worker();
    let _cleanup = WebDesktopCleanupGuard {
        server: server.clone(),
        conn_inner,
        display_idx,
        hub: hub.clone(),
        tx_input: tx_input.clone(),
    };

    let mut last_perms = current_desktop_permissions(session_view_only);
    let displays_json: Vec<Value> = displays
        .iter()
        .map(|d| {
            json!({
                "x": d.x,
                "y": d.y,
                "width": d.width,
                "height": d.height,
                "name": d.name,
            })
        })
        .collect();
    ws.send(WsMessage::Text(
        json!({
            "type": "init",
            "display_idx": display_idx,
            "displays": displays_json,
            "access_mode": Config::get_option(keys::OPTION_ACCESS_MODE),
            "can_control": last_perms.host_can_control,
            "can_clipboard": last_perms.host_can_clipboard,
            "session_view_only": session_view_only,
        })
        .to_string()
        .into(),
    ))
    .await?;

    let cached_initial = hub.latest_packet.read().unwrap().clone();
    if let Some(pkt) = cached_initial {
        ws.send(WsMessage::Binary(pkt)).await?;
    }

    let mut perm_ticker = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = epoch_rx.changed() => {
                break;
            }
            _ = perm_ticker.tick() => {
                if super::connection::check_ip_access_for_peer_and_local(peer_ip, local_ip).is_err() {
                    break;
                }
                let cur = current_desktop_permissions(session_view_only);
                if cur != last_perms {
                    if !cur.can_inject_input && last_perms.can_inject_input {
                        let _ = tx_input.send(WebInputCmd::ReleaseAll);
                    }
                    last_perms = cur;
                    ws.send(WsMessage::Text(
                        json!({
                            "type": "permissions",
                            "access_mode": Config::get_option(keys::OPTION_ACCESS_MODE),
                            "can_control": cur.host_can_control,
                            "can_clipboard": cur.host_can_clipboard,
                            "session_view_only": session_view_only,
                        })
                        .to_string()
                        .into(),
                    ))
                    .await?;
                }
            }
            frame_res = rx_frames.recv() => {
                match frame_res {
                    Ok(pkt) => {
                        ws.send(WsMessage::Binary(pkt)).await?;
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            Some((_, svc_msg)) = rx_svc.recv() => {
                if let Some(message::Union::Clipboard(cb)) = &svc_msg.union {
                    let perms = current_desktop_permissions(session_view_only);
                    if perms.can_read_clipboard
                        && crate::get_builtin_option(keys::OPTION_ONE_WAY_CLIPBOARD_REDIRECTION) != "Y"
                    {
                        let raw = if cb.compress {
                            hbb_common::compress::decompress(&cb.content)
                        } else {
                            cb.content.to_vec()
                        };
                        if let Ok(text) = String::from_utf8(raw) {
                            ws.send(WsMessage::Text(
                                json!({ "type": "clipboard", "text": text }).to_string().into(),
                            ))
                            .await?;
                        }
                    }
                }
            }
            ws_item = ws.next() => {
                let Some(Ok(ws_msg)) = ws_item else {
                    break;
                };
                match ws_msg {
                    WsMessage::Text(txt) => {
                        let Ok(v) = serde_json::from_str::<Value>(&txt) else {
                            continue;
                        };
                        let msg_type = v.get("type").and_then(Value::as_str).unwrap_or("");
                        match msg_type {
                            "set_mode" => {
                                let want_ro = v.get("view_only").and_then(Value::as_bool).unwrap_or(false);
                                session_view_only = want_ro;
                                if want_ro {
                                    let _ = tx_input.send(WebInputCmd::ReleaseAll);
                                }
                                last_perms = current_desktop_permissions(session_view_only);
                                ws.send(WsMessage::Text(
                                    json!({
                                        "type": "permissions",
                                        "access_mode": Config::get_option(keys::OPTION_ACCESS_MODE),
                                        "can_control": last_perms.host_can_control,
                                        "can_clipboard": last_perms.host_can_clipboard,
                                        "session_view_only": session_view_only,
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await?;
                            }
                            "set_quality" => {
                                let q = v.get("quality").and_then(Value::as_u64).unwrap_or(72).clamp(35, 92) as u32;
                                let f = v.get("fps").and_then(Value::as_u64).unwrap_or(15).clamp(5, 25) as u32;
                                let s = v.get("scale").and_then(Value::as_u64).unwrap_or(100).clamp(50, 100) as u32;
                                hub.target_quality.store(q, Ordering::Relaxed);
                                hub.min_interval_ms.store((1000 / f).max(40) as i64, Ordering::Relaxed);
                                hub.target_scale_pct.store(s, Ordering::Relaxed);
                                hub.last_capture_ms.store(0, Ordering::Relaxed);
                                super::video_service::refresh();
                            }
                            "mouse" => {
                                let perms = current_desktop_permissions(session_view_only);
                                if !perms.can_inject_input {
                                    continue;
                                }
                                let action = v.get("action").and_then(Value::as_str).unwrap_or("move");
                                let x = v.get("x").and_then(Value::as_i64).unwrap_or(0).clamp(-100_000, 100_000) as i32;
                                let y = v.get("y").and_then(Value::as_i64).unwrap_or(0).clamp(-100_000, 100_000) as i32;
                                let btn = match v.get("button").and_then(Value::as_str).unwrap_or("left") {
                                    "right" => crate::common::input::MOUSE_BUTTON_RIGHT,
                                    "wheel" | "middle" => crate::common::input::MOUSE_BUTTON_WHEEL,
                                    "back" => crate::common::input::MOUSE_BUTTON_BACK,
                                    "forward" => crate::common::input::MOUSE_BUTTON_FORWARD,
                                    _ => crate::common::input::MOUSE_BUTTON_LEFT,
                                };
                                let mask = match action {
                                    "down" => (btn << 3) | crate::common::input::MOUSE_TYPE_DOWN,
                                    "up" => (btn << 3) | crate::common::input::MOUSE_TYPE_UP,
                                    "wheel" => crate::common::input::MOUSE_TYPE_WHEEL,
                                    _ => crate::common::input::MOUSE_TYPE_MOVE,
                                };
                                let mut me = MouseEvent::new();
                                me.mask = mask;
                                me.x = x;
                                me.y = y;
                                me.modifiers = parse_modifiers_array(&v);
                                let _ = tx_input.send(WebInputCmd::Mouse(me, conn_id));
                            }
                            "key" => {
                                let perms = current_desktop_permissions(session_view_only);
                                if !perms.can_inject_input {
                                    continue;
                                }
                                let down = v.get("down").and_then(Value::as_bool).unwrap_or(false);
                                let click_press = v.get("press").and_then(Value::as_bool).unwrap_or(false);
                                let mut ke = KeyEvent::new();
                                ke.mode = KeyboardMode::Legacy.into();
                                ke.down = down;
                                ke.modifiers = parse_modifiers_array(&v);
                                if let Some(ck_name) = v.get("control_key").and_then(Value::as_str) {
                                    if let Some(ck) = parse_control_key(ck_name) {
                                        let is_mod = matches!(
                                            ck,
                                            ControlKey::Control
                                                | ControlKey::RControl
                                                | ControlKey::Shift
                                                | ControlKey::RShift
                                                | ControlKey::Alt
                                                | ControlKey::RAlt
                                                | ControlKey::Meta
                                        );
                                        ke.set_control_key(ck);
                                        let _ = tx_input.send(WebInputCmd::Key(ke, click_press && !is_mod));
                                    }
                                } else if let Some(chr) = v.get("chr").and_then(Value::as_u64) {
                                    ke.set_chr(chr as u32);
                                    let _ = tx_input.send(WebInputCmd::Key(ke, click_press));
                                }
                            }
                            "key_seq" => {
                                let perms = current_desktop_permissions(session_view_only);
                                if !perms.can_inject_input {
                                    continue;
                                }
                                if let Some(seq) = v.get("seq").and_then(Value::as_str) {
                                    if !seq.is_empty() && seq.len() <= 8192 {
                                        let mut ke = KeyEvent::new();
                                        ke.mode = KeyboardMode::Translate.into();
                                        ke.down = true;
                                        ke.set_seq(seq.to_owned());
                                        let _ = tx_input.send(WebInputCmd::Key(ke, false));
                                    }
                                }
                            }
                            "special_key" => {
                                let perms = current_desktop_permissions(session_view_only);
                                if !perms.can_inject_input {
                                    continue;
                                }
                                let action = v.get("action").and_then(Value::as_str).unwrap_or("");
                                let ck = match action {
                                    "ctrl_alt_del" => Some(ControlKey::CtrlAltDel),
                                    "lock_screen" => Some(ControlKey::LockScreen),
                                    _ => None,
                                };
                                if let Some(ck) = ck {
                                    let mut ke = KeyEvent::new();
                                    ke.mode = KeyboardMode::Legacy.into();
                                    ke.down = true;
                                    ke.set_control_key(ck);
                                    let _ = tx_input.send(WebInputCmd::Key(ke, false));
                                }
                            }
                            "release_keys" => {
                                let _ = tx_input.send(WebInputCmd::ReleaseAll);
                            }
                            "clipboard_push" => {
                                let perms = current_desktop_permissions(session_view_only);
                                if !perms.can_write_clipboard {
                                    ws.send(WsMessage::Text(
                                        json!({ "type": "error", "message": "只读模式或主机未开启剪贴板写入权限" })
                                            .to_string()
                                            .into(),
                                    ))
                                    .await?;
                                    continue;
                                }
                                if let Some(text) = v.get("text").and_then(Value::as_str) {
                                    let mut cb = Clipboard::new();
                                    cb.format = ClipboardFormat::Text.into();
                                    cb.content = Bytes::copy_from_slice(text.as_bytes());
                                    crate::clipboard::update_clipboard(
                                        vec![cb],
                                        crate::clipboard::ClipboardSide::Host,
                                    );
                                }
                            }
                            "clipboard_pull" => {
                                let perms = current_desktop_permissions(session_view_only);
                                if !perms.can_read_clipboard {
                                    continue;
                                }
                                let pulled = tokio::task::spawn_blocking(|| {
                                    crate::clipboard::ClipboardContext::new()
                                        .and_then(|mut ctx| {
                                            ctx.get(crate::clipboard::ClipboardSide::Host, true)
                                        })
                                        .ok()
                                        .and_then(|items| {
                                            items.into_iter().find_map(|item| match item {
                                                arboard::ClipboardData::Text(t) => Some(t),
                                                _ => None,
                                            })
                                        })
                                })
                                .await
                                .ok()
                                .flatten();
                                if let Some(text) = pulled {
                                    ws.send(WsMessage::Text(
                                        json!({ "type": "clipboard", "text": text })
                                            .to_string()
                                            .into(),
                                    ))
                                    .await?;
                                }
                            }
                            _ => {}
                        }
                    }
                    WsMessage::Ping(p) => {
                        ws.send(WsMessage::Pong(p)).await?;
                    }
                    WsMessage::Close(_) => break,
                    _ => {}
                }
            }
        }
    }

    let _ = ws.close(None).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_admin_defaults_to_disabled_and_port_28117() {
        assert!(!option2bool(OPTION_ALLOW_WEB_ADMIN, ""));
        assert!(!option2bool(OPTION_ALLOW_WEB_ADMIN, "N"));
        assert!(option2bool(OPTION_ALLOW_WEB_ADMIN, "Y"));
        assert_eq!(hbb_common::config::DEFAULT_WEB_ADMIN_PORT, 28117);
    }

    #[test]
    fn origin_validation_enforces_same_host_and_blocks_csrf() {
        let mut headers = HashMap::new();
        headers.insert("host".to_owned(), "192.168.1.50:28117".to_owned());
        headers.insert("origin".to_owned(), "http://192.168.1.50:28117".to_owned());
        assert!(origin_matches_host(&headers));
        assert!(ws_origin_matches_host(&headers));

        headers.insert("origin".to_owned(), "http://evil.example.com:28117".to_owned());
        assert!(!origin_matches_host(&headers));
        assert!(!ws_origin_matches_host(&headers));

        headers.insert("origin".to_owned(), "http://192.168.1.50:28118".to_owned());
        assert!(!origin_matches_host(&headers));

        headers.remove("origin");
        assert!(origin_matches_host(&headers));
        assert!(!ws_origin_matches_host(&headers));
    }

    #[test]
    fn desktop_permissions_match_native_client_readonly_and_control_rules() {
        // 1. Host in full access mode: control allowed unless user toggles session view-only
        let full_ctrl = evaluate_desktop_permissions_from("full", false, false, false);
        assert!(full_ctrl.host_can_control);
        assert!(full_ctrl.can_inject_input);
        assert!(full_ctrl.can_write_clipboard);
        assert!(full_ctrl.can_read_clipboard);

        let full_user_ro = evaluate_desktop_permissions_from("full", true, true, true);
        assert!(full_user_ro.host_can_control);
        assert!(!full_user_ro.can_inject_input);
        assert!(!full_user_ro.can_write_clipboard);
        assert!(full_user_ro.can_read_clipboard);

        // 2. Host in view-only mode ("view"): strictly read-only even if session requests control
        let host_view = evaluate_desktop_permissions_from("view", true, true, false);
        assert!(!host_view.host_can_control);
        assert!(!host_view.can_inject_input);
        assert!(!host_view.can_write_clipboard);
        assert!(!host_view.can_read_clipboard);

        // 3. Host in custom mode with keyboard disabled: strictly blocks input and clipboard write
        let custom_nokb = evaluate_desktop_permissions_from("custom", false, true, false);
        assert!(!custom_nokb.host_can_control);
        assert!(!custom_nokb.can_inject_input);
        assert!(!custom_nokb.can_write_clipboard);
        assert!(custom_nokb.can_read_clipboard);
    }

    #[test]
    fn child_entry_name_blocks_path_traversal() {
        assert_eq!(validate_child_entry_name("report.txt"), Ok("report.txt"));
        assert!(validate_child_entry_name("").is_err());
        assert!(validate_child_entry_name(".").is_err());
        assert!(validate_child_entry_name("..").is_err());
        assert!(validate_child_entry_name("../etc/passwd").is_err());
        assert!(validate_child_entry_name("sub/file").is_err());
        assert!(validate_child_entry_name("sub\\file").is_err());
    }

    #[test]
    fn pixelbuf_bgra_to_rgb_and_jpeg_packet_encoding() {
        // 2x2 BGRA: Red (B=0,G=0,R=255,A=255), Green (0,255,0,255), Blue (255,0,0,255), White
        let bgra = [
            0u8, 0, 255, 255, 0, 255, 0, 255, // row 0
            255, 0, 0, 255, 255, 255, 255, 255, // row 1
        ];
        let pixbuf = scrap::PixelBuffer::new(&bgra, scrap::Pixfmt::BGRA, 2, 2);
        let (w, h, rgb) = extract_scaled_rgb_from_pixelbuf(&pixbuf, 100).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(
            rgb,
            vec![
                255, 0, 0, 0, 255, 0, // row 0 RGB
                0, 0, 255, 255, 255, 255 // row 1 RGB
            ]
        );

        let pkt = encode_web_desktop_jpeg_packet(&RawRgbFrame {
            display_idx: 0,
            logical_w: 1920,
            logical_h: 1080,
            origin: (-1920, 0),
            scaled_w: w,
            scaled_h: h,
            quality: 75,
            rgb,
        })
        .unwrap();
        assert_eq!(pkt[0], 0x01);
        assert_eq!(u16::from_be_bytes([pkt[1], pkt[2]]), 1920);
        assert_eq!(u16::from_be_bytes([pkt[3], pkt[4]]), 1080);
        assert_eq!(i32::from_be_bytes([pkt[5], pkt[6], pkt[7], pkt[8]]), -1920);
        assert_eq!(&pkt[13..15], &[0xFF, 0xD8]); // SOI JPEG header
    }

    #[test]
    fn shared_login_failure_rate_limit_blocks_after_six_attempts_in_one_minute() {
        let test_ip = "203.0.113.199";
        // Clear any leftover entry first
        super::super::connection::update_login_failure_for_ip_str(
            test_ip,
            ((1, 1, 1), 1),
            true,
            0,
        );
        for _ in 0..7 {
            let (f, res) = super::super::connection::check_login_failure_for_ip_str(test_ip, 0);
            assert!(res.is_ok());
            super::super::connection::update_login_failure_for_ip_str(test_ip, f, false, 0);
        }
        let (f, blocked) = super::super::connection::check_login_failure_for_ip_str(test_ip, 0);
        assert_eq!(blocked.unwrap_err(), "Please try 1 minute later");
        // Cleanup
        super::super::connection::update_login_failure_for_ip_str(test_ip, f, true, 0);
    }

    #[test]
    fn telemetry_rate_and_linux_diskstats_avoid_partition_double_counting() {
        assert_eq!(compute_rate_bps(1000, 3000, 2.0), 1000);
        assert_eq!(compute_rate_bps(5000, 4000, 2.0), 0); // wrap/reset safety
        assert_eq!(compute_rate_bps(1000, 3000, 0.01), 0); // sub-50ms guard

        assert!(is_primary_linux_block_dev("nvme0n1"));
        assert!(!is_primary_linux_block_dev("nvme0n1p1"));
        assert!(!is_primary_linux_block_dev("nvme0c0n1"));
        assert!(is_primary_linux_block_dev("sda"));
        assert!(!is_primary_linux_block_dev("sda1"));
        assert!(is_primary_linux_block_dev("vda"));
        assert!(!is_primary_linux_block_dev("vda2"));
        assert!(is_primary_linux_block_dev("mmcblk0"));
        assert!(!is_primary_linux_block_dev("mmcblk0p1"));

        let sample = "\
   7       0 loop0 10 0 80 1 0 0 0 0 0 1 1
 259       0 nvme0n1 100 0 2000 50 200 0 4000 80 0 10 130
 259       1 nvme0n1p1 10 0 200 5 20 0 400 8 0 1 13
 259       2 nvme0n1p2 90 0 1800 45 180 0 3600 72 0 9 117
   8       0 sda 50 0 1000 20 60 0 500 30 0 5 50
   8       1 sda1 50 0 1000 20 60 0 500 30 0 5 50
";
        let (read_bytes, write_bytes) = parse_linux_proc_diskstats(sample);
        // Only nvme0n1 (2000, 4000) + sda (1000, 500) counted, times 512 bytes/sector
        assert_eq!(read_bytes, (2000 + 1000) * 512);
        assert_eq!(write_bytes, (4000 + 500) * 512);
    }

    #[test]
    fn reboot_validation_enforces_permission_and_two_step_confirmation() {
        // Denied when remote_restart permission is disabled (e.g. view-only mode)
        assert_eq!(
            validate_reboot_request(false, &RebootHostReq { confirm: true, step: 2 }).unwrap_err().0,
            403
        );
        // Denied on step 1 or missing confirm flag even when permission is enabled
        assert_eq!(
            validate_reboot_request(true, &RebootHostReq { confirm: false, step: 1 }).unwrap_err().0,
            400
        );
        assert_eq!(
            validate_reboot_request(true, &RebootHostReq { confirm: true, step: 1 }).unwrap_err().0,
            400
        );
        assert_eq!(
            validate_reboot_request(true, &RebootHostReq { confirm: false, step: 2 }).unwrap_err().0,
            400
        );
        // Allowed only when permission is true AND step == 2 && confirm == true
        assert!(validate_reboot_request(true, &RebootHostReq { confirm: true, step: 2 }).is_ok());
    }
}
