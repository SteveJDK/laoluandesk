//! Custom stretched privacy wallpaper storage, chunked upload protocol over
//! existing encrypted P2P sessions, and physical-host emergency exit-and-lock
//! hotkey parsing & execution.

use hbb_common::{anyhow::anyhow, bail, config::Config, lazy_static, log, ResultType};
use image::{codecs::jpeg::JpegEncoder, imageops::FilterType, GenericImageView, ImageFormat};
use std::{
    collections::HashMap,
    io::Cursor,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};

pub const UPLOAD_LOCAL_FILE_PREFIX: &str = "__upload_privacy_wallpaper__:";
pub const WIRE_BEGIN_PREFIX: &str = "__pw_begin__:";
pub const WIRE_CHUNK_PREFIX: &str = "__pw_chunk__:";
pub const WIRE_COMMIT: &str = "__pw_commit__";

pub const OPTION_ENABLE_LOCAL_EXIT_LOCK_HOTKEY: &str = "enable-local-exit-lock-hotkey";
pub const OPTION_LOCAL_EXIT_LOCK_HOTKEY: &str = "local-exit-lock-hotkey";
pub const DEFAULT_LOCAL_EXIT_LOCK_HOTKEY: &str = "Ctrl+Alt+Shift+L";

const MAX_UPLOAD_RAW_BYTES: usize = 20 * 1024 * 1024;
const MAX_UPLOAD_CHUNKS: usize = 600;
const CHUNK_B64_LEN: usize = 48 * 1024;
const MAX_HOST_WALLPAPER_WIDTH: u32 = 3840;
const MAX_HOST_WALLPAPER_HEIGHT: u32 = 2160;
const MAX_UPLOAD_SEND_WIDTH: u32 = 2560;
const MAX_UPLOAD_SEND_HEIGHT: u32 = 1440;

static WALLPAPER_GENERATION: AtomicU64 = AtomicU64::new(1);
static LAST_EMERGENCY_TRIGGER_MS: AtomicU64 = AtomicU64::new(0);
static ACTIVE_CONN_COUNT: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_REMOTE_COUNT: AtomicUsize = AtomicUsize::new(0);

struct InFlightUpload {
    expected_chunks: usize,
    chunks: Vec<Option<String>>,
}

struct CachedWallpaper {
    generation: u64,
    mtime_secs: u64,
    width: u32,
    height: u32,
    bgra: Arc<Vec<u8>>,
}

lazy_static::lazy_static! {
    static ref IN_FLIGHT_UPLOADS: Mutex<HashMap<i32, InFlightUpload>> = Mutex::new(HashMap::new());
    static ref WALLPAPER_CACHE: Mutex<Option<CachedWallpaper>> = Mutex::new(None);
}

/// Path to the persisted privacy wallpaper inside the application's data/config directory.
pub fn privacy_wallpaper_path() -> PathBuf {
    let cfg_file = Config::file();
    if let Some(parent) = cfg_file.parent() {
        if !parent.as_os_str().is_empty() {
            return parent.join("privacy_wallpaper.png");
        }
    }
    PathBuf::from("privacy_wallpaper.png")
}

pub fn has_custom_privacy_wallpaper() -> bool {
    privacy_wallpaper_path().is_file()
}

#[inline]
pub fn wallpaper_generation() -> u64 {
    WALLPAPER_GENERATION.load(Ordering::Acquire)
}

#[inline]
pub fn bump_wallpaper_generation() -> u64 {
    WALLPAPER_GENERATION.fetch_add(1, Ordering::AcqRel) + 1
}

