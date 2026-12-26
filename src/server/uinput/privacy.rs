//! Local input blocking and physical-keyboard emergency exit-and-lock hotkey
//! detection for Linux. `--server` asks the root service on the control channel;
//! the service grabs (or passively watches) local keyboards and pointers while
//! ignoring `laoluandesk`'s own virtual `uinput` devices.

use super::{session::Connection, IPC_CONN_TIMEOUT, IPC_POSTFIX_CONTROL};
use crate::{
    ipc::{self, Data},
    privacy_wallpaper::{HotkeyKey, ParsedHotkey},
};
use evdev::{Device, EventType, InputEvent, Key};
use hbb_common::{bail, libc, log, throttled_log, tokio, ResultType};
use std::{
    collections::{HashMap, HashSet},
    os::unix::io::AsRawFd,
    path::{Path, PathBuf},
    time::Duration,
};

const GRAB_TIMEOUT_MS: u64 = 3_000;
const RESCAN_INTERVAL: Duration = Duration::from_secs(1);
const POLL_KEYS_INTERVAL: Duration = Duration::from_millis(25);
/// A toggle at a time: the peer sets the pace.
const LOG_INTERVAL: Duration = Duration::from_secs(60);
/// Handled by logind.
const SYSTEM_KEYS: &[Key] = &[
    Key::KEY_POWER,
    Key::KEY_SLEEP,
    Key::KEY_WAKEUP,
    Key::KEY_SUSPEND,
];
/// The devices laoluandesk/RustDesk creates to inject remote input.
const OWN_DEVICES: &[&str] = &[
    "RustDesk UInput Keyboard",
    "mouce-library-fake-mouse",
    "RustDesk DRM display wake",
];

/// Returns the connection that keeps local input blocked; dropping it releases the devices.
pub(crate) async fn block_local_input_with_hotkey(
    hotkey: Option<String>,
) -> ResultType<ipc::ConnectionTmpl<parity_tokio_ipc::ConnectionClient>> {
    let mut conn = ipc::connect(IPC_CONN_TIMEOUT, IPC_POSTFIX_CONTROL).await?;
    conn.send(&Data::Control(ipc::DataControl::BlockLocalInputWithHotkey(
        hotkey,
    )))
    .await?;
    match conn.next_timeout(GRAB_TIMEOUT_MS).await? {
        Some(Data::Empty) => Ok(conn),
        _ => bail!("The laoluandesk service could not block local input"),
    }
}

/// Opens a non-grabbing physical-keyboard watcher in the root service while remote sessions are active.
pub(crate) async fn watch_local_exit_hotkey(
    hotkey: String,
) -> ResultType<ipc::ConnectionTmpl<parity_tokio_ipc::ConnectionClient>> {
    let mut conn = ipc::connect(IPC_CONN_TIMEOUT, IPC_POSTFIX_CONTROL).await?;
    conn.send(&Data::Control(ipc::DataControl::WatchLocalExitHotkey(
        hotkey,
    )))
    .await?;
    match conn.next_timeout(GRAB_TIMEOUT_MS).await? {
        Some(Data::Empty) => Ok(conn),
        _ => bail!("The laoluandesk service could not start local hotkey watcher"),
    }
}

/// Exists while local input is blocked. A stopped service ends without removing it, which tells
/// the unit's `ExecStopPost` that a blackout may be left.
pub(crate) fn marker_path() -> String {
    hbb_common::config::Config::ipc_path("_uinput_privacy")
}

