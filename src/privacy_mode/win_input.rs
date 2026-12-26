use crate::privacy_wallpaper::{HotkeyKey, ParsedHotkey};
use hbb_common::{allow_err, bail, lazy_static, log, ResultType};
use std::{
    io::Error,
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc::{channel, Sender},
        Mutex,
    },
};
use winapi::{
    ctypes::c_int,
    shared::{
        minwindef::{DWORD, FALSE, HMODULE, LPARAM, LRESULT, UINT, WPARAM},
        ntdef::NULL,
        windef::{HHOOK, POINT},
    },
    um::{libloaderapi::GetModuleHandleExA, processthreadsapi::GetCurrentThreadId, winuser::*},
};

const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 2;
const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 4;

const WM_USER_EXIT_HOOK: u32 = WM_USER + 1;

static BLOCKING_ACTIVE: AtomicBool = AtomicBool::new(false);
static PASSIVE_HOTKEY_ACTIVE: AtomicBool = AtomicBool::new(false);
// Bitmask of currently held physical modifiers: bit0=Ctrl, bit1=Alt, bit2=Shift, bit3=Meta(Win)
static PHYS_MODS_HELD: AtomicU8 = AtomicU8::new(0);

lazy_static::lazy_static! {
    static ref CUR_HOOK_THREAD_ID: Mutex<DWORD> = Mutex::new(0);
}

fn do_hook(tx: Sender<String>) -> ResultType<(HHOOK, HHOOK)> {
    let invalid_ret = (0 as HHOOK, 0 as HHOOK);

    let mut cur_hook_thread_id = CUR_HOOK_THREAD_ID.lock().unwrap();
    if *cur_hook_thread_id != 0 {
        tx.send("".to_owned())?;
        return Ok(invalid_ret);
    }

    unsafe {
        let mut hm_keyboard = 0 as HMODULE;
        if 0 == GetModuleHandleExA(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            DefWindowProcA as _,
            &mut hm_keyboard as _,
        ) {
            tx.send(format!(
                "Failed to GetModuleHandleExA, error: {}",
                Error::last_os_error()
            ))?;
            return Ok(invalid_ret);
        }
        let mut hm_mouse = 0 as HMODULE;
        if 0 == GetModuleHandleExA(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            DefWindowProcA as _,
            &mut hm_mouse as _,
        ) {
            tx.send(format!(
                "Failed to GetModuleHandleExA, error: {}",
                Error::last_os_error()
            ))?;
            return Ok(invalid_ret);
        }

        let hook_keyboard = SetWindowsHookExA(
            WH_KEYBOARD_LL,
            Some(privacy_mode_hook_keyboard),
            hm_keyboard,
            0,
        );
        if hook_keyboard.is_null() {
            tx.send(format!(
                "SetWindowsHookExA keyboard, error {}",
                Error::last_os_error()
            ))?;
            return Ok(invalid_ret);
        }

        let hook_mouse = SetWindowsHookExA(WH_MOUSE_LL, Some(privacy_mode_hook_mouse), hm_mouse, 0);
        if hook_mouse.is_null() {
            if FALSE == UnhookWindowsHookEx(hook_keyboard) {
                log::error!(
                    "UnhookWindowsHookEx keyboard, error {}",
                    Error::last_os_error()
                );
            }
            tx.send(format!(
                "SetWindowsHookExA mouse, error {}",
                Error::last_os_error()
            ))?;
            return Ok(invalid_ret);
        }

        *cur_hook_thread_id = GetCurrentThreadId();
        PHYS_MODS_HELD.store(0, Ordering::Release);
        tx.send("".to_owned())?;
        Ok((hook_keyboard, hook_mouse))
    }
}

fn ensure_hook_thread_running() -> ResultType<()> {
    if *CUR_HOOK_THREAD_ID.lock().unwrap() != 0 {
        return Ok(());
    }
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let hook_keyboard;
        let hook_mouse;
        unsafe {
            match do_hook(tx.clone()) {
                Ok(hooks) => {
                    hook_keyboard = hooks.0;
                    hook_mouse = hooks.1;
                }
                Err(e) => {
                    allow_err!(tx.send(format!("Unexpected err when hook {}", e)));
                    return;
                }
            }
            if hook_keyboard.is_null() {
                return;
            }

            let mut msg = MSG {
                hwnd: NULL as _,
                message: 0 as _,
                wParam: 0 as _,
                lParam: 0 as _,
                time: 0 as _,
                pt: POINT { x: 0, y: 0 },
            };
            while FALSE != GetMessageA(&mut msg, NULL as _, 0, 0) {
                if msg.message == WM_USER_EXIT_HOOK {
                    break;
                }
                TranslateMessage(&msg);
                DispatchMessageA(&msg);
            }

            let _ = UnhookWindowsHookEx(hook_keyboard as _);
            let _ = UnhookWindowsHookEx(hook_mouse as _);
            PHYS_MODS_HELD.store(0, Ordering::Release);
            *CUR_HOOK_THREAD_ID.lock().unwrap() = 0;
        }
    });

    match rx.recv() {
        Ok(msg) if msg.is_empty() => Ok(()),
        Ok(msg) => bail!(msg),
        Err(e) => bail!("Failed to wait hook result {}", e),
    }
}