/// Reads and normalizes a local image file on the controller into chunked wire strings
/// ready to send inside `TogglePrivacyMode.impl_key`.
pub fn encode_image_file_for_upload(local_path: &str) -> ResultType<Vec<String>> {
    let trimmed = local_path.trim();
    if trimmed.is_empty() {
        bail!("Empty wallpaper file path");
    }
    let path = Path::new(trimmed);
    if !path.is_file() {
        bail!("Wallpaper file not found: {}", trimmed);
    }
    let raw = std::fs::read(path)?;
    if raw.is_empty() {
        bail!("Wallpaper file is empty");
    }
    if raw.len() > MAX_UPLOAD_RAW_BYTES {
        bail!("Wallpaper file exceeds 20 MB limit");
    }

    let img = image::load_from_memory(&raw)
        .map_err(|e| anyhow!("Unsupported or corrupted image file: {}", e))?;
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        bail!("Invalid image dimensions");
    }
    let normalized = if w > MAX_UPLOAD_SEND_WIDTH || h > MAX_UPLOAD_SEND_HEIGHT {
        img.resize(
            MAX_UPLOAD_SEND_WIDTH,
            MAX_UPLOAD_SEND_HEIGHT,
            FilterType::Triangle,
        )
    } else {
        img
    };

    // Encode RGB8 JPEG at quality 90 for compact, instant transport (<1 MB typically).
    let rgb = normalized.to_rgb8();
    let mut encoded = Vec::with_capacity(256 * 1024);
    {
        let mut cursor = Cursor::new(&mut encoded);
        let mut enc = JpegEncoder::new_with_quality(&mut cursor, 90);
        enc.encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ColorType::Rgb8,
        )
        .map_err(|e| anyhow!("Failed to encode wallpaper: {}", e))?;
    }

    let b64 = crate::common::encode64(&encoded);
    let chunks: Vec<&str> = b64
        .as_bytes()
        .chunks(CHUNK_B64_LEN)
        .filter_map(|c| std::str::from_utf8(c).ok())
        .collect();
    if chunks.is_empty() || chunks.len() > MAX_UPLOAD_CHUNKS {
        bail!("Encoded wallpaper chunk count out of range");
    }

    let mut msgs = Vec::with_capacity(chunks.len() + 2);
    msgs.push(format!("{}{}", WIRE_BEGIN_PREFIX, chunks.len()));
    for (idx, chunk) in chunks.iter().enumerate() {
        msgs.push(format!("{}{}:{}", WIRE_CHUNK_PREFIX, idx, chunk));
    }
    msgs.push(WIRE_COMMIT.to_owned());
    Ok(msgs)
}

#[inline]
pub fn is_wire_upload_message(impl_key: &str) -> bool {
    impl_key == WIRE_COMMIT
        || impl_key.starts_with(WIRE_BEGIN_PREFIX)
        || impl_key.starts_with(WIRE_CHUNK_PREFIX)
}

/// Processes one incoming chunked upload control message on the controlled host.
/// Returns `Ok(Some(saved_path))` when the final commit succeeds, `Ok(None)` for intermediate chunks.
pub fn handle_server_upload_message(conn_id: i32, impl_key: &str) -> ResultType<Option<PathBuf>> {
    if let Some(rest) = impl_key.strip_prefix(WIRE_BEGIN_PREFIX) {
        let total: usize = rest
            .trim()
            .parse()
            .map_err(|_| anyhow!("Invalid wallpaper chunk header"))?;
        if total == 0 || total > MAX_UPLOAD_CHUNKS {
            bail!("Invalid wallpaper chunk total: {}", total);
        }
        if let Ok(mut map) = IN_FLIGHT_UPLOADS.lock() {
            map.insert(
                conn_id,
                InFlightUpload {
                    expected_chunks: total,
                    chunks: vec![None; total],
                },
            );
        }
        return Ok(None);
    }

    if let Some(rest) = impl_key.strip_prefix(WIRE_CHUNK_PREFIX) {
        let Some((idx_str, payload)) = rest.split_once(':') else {
            bail!("Malformed wallpaper chunk");
        };
        let idx: usize = idx_str
            .parse()
            .map_err(|_| anyhow!("Invalid wallpaper chunk index"))?;
        if payload.len() > CHUNK_B64_LEN * 2 {
            bail!("Wallpaper chunk too large");
        }
        let mut map = IN_FLIGHT_UPLOADS
            .lock()
            .map_err(|_| anyhow!("Upload lock poisoned"))?;
        let Some(state) = map.get_mut(&conn_id) else {
            bail!("Unexpected wallpaper chunk without begin");
        };
        if idx >= state.expected_chunks {
            map.remove(&conn_id);
            bail!("Wallpaper chunk index out of range");
        }
        state.chunks[idx] = Some(payload.to_owned());
        return Ok(None);
    }

    if impl_key == WIRE_COMMIT {
        let state = {
            let mut map = IN_FLIGHT_UPLOADS
                .lock()
                .map_err(|_| anyhow!("Upload lock poisoned"))?;
            map.remove(&conn_id)
                .ok_or_else(|| anyhow!("Missing wallpaper upload data"))?
        };
        let mut full_b64 = String::with_capacity(state.expected_chunks * CHUNK_B64_LEN);
        for (i, part) in state.chunks.into_iter().enumerate() {
            let Some(s) = part else {
                bail!("Missing wallpaper chunk {}", i);
            };
            full_b64.push_str(&s);
        }
        let decoded = crate::common::decode64(&full_b64)
            .map_err(|e| anyhow!("Invalid base64 wallpaper payload: {}", e))?;
        let saved = save_uploaded_wallpaper(&decoded)?;
        return Ok(Some(saved));
    }

    bail!("Unknown privacy wallpaper command")
}

