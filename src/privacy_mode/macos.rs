use super::{PrivacyMode, PrivacyModeState};
use crate::privacy_wallpaper::{HotkeyKey, ParsedHotkey};
use hbb_common::{anyhow::anyhow, ResultType};
use scrap::{Display, Frame, PixelBuffer, Pixfmt, TraitCapturer};
use std::{
    ffi::{c_void, CString},
    io,
    path::Path,
    time::Duration,
};

extern "C" {
    fn MacSetPrivacyModeWithWallpaper(
        on: bool,
        wallpaper_path_utf8: *const i8,
        fallback_bgra: *const u8,
        fallback_w: u32,
        fallback_h: u32,
    ) -> bool;
    fn MacReloadPrivacyWallpaper(wallpaper_path_utf8: *const i8);
    fn MacConfigureLocalExitHotkey(
        enabled: bool,
        ctrl: bool,
        alt: bool,
        shift: bool,
        meta: bool,
        mac_keycode: i32,
        has_active_sessions: bool,
    );
    fn MacLockScreenImmediate();
    fn MacIsPrivacyOverlayActive() -> bool;
    fn MacPrivacyCapturerCreate(display_id: u32, target_w: u32, target_h: u32) -> *mut c_void;
    fn MacPrivacyCapturerNextFrame(
        handle: *mut c_void,
        out_bgra: *mut u8,
        out_len: usize,
        last_seq: *mut u64,
    ) -> bool;
    fn MacPrivacyCapturerDestroy(handle: *mut c_void);
}

#[no_mangle]
pub extern "C" fn RustOnMacLocalExitAndLockHotkey() {
    crate::privacy_wallpaper::trigger_local_emergency_exit_and_lock("macos-cgeventtap");
}

pub const PRIVACY_MODE_IMPL: &str = "privacy_mode_impl_macos";

pub struct PrivacyModeImpl {
    impl_key: String,
    conn_id: i32,
}

impl PrivacyModeImpl {
    pub fn new(impl_key: &str) -> Self {
        Self {
            impl_key: impl_key.to_owned(),
            conn_id: 0,
        }
    }
}

fn current_wallpaper_cstr() -> Option<CString> {
    let p = crate::privacy_wallpaper::privacy_wallpaper_path();
    if p.is_file() {
        CString::new(p.to_string_lossy().as_bytes()).ok()
    } else {
        None
    }
}

pub fn reload_wallpaper(path: &Path) {
    if let Ok(cstr) = CString::new(path.to_string_lossy().as_bytes()) {
        unsafe {
            MacReloadPrivacyWallpaper(cstr.as_ptr());
        }
    }
}

pub fn lock_screen_immediate() {
    unsafe {
        MacLockScreenImmediate();
    }
}

pub fn sync_hotkey_config(hotkey: Option<ParsedHotkey>, has_active_sessions: bool) {
    match hotkey {
        Some(hk) => {
            if let Some(kc) = hotkey_key_to_mac_keycode(hk.key) {
                unsafe {
                    MacConfigureLocalExitHotkey(
                        true,
                        hk.ctrl,
                        hk.alt,
                        hk.shift,
                        hk.meta,
                        kc,
                        has_active_sessions,
                    );
                }
                return;
            }
        }
        None => {}
    }
    unsafe {
        MacConfigureLocalExitHotkey(false, false, false, false, false, -1, false);
    }
}

fn hotkey_key_to_mac_keycode(k: HotkeyKey) -> Option<i32> {
    // Standard macOS virtual keycodes (HIToolbox/Events.h)
    let code = match k {
        HotkeyKey::Letter(b'A') => 0x00,
        HotkeyKey::Letter(b'S') => 0x01,
        HotkeyKey::Letter(b'D') => 0x02,
        HotkeyKey::Letter(b'F') => 0x03,
        HotkeyKey::Letter(b'H') => 0x04,
        HotkeyKey::Letter(b'G') => 0x05,
        HotkeyKey::Letter(b'Z') => 0x06,
        HotkeyKey::Letter(b'X') => 0x07,
        HotkeyKey::Letter(b'C') => 0x08,
        HotkeyKey::Letter(b'V') => 0x09,
        HotkeyKey::Letter(b'B') => 0x0B,
        HotkeyKey::Letter(b'Q') => 0x0C,
        HotkeyKey::Letter(b'W') => 0x0D,
        HotkeyKey::Letter(b'E') => 0x0E,
        HotkeyKey::Letter(b'R') => 0x0F,
        HotkeyKey::Letter(b'Y') => 0x10,
        HotkeyKey::Letter(b'T') => 0x11,
        HotkeyKey::Digit(b'1') => 0x12,
        HotkeyKey::Digit(b'2') => 0x13,
        HotkeyKey::Digit(b'3') => 0x14,
        HotkeyKey::Digit(b'4') => 0x15,
        HotkeyKey::Digit(b'6') => 0x16,
        HotkeyKey::Digit(b'5') => 0x17,
        HotkeyKey::Digit(b'9') => 0x19,
        HotkeyKey::Digit(b'7') => 0x1A,
        HotkeyKey::Digit(b'8') => 0x1C,
        HotkeyKey::Digit(b'0') => 0x1D,
        HotkeyKey::Letter(b'O') => 0x1F,
        HotkeyKey::Letter(b'U') => 0x20,
        HotkeyKey::Letter(b'I') => 0x22,
        HotkeyKey::Letter(b'P') => 0x23,
        HotkeyKey::Enter => 0x24,
        HotkeyKey::Letter(b'L') => 0x25,
        HotkeyKey::Letter(b'J') => 0x26,
        HotkeyKey::Letter(b'K') => 0x28,
        HotkeyKey::Letter(b'N') => 0x2D,
        HotkeyKey::Letter(b'M') => 0x2E,
        HotkeyKey::Tab => 0x30,
        HotkeyKey::Space => 0x31,
        HotkeyKey::Backspace => 0x33,
        HotkeyKey::Escape => 0x35,
        HotkeyKey::F(1) => 0x7A,
        HotkeyKey::F(2) => 0x78,
        HotkeyKey::F(3) => 0x63,
        HotkeyKey::F(4) => 0x76,
        HotkeyKey::F(5) => 0x60,
        HotkeyKey::F(6) => 0x61,
        HotkeyKey::F(7) => 0x62,
        HotkeyKey::F(8) => 0x64,
        HotkeyKey::F(9) => 0x65,
        HotkeyKey::F(10) => 0x6D,
        HotkeyKey::F(11) => 0x67,
        HotkeyKey::F(12) => 0x6F,
        _ => return None,
    };
    Some(code)
}