/// Serves one `BlockLocalInput` / `BlockLocalInputWithHotkey` request.
pub(super) async fn hold(stream: &mut Connection, hotkey_raw: Option<String>) {
    let parsed_hotkey = hotkey_raw.as_deref().and_then(ParsedHotkey::parse);
    let mut grab = DeviceSet::new(true);
    if let Err(err) = grab.scan() {
        throttled_log!(
            LOG_INTERVAL,
            error,
            "Privacy mode: failed to block local input: {}",
            err
        );
        return;
    }
    if let Err(err) = std::fs::File::create(marker_path()) {
        throttled_log!(
            LOG_INTERVAL,
            error,
            "Privacy mode: failed to create the stop marker: {}",
            err
        );
        return;
    }
    if let Err(err) = stream.send(&Data::Empty).await {
        throttled_log!(
            LOG_INTERVAL,
            error,
            "Privacy mode: failed to confirm blocked input: {}",
            err
        );
        return;
    }
    throttled_log!(
        LOG_INTERVAL,
        info,
        "Privacy mode: blocked {} local input devices",
        grab.devices.len()
    );
    let mut rescan = tokio::time::interval(RESCAN_INTERVAL);
    let mut key_poll = tokio::time::interval(POLL_KEYS_INTERVAL);
    let mut tracker = PhysicalHotkeyTracker::default();
    loop {
        tokio::select! {
            _ = stream.next() => break,
            _ = key_poll.tick() => {
                if grab.poll_for_hotkey(parsed_hotkey.as_ref(), &mut tracker) {
                    log::info!("Privacy mode: physical emergency exit-and-lock shortcut pressed");
                    grab.release_all();
                    let _ = stream.send(&Data::LocalExitAndLockTriggered).await;
                    let _ = std::process::Command::new("loginctl").arg("lock-sessions").spawn();
                    break;
                }
            }
            _ = rescan.tick() => {
                if let Err(err) = grab.scan() {
                    throttled_log!(LOG_INTERVAL, error, "Privacy mode: stopped blocking local input: {}", err);
                    break;
                }
            }
        }
    }
    throttled_log!(LOG_INTERVAL, info, "Privacy mode: released local input");
}

/// Passively watches physical keyboards (without grabbing) for the emergency exit-and-lock shortcut.
pub(super) async fn watch_only(stream: &mut Connection, hotkey_raw: String) {
    let Some(parsed_hotkey) = ParsedHotkey::parse(&hotkey_raw) else {
        return;
    };
    let mut watcher = DeviceSet::new(false);
    let _ = watcher.scan();
    if stream.send(&Data::Empty).await.is_err() {
        return;
    }
    let mut rescan = tokio::time::interval(Duration::from_secs(2));
    let mut key_poll = tokio::time::interval(POLL_KEYS_INTERVAL);
    let mut tracker = PhysicalHotkeyTracker::default();
    loop {
        tokio::select! {
            _ = stream.next() => break,
            _ = key_poll.tick() => {
                if watcher.poll_for_hotkey(Some(&parsed_hotkey), &mut tracker) {
                    log::info!("Passive watcher: physical emergency exit-and-lock shortcut pressed");
                    let _ = stream.send(&Data::LocalExitAndLockTriggered).await;
                    let _ = std::process::Command::new("loginctl").arg("lock-sessions").spawn();
                    break;
                }
            }
            _ = rescan.tick() => {
                let _ = watcher.scan();
            }
        }
    }
}

#[derive(Default)]
struct PhysicalHotkeyTracker {
    held_mods: HashSet<Key>,
}

impl PhysicalHotkeyTracker {
    fn feed(&mut self, key: Key, value: i32, target: Option<&ParsedHotkey>) -> bool {
        let is_mod = matches!(
            key,
            Key::KEY_LEFTCTRL
                | Key::KEY_RIGHTCTRL
                | Key::KEY_LEFTALT
                | Key::KEY_RIGHTALT
                | Key::KEY_LEFTSHIFT
                | Key::KEY_RIGHTSHIFT
                | Key::KEY_LEFTMETA
                | Key::KEY_RIGHTMETA
        );
        if is_mod {
            if value == 0 {
                self.held_mods.remove(&key);
            } else {
                self.held_mods.insert(key);
            }
            return false;
        }
        // Trigger on initial KeyDown (`value == 1`)
        if value != 1 {
            return false;
        }
        let Some(hk) = target else {
            return false;
        };
        let ctrl = self.held_mods.contains(&Key::KEY_LEFTCTRL)
            || self.held_mods.contains(&Key::KEY_RIGHTCTRL);
        let alt = self.held_mods.contains(&Key::KEY_LEFTALT)
            || self.held_mods.contains(&Key::KEY_RIGHTALT);
        let shift = self.held_mods.contains(&Key::KEY_LEFTSHIFT)
            || self.held_mods.contains(&Key::KEY_RIGHTSHIFT);
        let meta = self.held_mods.contains(&Key::KEY_LEFTMETA)
            || self.held_mods.contains(&Key::KEY_RIGHTMETA);

        if ctrl == hk.ctrl && alt == hk.alt && shift == hk.shift && meta == hk.meta {
            return matches_evdev_key(key, hk.key);
        }
        false
    }
}