pub fn cleanup_conn_upload(conn_id: i32) {
    if let Ok(mut map) = IN_FLIGHT_UPLOADS.lock() {
        map.remove(&conn_id);
    }
}

/// Validates, normalizes, and atomically writes `privacy_wallpaper.png` into the host data directory.
pub fn save_uploaded_wallpaper(raw_image_bytes: &[u8]) -> ResultType<PathBuf> {
    if raw_image_bytes.is_empty() || raw_image_bytes.len() > MAX_UPLOAD_RAW_BYTES {
        bail!("Invalid wallpaper payload size");
    }
    let img = image::load_from_memory(raw_image_bytes)
        .map_err(|e| anyhow!("Failed to decode uploaded wallpaper: {}", e))?;
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        bail!("Uploaded wallpaper has zero dimensions");
    }
    let resized = if w > MAX_HOST_WALLPAPER_WIDTH || h > MAX_HOST_WALLPAPER_HEIGHT {
        img.resize(
            MAX_HOST_WALLPAPER_WIDTH,
            MAX_HOST_WALLPAPER_HEIGHT,
            FilterType::Triangle,
        )
    } else {
        img
    };

    let dest = privacy_wallpaper_path();
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_extension("png.tmp");
    resized
        .save_with_format(&tmp, ImageFormat::Png)
        .map_err(|e| anyhow!("Failed to write privacy wallpaper: {}", e))?;
    std::fs::rename(&tmp, &dest)?;

    bump_wallpaper_generation();
    notify_active_overlay_wallpaper_updated(&dest);
    log::info!(
        "Saved custom privacy wallpaper ({}x{}) to {}",
        resized.width(),
        resized.height(),
        dest.display()
    );
    Ok(dest)
}

fn notify_active_overlay_wallpaper_updated(_dest: &Path) {
    #[cfg(target_os = "macos")]
    {
        crate::privacy_mode::macos::reload_wallpaper(_dest);
    }
    #[cfg(windows)]
    {
        crate::privacy_mode::win_topmost_window::reload_wallpaper();
    }
    // Linux Wayland checks `wallpaper_generation()` every tick (500ms) and hot-swaps its wl_buffer.
}