impl PrivacyMode for PrivacyModeImpl {
    fn is_async_privacy_mode(&self) -> bool {
        false
    }

    fn init(&self) -> ResultType<()> {
        Ok(())
    }

    fn clear(&mut self) {
        unsafe {
            MacSetPrivacyModeWithWallpaper(false, std::ptr::null(), std::ptr::null(), 0, 0);
        }
        self.conn_id = 0;
    }

    fn turn_on_privacy(&mut self, conn_id: i32) -> ResultType<bool> {
        if self.check_on_conn_id(conn_id)? {
            return Ok(true);
        }
        crate::privacy_wallpaper::sync_macos_hotkey_config();
        let cstr = current_wallpaper_cstr();
        let path_ptr = cstr
            .as_ref()
            .map(|c| c.as_ptr())
            .unwrap_or(std::ptr::null());
        let (fw, fh, fallback_bgra) = crate::privacy_wallpaper::load_wallpaper_bgra8888();
        let success = unsafe {
            MacSetPrivacyModeWithWallpaper(true, path_ptr, fallback_bgra.as_ptr(), fw, fh)
        };
        if !success {
            return Err(anyhow!("Failed to turn on macOS privacy wallpaper mode"));
        }
        self.conn_id = conn_id;
        Ok(true)
    }

    fn turn_off_privacy(
        &mut self,
        conn_id: i32,
        _state: Option<PrivacyModeState>,
    ) -> ResultType<()> {
        self.check_off_conn_id(conn_id)?;
        let success = unsafe {
            MacSetPrivacyModeWithWallpaper(false, std::ptr::null(), std::ptr::null(), 0, 0)
        };
        if !success {
            return Err(anyhow!("Failed to turn off macOS privacy wallpaper mode"));
        }
        self.conn_id = 0;
        crate::privacy_wallpaper::sync_macos_hotkey_config();
        Ok(())
    }

    fn pre_conn_id(&self) -> i32 {
        self.conn_id
    }

    fn get_impl_key(&self) -> &str {
        &self.impl_key
    }
}

impl Drop for PrivacyModeImpl {
    fn drop(&mut self) {
        self.clear();
    }
}

pub fn turn_off_before_lock(conn_id: i32) {
    if super::get_privacy_mode_conn_id() == Some(conn_id) {
        if let Some(Err(e)) = super::turn_off_privacy(conn_id, None) {
            hbb_common::log::error!("Failed to turn off privacy mode before locking: {}", e);
        }
    }
}

pub struct MacPrivacyCapturer {
    handle: *mut c_void,
    width: usize,
    height: usize,
    buffer: Vec<u8>,
    last_seq: u64,
}

unsafe impl Send for MacPrivacyCapturer {}

impl Drop for MacPrivacyCapturer {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                MacPrivacyCapturerDestroy(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

impl TraitCapturer for MacPrivacyCapturer {
    fn frame<'a>(&'a mut self, timeout: Duration) -> io::Result<Frame<'a>> {
        let got = unsafe {
            MacPrivacyCapturerNextFrame(
                self.handle,
                self.buffer.as_mut_ptr(),
                self.buffer.len(),
                &mut self.last_seq,
            )
        };
        if got {
            Ok(Frame::PixelBuffer(PixelBuffer::new(
                &self.buffer,
                Pixfmt::BGRA,
                self.width,
                self.height,
            )))
        } else {
            if !timeout.is_zero() {
                std::thread::sleep(timeout.min(Duration::from_millis(16)));
            }
            Err(io::ErrorKind::WouldBlock.into())
        }
    }
}

pub fn create_capturer(display: &Display) -> ResultType<Option<Box<dyn TraitCapturer>>> {
    if !unsafe { MacIsPrivacyOverlayActive() } {
        return Ok(None);
    }
    if !crate::platform::macos::is_can_screen_recording(false) {
        std::thread::sleep(Duration::from_secs(3));
        hbb_common::bail!("macOS Screen Recording permission not granted");
    }
    let width = display.width().max(1);
    let height = display.height().max(1);
    let display_id: u32 = display
        .name()
        .parse::<u32>()
        .unwrap_or(0);
    let handle = unsafe { MacPrivacyCapturerCreate(display_id, width as u32, height as u32) };
    if handle.is_null() {
        return Ok(None);
    }
    Ok(Some(Box::new(MacPrivacyCapturer {
        handle,
        width,
        height,
        buffer: vec![0u8; width * height * 4],
        last_seq: 0,
    })))
}