fn matches_evdev_key(ev_key: Key, target: HotkeyKey) -> bool {
    match target {
        HotkeyKey::Letter(ch) => {
            let expected = match ch {
                b'A' => Key::KEY_A,
                b'B' => Key::KEY_B,
                b'C' => Key::KEY_C,
                b'D' => Key::KEY_D,
                b'E' => Key::KEY_E,
                b'F' => Key::KEY_F,
                b'G' => Key::KEY_G,
                b'H' => Key::KEY_H,
                b'I' => Key::KEY_I,
                b'J' => Key::KEY_J,
                b'K' => Key::KEY_K,
                b'L' => Key::KEY_L,
                b'M' => Key::KEY_M,
                b'N' => Key::KEY_N,
                b'O' => Key::KEY_O,
                b'P' => Key::KEY_P,
                b'Q' => Key::KEY_Q,
                b'R' => Key::KEY_R,
                b'S' => Key::KEY_S,
                b'T' => Key::KEY_T,
                b'U' => Key::KEY_U,
                b'V' => Key::KEY_V,
                b'W' => Key::KEY_W,
                b'X' => Key::KEY_X,
                b'Y' => Key::KEY_Y,
                b'Z' => Key::KEY_Z,
                _ => return false,
            };
            ev_key == expected
        }
        HotkeyKey::Digit(d) => {
            let expected = match d {
                b'0' => Key::KEY_0,
                b'1' => Key::KEY_1,
                b'2' => Key::KEY_2,
                b'3' => Key::KEY_3,
                b'4' => Key::KEY_4,
                b'5' => Key::KEY_5,
                b'6' => Key::KEY_6,
                b'7' => Key::KEY_7,
                b'8' => Key::KEY_8,
                b'9' => Key::KEY_9,
                _ => return false,
            };
            ev_key == expected
        }
        HotkeyKey::F(n) => {
            let expected = match n {
                1 => Key::KEY_F1,
                2 => Key::KEY_F2,
                3 => Key::KEY_F3,
                4 => Key::KEY_F4,
                5 => Key::KEY_F5,
                6 => Key::KEY_F6,
                7 => Key::KEY_F7,
                8 => Key::KEY_F8,
                9 => Key::KEY_F9,
                10 => Key::KEY_F10,
                11 => Key::KEY_F11,
                12 => Key::KEY_F12,
                _ => return false,
            };
            ev_key == expected
        }
        HotkeyKey::Escape => ev_key == Key::KEY_ESC,
        HotkeyKey::Space => ev_key == Key::KEY_SPACE,
        HotkeyKey::Enter => matches!(ev_key, Key::KEY_ENTER | Key::KEY_KPENTER),
        HotkeyKey::Backspace => ev_key == Key::KEY_BACKSPACE,
        HotkeyKey::Tab => ev_key == Key::KEY_TAB,
    }
}

struct DeviceSet {
    grab_exclusive: bool,
    devices: HashMap<PathBuf, Device>,
}

impl DeviceSet {
    fn new(grab_exclusive: bool) -> Self {
        Self {
            grab_exclusive,
            devices: HashMap::new(),
        }
    }