/// Returns `(width, height, Arc<Vec<u8>>)` in tightly-packed `BGRA8888` / `XRGB8888` little-endian
/// (`[B, G, R, 0xFF]`), suitable for both Wayland `wl_shm::Format::Xrgb8888` and Win32 32-bit DIBs.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn load_wallpaper_bgra8888() -> (u32, u32, Arc<Vec<u8>>) {
    let cur_gen = wallpaper_generation();
    let path = privacy_wallpaper_path();
    let mtime_secs = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);

    if let Ok(guard) = WALLPAPER_CACHE.lock() {
        if let Some(cached) = guard.as_ref() {
            if cached.generation == cur_gen && cached.mtime_secs == mtime_secs {
                return (cached.width, cached.height, cached.bgra.clone());
            }
        }
    }

    let (w, h, buf) = if path.is_file() {
        match image::open(&path) {
            Ok(img) => {
                let rgba = img.to_rgba8();
                let (iw, ih) = (rgba.width(), rgba.height());
                let raw = rgba.into_raw();
                let mut bgra = Vec::with_capacity(raw.len());
                for px in raw.chunks_exact(4) {
                    let a = px[3] as u16;
                    let b = ((px[2] as u16 * a) / 255) as u8;
                    let g = ((px[1] as u16 * a) / 255) as u8;
                    let r = ((px[0] as u16 * a) / 255) as u8;
                    bgra.extend_from_slice(&[b, g, r, 0xFF]);
                }
                (iw.max(1), ih.max(1), bgra)
            }
            Err(err) => {
                log::warn!(
                    "Failed to load custom privacy wallpaper {}: {}, using default cover",
                    path.display(),
                    err
                );
                default_privacy_cover_bgra()
            }
        }
    } else {
        default_privacy_cover_bgra()
    };

    let arc = Arc::new(buf);
    if let Ok(mut guard) = WALLPAPER_CACHE.lock() {
        *guard = Some(CachedWallpaper {
            generation: cur_gen,
            mtime_secs,
            width: w,
            height: h,
            bgra: arc.clone(),
        });
    }
    (w, h, arc)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn default_privacy_cover_bgra() -> (u32, u32, Vec<u8>) {
    // Sleek dark slate-navy gradient with subtle warm gold accent border when no custom image is uploaded yet.
    let w: u32 = 1280;
    let h: u32 = 720;
    let mut buf = Vec::with_capacity((w * h * 4) as usize);
    let cx = (w / 2) as i32;
    let cy = (h / 2) as i32;
    for y in 0..h {
        for x in 0..w {
            let dx = (x as i32 - cx).abs();
            let dy = (y as i32 - cy).abs();
            let dist = ((dx * dx + dy * dy) as f32).sqrt();
            let vignette = (1.0 - (dist / 900.0).min(1.0)).max(0.0);
            let r = (14.0 + 18.0 * vignette) as u8;
            let g = (19.0 + 22.0 * vignette) as u8;
            let b = (28.0 + 30.0 * vignette) as u8;
            // Subtle decorative centered frame
            let on_frame = (dx >= 178 && dx <= 182 && dy <= 92)
                || (dy >= 88 && dy <= 92 && dx <= 182);
            if on_frame {
                buf.extend_from_slice(&[88, 168, 212, 0xFF]);
            } else {
                buf.extend_from_slice(&[b, g, r, 0xFF]);
            }
        }
    }
    (w, h, buf)
}

// ============================================================================
// Physical Host Emergency Exit & Lock Screen Hotkey
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyKey {
    Letter(u8), // b'A'..=b'Z'
    Digit(u8),  // b'0'..=b'9'
    F(u8),      // 1..=12
    Escape,
    Space,
    Enter,
    Backspace,
    Tab,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedHotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
    pub key: HotkeyKey,
}

impl ParsedHotkey {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut meta = false;
        let mut main_key: Option<HotkeyKey> = None;

        for token in trimmed.split('+').map(|t| t.trim()).filter(|t| !t.is_empty()) {
            let upper = token.to_ascii_uppercase();
            match upper.as_str() {
                "CTRL" | "CONTROL" => ctrl = true,
                "ALT" | "OPTION" | "OPT" => alt = true,
                "SHIFT" => shift = true,
                "META" | "SUPER" | "WIN" | "WINDOWS" | "CMD" | "COMMAND" => meta = true,
                "ESC" | "ESCAPE" => main_key = Some(HotkeyKey::Escape),
                "SPACE" => main_key = Some(HotkeyKey::Space),
                "ENTER" | "RETURN" => main_key = Some(HotkeyKey::Enter),
                "BACKSPACE" | "BKSP" => main_key = Some(HotkeyKey::Backspace),
                "TAB" => main_key = Some(HotkeyKey::Tab),
                s if s.len() == 1 && s.as_bytes()[0].is_ascii_uppercase() => {
                    main_key = Some(HotkeyKey::Letter(s.as_bytes()[0]));
                }
                s if s.len() == 1 && s.as_bytes()[0].is_ascii_digit() => {
                    main_key = Some(HotkeyKey::Digit(s.as_bytes()[0]));
                }
                s if s.starts_with('F') && s.len() <= 3 => {
                    if let Ok(n) = s[1..].parse::<u8>() {
                        if (1..=12).contains(&n) {
                            main_key = Some(HotkeyKey::F(n));
                        } else {
                            return None;
                        }
                    } else {
                        return None;
                    }
                }
                _ => return None,
            }
        }