fn stop_hook_thread_if_idle() -> ResultType<()> {
    if BLOCKING_ACTIVE.load(Ordering::Acquire) || PASSIVE_HOTKEY_ACTIVE.load(Ordering::Acquire) {
        return Ok(());
    }
    unsafe {
        let cur_hook_thread_id = CUR_HOOK_THREAD_ID.lock().unwrap();
        if *cur_hook_thread_id != 0 {
            if FALSE == PostThreadMessageA(*cur_hook_thread_id, WM_USER_EXIT_HOOK, 0, 0) {
                bail!(
                    "Failed to post message to exit hook, error {}",
                    Error::last_os_error()
                );
            }
        }
    }
    Ok(())
}

pub fn hook() -> ResultType<()> {
    BLOCKING_ACTIVE.store(true, Ordering::Release);
    if let Err(e) = ensure_hook_thread_running() {
        BLOCKING_ACTIVE.store(false, Ordering::Release);
        return Err(e);
    }
    Ok(())
}

pub fn unhook() -> ResultType<()> {
    BLOCKING_ACTIVE.store(false, Ordering::Release);
    PHYS_MODS_HELD.store(0, Ordering::Release);
    stop_hook_thread_if_idle()
}

pub fn sync_passive_hotkey_watch(has_active_connections: bool) {
    let want_passive = has_active_connections
        && crate::privacy_wallpaper::configured_local_exit_lock_hotkey().is_some();
    PASSIVE_HOTKEY_ACTIVE.store(want_passive, Ordering::Release);
    if want_passive {
        let _ = ensure_hook_thread_running();
    } else {
        let _ = stop_hook_thread_if_idle();
    }
}

fn modifier_bit_for_vk(vk: u32) -> u8 {
    match vk {
        x if x == VK_CONTROL as u32 || x == VK_LCONTROL as u32 || x == VK_RCONTROL as u32 => 1,
        x if x == VK_MENU as u32 || x == VK_LMENU as u32 || x == VK_RMENU as u32 => 2,
        x if x == VK_SHIFT as u32 || x == VK_LSHIFT as u32 || x == VK_RSHIFT as u32 => 4,
        x if x == VK_LWIN as u32 || x == VK_RWIN as u32 => 8,
        _ => 0,
    }
}

fn vk_matches_hotkey_key(vk: u32, key: HotkeyKey) -> bool {
    match key {
        HotkeyKey::Letter(ch) => vk == ch as u32,
        HotkeyKey::Digit(d) => vk == d as u32,
        HotkeyKey::F(n) => vk == (VK_F1 as u32 + (n as u32 - 1)),
        HotkeyKey::Escape => vk == VK_ESCAPE as u32,
        HotkeyKey::Space => vk == VK_SPACE as u32,
        HotkeyKey::Enter => vk == VK_RETURN as u32,
        HotkeyKey::Backspace => vk == VK_BACK as u32,
        HotkeyKey::Tab => vk == VK_TAB as u32,
    }
}

fn check_physical_hotkey(vk: u32, held_mask: u8, hk: &ParsedHotkey) -> bool {
    let ctrl = (held_mask & 1) != 0;
    let alt = (held_mask & 2) != 0;
    let shift = (held_mask & 4) != 0;
    let meta = (held_mask & 8) != 0;
    ctrl == hk.ctrl
        && alt == hk.alt
        && shift == hk.shift
        && meta == hk.meta
        && vk_matches_hotkey_key(vk, hk.key)
}

#[no_mangle]
pub extern "system" fn privacy_mode_hook_keyboard(
    code: c_int,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if code < 0 {
        return unsafe { CallNextHookEx(NULL as _, code, w_param, l_param) };
    }

    let ks = l_param as PKBDLLHOOKSTRUCT;
    let msg = w_param as UINT;

    unsafe {
        let is_remote_injected = (*ks).dwExtraInfo == enigo::ENIGO_INPUT_EXTRA_VALUE
            || ((*ks).flags & LLKHF_INJECTED) != 0;
        if !is_remote_injected {
            let vk = (*ks).vkCode;
            let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
            let mod_bit = modifier_bit_for_vk(vk);
            if mod_bit != 0 {
                if is_down {
                    PHYS_MODS_HELD.fetch_or(mod_bit, Ordering::AcqRel);
                } else if is_up {
                    PHYS_MODS_HELD.fetch_and(!mod_bit, Ordering::AcqRel);
                }
            } else if is_down {
                let mut held = PHYS_MODS_HELD.load(Ordering::Acquire);
                if ((*ks).flags & LLKHF_ALTDOWN) != 0 {
                    held |= 2;
                }
                if let Some(hk) = crate::privacy_wallpaper::configured_local_exit_lock_hotkey() {
                    if check_physical_hotkey(vk, held, &hk) {
                        crate::privacy_wallpaper::trigger_local_emergency_exit_and_lock(
                            "windows-llhook",
                        );
                        return 1;
                    }
                }
            }

            if BLOCKING_ACTIVE.load(Ordering::Acquire) {
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(NULL as _, code, w_param, l_param) }
}

#[no_mangle]
pub extern "system" fn privacy_mode_hook_mouse(
    code: c_int,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if code < 0 {
        return unsafe { CallNextHookEx(NULL as _, code, w_param, l_param) };
    }

    let ms = l_param as PMOUSEHOOKSTRUCT;
    unsafe {
        if BLOCKING_ACTIVE.load(Ordering::Acquire) && (*ms).dwExtraInfo != enigo::ENIGO_INPUT_EXTRA_VALUE {
            return 1;
        }
    }
    unsafe { CallNextHookEx(NULL as _, code, w_param, l_param) }
}