    fn poll_for_hotkey(
        &mut self,
        target: Option<&ParsedHotkey>,
        tracker: &mut PhysicalHotkeyTracker,
    ) -> bool {
        for device in self.devices.values_mut() {
            if let Ok(events) = device.fetch_events() {
                for ev in events {
                    if ev.event_type() == EventType::KEY {
                        let key = Key::new(ev.code());
                        if tracker.feed(key, ev.value(), target) {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    fn release_all(&mut self) {
        if self.grab_exclusive {
            for device in self.devices.values_mut() {
                device.ungrab().ok();
            }
            std::fs::remove_file(marker_path()).ok();
        }
        self.devices.clear();
    }

    fn scan(&mut self) -> ResultType<()> {
        self.devices
            .retain(|_, device| device.get_key_state().is_ok());
        let mut busy = None;
        let mut foreign_virtual = false;
        for entry in std::fs::read_dir("/dev/input")? {
            let path = entry?.path();
            if !path
                .file_name()
                .map_or(false, |name| name.to_string_lossy().starts_with("event"))
            {
                continue;
            }
            let mut device = match Device::open(&path) {
                Ok(device) => device,
                Err(err)
                    if matches!(
                        err.raw_os_error(),
                        Some(libc::ENOENT | libc::ENODEV | libc::EACCES)
                    ) =>
                {
                    continue
                }
                Err(err) => {
                    if self.grab_exclusive {
                        bail!("{:?}: {}", path, err);
                    } else {
                        continue;
                    }
                }
            };
            if self.devices.contains_key(&path) {
                foreign_virtual |= is_virtual(&path);
                continue;
            }
            let relevant = if self.grab_exclusive {
                is_local_input(&device)
            } else {
                is_local_keyboard(&device)
            };
            if !relevant || is_own(&path, &device) {
                continue;
            }
            set_nonblocking(&device);
            if self.grab_exclusive {
                release_pressed(&mut device);
                match device.grab() {
                    Ok(()) => {
                        log::trace!("Privacy mode: grabbed {:?} {:?}", path, device.name());
                        foreign_virtual |= is_virtual(&path);
                        self.devices.insert(path, device);
                    }
                    Err(err) if err.raw_os_error() == Some(libc::EBUSY) => {
                        busy = Some(path);
                    }
                    Err(err) if err.raw_os_error() == Some(libc::ENODEV) => {}
                    Err(err) => bail!("{:?}: {}", path, err),
                }
            } else {
                self.devices.insert(path, device);
            }
        }
        if self.grab_exclusive {
            if let Some(path) = busy {
                if !foreign_virtual {
                    bail!("{:?} is held by another program", path);
                }
            }
        }
        Ok(())
    }
}

impl Drop for DeviceSet {
    fn drop(&mut self) {
        self.release_all();
    }
}

fn set_nonblocking(device: &Device) {
    let fd = device.as_raw_fd();
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

fn is_local_keyboard(device: &Device) -> bool {
    device.supported_keys().map_or(false, |keys| {
        keys.contains(Key::KEY_A) && keys.contains(Key::KEY_L) && keys.contains(Key::KEY_LEFTCTRL)
    })
}

fn is_local_input(device: &Device) -> bool {
    device.supported_keys().map_or(false, |keys| {
        keys.iter().any(|key| !SYSTEM_KEYS.contains(&key))
    }) || device
        .supported_relative_axes()
        .map_or(false, |axes| axes.iter().next().is_some())
        || device
            .supported_absolute_axes()
            .map_or(false, |axes| axes.iter().next().is_some())
}

fn is_own(path: &Path, device: &Device) -> bool {
    is_virtual(path)
        && device
            .name()
            .map_or(false, |name| OWN_DEVICES.contains(&name))
}

fn is_virtual(path: &Path) -> bool {
    let Some(node) = path.file_name() else {
        return false;
    };
    std::fs::canonicalize(Path::new("/sys/class/input").join(node).join("device"))
        .map_or(false, |sys| sys.starts_with("/sys/devices/virtual"))
}

fn release_pressed(device: &mut Device) {
    let Ok(pressed) = device.get_key_state() else {
        return;
    };
    let mut events: Vec<InputEvent> = pressed
        .iter()
        .map(|key| InputEvent::new(EventType::KEY, key.code(), 0))
        .collect();
    if events.is_empty() {
        return;
    }
    events.push(InputEvent::new(EventType::SYNCHRONIZATION, 0, 0));
    if let Err(err) = device.send_events(&events) {
        throttled_log!(
            LOG_INTERVAL,
            warn,
            "Privacy mode: failed to release pressed keys: {}",
            err
        );
    }
}