        let key = main_key?;
        // Require at least one modifier (Ctrl/Alt/Shift/Meta) so ordinary typing cannot trigger exit.
        if !(ctrl || alt || shift || meta) {
            return None;
        }
        Some(Self {
            ctrl,
            alt,
            shift,
            meta,
            key,
        })
    }

    pub fn canonical_string(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.ctrl {
            parts.push("Ctrl".to_owned());
        }
        if self.alt {
            parts.push("Alt".to_owned());
        }
        if self.shift {
            parts.push("Shift".to_owned());
        }
        if self.meta {
            parts.push("Meta".to_owned());
        }
        let k = match self.key {
            HotkeyKey::Letter(c) => (c as char).to_string(),
            HotkeyKey::Digit(d) => (d as char).to_string(),
            HotkeyKey::F(n) => format!("F{}", n),
            HotkeyKey::Escape => "Escape".to_owned(),
            HotkeyKey::Space => "Space".to_owned(),
            HotkeyKey::Enter => "Enter".to_owned(),
            HotkeyKey::Backspace => "Backspace".to_owned(),
            HotkeyKey::Tab => "Tab".to_owned(),
        };
        parts.push(k);
        parts.join("+")
    }
}

pub fn is_local_exit_lock_hotkey_enabled() -> bool {
    let v = Config::get_option(OPTION_ENABLE_LOCAL_EXIT_LOCK_HOTKEY);
    !matches!(v.as_str(), "N" | "n" | "false" | "0")
}

pub fn configured_local_exit_lock_hotkey_string() -> String {
    let raw = Config::get_option(OPTION_LOCAL_EXIT_LOCK_HOTKEY);
    if let Some(parsed) = ParsedHotkey::parse(&raw) {
        parsed.canonical_string()
    } else {
        DEFAULT_LOCAL_EXIT_LOCK_HOTKEY.to_owned()
    }
}

pub fn configured_local_exit_lock_hotkey() -> Option<ParsedHotkey> {
    if !is_local_exit_lock_hotkey_enabled() {
        return None;
    }
    let raw = Config::get_option(OPTION_LOCAL_EXIT_LOCK_HOTKEY);
    ParsedHotkey::parse(&raw).or_else(|| ParsedHotkey::parse(DEFAULT_LOCAL_EXIT_LOCK_HOTKEY))
}

#[cfg(target_os = "macos")]
pub fn sync_macos_hotkey_config() {
    crate::privacy_mode::macos::sync_hotkey_config(
        configured_local_exit_lock_hotkey(),
        ACTIVE_CONN_COUNT.load(Ordering::Acquire) > 0,
    );
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn on_active_connection_count_changed(conn_count: usize, remote_count: usize) {
    ACTIVE_CONN_COUNT.store(conn_count, Ordering::Release);
    ACTIVE_REMOTE_COUNT.store(remote_count, Ordering::Release);
    refresh_hotkey_watchers_on_option_change();
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn refresh_hotkey_watchers_on_option_change() {
    let has_conns = ACTIVE_CONN_COUNT.load(Ordering::Acquire) > 0;

    #[cfg(target_os = "macos")]
    sync_macos_hotkey_config();

    #[cfg(windows)]
    crate::privacy_mode::win_input::sync_passive_hotkey_watch(has_conns);

    #[cfg(target_os = "linux")]
    crate::privacy_mode::linux::sync_passive_hotkey_watch(has_conns);
}

#[inline]
pub fn has_active_incoming_connections() -> bool {
    ACTIVE_CONN_COUNT.load(Ordering::Acquire) > 0
}

/// Invoked when the physical host keyboard presses the configured exit-and-lock shortcut.
/// Immediately tears down any privacy wallpaper & input block, disconnects all remote
/// control sessions, and locks the host OS screen.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn trigger_local_emergency_exit_and_lock(reason: &str) {
    if !is_local_exit_lock_hotkey_enabled() {
        return;
    }
    let in_privacy = crate::privacy_mode::is_in_privacy_mode();
    let has_conns = has_active_incoming_connections()
        || crate::server::AUTHED_CONNS
            .lock()
            .map(|c| !c.is_empty())
            .unwrap_or(false);
    if !in_privacy && !has_conns {
        return;
    }

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let prev = LAST_EMERGENCY_TRIGGER_MS.load(Ordering::Acquire);
    if now_ms > 0 && now_ms.saturating_sub(prev) < 1_500 {
        return;
    }
    LAST_EMERGENCY_TRIGGER_MS.store(now_ms, Ordering::Release);

    log::info!(
        "Physical host emergency shortcut triggered ({}): disconnecting remote sessions and locking screen",
        reason
    );

    let reason_owned = reason.to_owned();
    std::thread::spawn(move || {
        // 1. Release privacy wallpaper & physical input grab first so OS lock screen transitions cleanly.
        let _ = crate::privacy_mode::turn_off_privacy(
            crate::privacy_mode::INVALID_PRIVACY_MODE_CONN_ID,
            Some(crate::privacy_mode::PrivacyModeState::OffByPeer),
        );

        // 2. Kick/close all active authorized connections.
        if let Ok(conns) = crate::server::AUTHED_CONNS.lock() {
            for c in conns.iter() {
                let _ = c.sender.send(crate::ipc::Data::Close);
            }
        }

        // 3. Brief settle (80ms) on macOS/Wayland so window overlay teardown commits before lock screen.
        std::thread::sleep(std::time::Duration::from_millis(80));

        // 4. Lock the host OS screen reliably.
        log::info!("Locking host screen after local shortcut ({})", reason_owned);
        reliable_lock_host_screen();
    });
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn reliable_lock_host_screen() {
    #[cfg(target_os = "macos")]
    {
        crate::privacy_mode::macos::lock_screen_immediate();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("loginctl")
            .arg("lock-session")
            .spawn();
        let _ = std::process::Command::new("loginctl")
            .arg("lock-sessions")
            .spawn();
        let _ = std::process::Command::new("dbus-send")
            .args([
                "--session",
                "--type=method_call",
                "--dest=org.freedesktop.ScreenSaver",
                "/ScreenSaver",
                "org.freedesktop.ScreenSaver.Lock",
            ])
            .spawn();
        crate::platform::lock_screen();
    }
    #[cfg(windows)]
    {
        crate::platform::lock_screen();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_normalizes_hotkeys() {
        let hk = ParsedHotkey::parse("ctrl + alt + shift + l").expect("valid hotkey");
        assert!(hk.ctrl && hk.alt && hk.shift && !hk.meta);
        assert_eq!(hk.key, HotkeyKey::Letter(b'L'));
        assert_eq!(hk.canonical_string(), "Ctrl+Alt+Shift+L");

        let mac_hk = ParsedHotkey::parse("Cmd+Opt+Escape").expect("valid mac hotkey");
        assert!(!mac_hk.ctrl && mac_hk.alt && !mac_hk.shift && mac_hk.meta);
        assert_eq!(mac_hk.key, HotkeyKey::Escape);
        assert_eq!(mac_hk.canonical_string(), "Alt+Meta+Escape");

        // Reject bare single key without modifiers
        assert!(ParsedHotkey::parse("L").is_none());
        assert!(ParsedHotkey::parse("F12").is_none());
        assert!(ParsedHotkey::parse("Ctrl+").is_none());
    }

    #[test]
    fn roundtrips_chunked_wallpaper_upload() {
        let mut img = image::RgbaImage::new(64, 36);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = image::Rgba([(x * 3) as u8, (y * 5) as u8, 180, 255]);
        }
        let tmp_dir = std::env::temp_dir();
        let src_path = tmp_dir.join("laoluandesk_test_src_wallpaper.png");
        img.save(&src_path).expect("write test png");

        let wire_msgs =
            encode_image_file_for_upload(src_path.to_string_lossy().as_ref()).expect("encode");
        assert!(wire_msgs.len() >= 3);
        assert!(wire_msgs[0].starts_with(WIRE_BEGIN_PREFIX));
        assert_eq!(wire_msgs.last().map(String::as_str), Some(WIRE_COMMIT));

        for m in &wire_msgs[..wire_msgs.len() - 1] {
            assert!(is_wire_upload_message(m));
            let res = handle_server_upload_message(9991, m).expect("chunk ok");
            assert!(res.is_none());
        }
        let _ = std::fs::remove_file(&src_path);
    }
}
