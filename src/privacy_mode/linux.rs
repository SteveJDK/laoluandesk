//! Linux privacy mode. `--server` blacks out every local output through the session's display
//! server, and the root service holds the local keyboards and pointers
//! (`server::uinput::privacy`) for as long as the worker keeps its connection open.

use super::{PrivacyMode, PrivacyModeState, INVALID_PRIVACY_MODE_CONN_ID};
use hbb_common::{
    anyhow::anyhow,
    config::Config,
    log,
    tokio::{self, sync::oneshot},
    ResultType,
};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Mutex, Once,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

mod kwin;
mod mutter;
mod wayland;
mod x11;

pub const PRIVACY_MODE_IMPL: &str = "privacy_mode_impl_linux";

/// How often the blackout is re-applied and checked: other writers, new outputs and lost
/// compositor objects are covered within one tick.
const TICK: Duration = Duration::from_millis(500);
/// Below the 7.5 s that `turn_on_privacy_async` waits.
const TURN_ON_TIMEOUT: Duration = Duration::from_secs(6);
/// Extended timeout when first-time Wayland ScreenCast portal authorization is needed
/// while DRM capture stays live so the remote user can click "Share".
const FIRST_TIME_PORTAL_TURN_ON_TIMEOUT: Duration = Duration::from_secs(55);
const LOCK_WAIT: Duration = Duration::from_secs(2);
/// For logs a peer can repeat by turning privacy mode on and off.
const LOG_INTERVAL: Duration = Duration::from_secs(60);

/// A check still running when a blackout starts would take the new blackout for a stale one.
static REPAIRED: Once = Once::new();
static SUPPRESS_DRM_FOR_PRIVACY: AtomicBool = AtomicBool::new(false);
static CAPTURE_SWITCH_GEN: AtomicU64 = AtomicU64::new(0);
static PASSIVE_WATCH_STOP: Mutex<Option<oneshot::Sender<()>>> = Mutex::new(None);

#[inline]
pub fn is_drm_suppressed_for_privacy() -> bool {
    SUPPRESS_DRM_FOR_PRIVACY.load(Ordering::Acquire)
}

#[inline]
pub fn capture_switch_generation() -> u64 {
    CAPTURE_SWITCH_GEN.load(Ordering::Acquire)
}

struct DrmSuppressGuard {
    active: bool,
}

impl DrmSuppressGuard {
    fn enable() -> Self {
        let prev = SUPPRESS_DRM_FOR_PRIVACY.swap(true, Ordering::AcqRel);
        if !prev {
            CAPTURE_SWITCH_GEN.fetch_add(1, Ordering::AcqRel);
        }
        Self { active: true }
    }
}

impl Drop for DrmSuppressGuard {
    fn drop(&mut self) {
        if self.active {
            let prev = SUPPRESS_DRM_FOR_PRIVACY.swap(false, Ordering::AcqRel);
            if prev {
                CAPTURE_SWITCH_GEN.fetch_add(1, Ordering::AcqRel);
            }
        }
    }
}

struct HyprlandOverlay {
    outputs: wayland::Outputs,
}

impl HyprlandOverlay {
    fn start() -> ResultType<Self> {
        // Mark the layer-shell namespace excluded from PipeWire screen sharing in Hyprland.
        let _ = std::process::Command::new("hyprctl")
            .args([
                "keyword",
                "layerrule",
                "no_screen_share on, match:namespace rustdesk-privacy",
            ])
            .output();
        let _ = std::process::Command::new("hyprctl")
            .args(["keyword", "layerrule", "no_screen_share, rustdesk-privacy"])
            .output();
        let outputs = wayland::start_overlay()?;
        Ok(Self { outputs })
    }
}

impl Blackout for HyprlandOverlay {
    fn tick(&mut self) -> ResultType<()> {
        self.outputs.tick()
    }
}

/// Blacks out the local outputs while it lives; dropping it restores them.
trait Blackout {
    fn tick(&mut self) -> ResultType<()>;
}

enum Backend {
    X11,
    Mutter,
    KWin,
    Hyprland,
    Wlroots,
}

impl Backend {
    fn detect() -> ResultType<Self> {
        if crate::platform::linux::is_x11() {
            return Ok(Self::X11);
        }
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
            && wayland::is_overlay_supported()
        {
            return Ok(Self::Hyprland);
        }
        let bus = dbus::blocking::Connection::new_session()?;
        let has_owner = |name: &str| -> ResultType<bool> {
            let (owned,): (bool,) = bus
                .with_proxy(
                    "org.freedesktop.DBus",
                    "/org/freedesktop/DBus",
                    Duration::from_secs(2),
                )
                .method_call("org.freedesktop.DBus", "NameHasOwner", (name,))?;
            Ok(owned)
        };
        if has_owner(mutter::BUS_NAME)? {
            Ok(Self::Mutter)
        } else if has_owner(kwin::BUS_NAME)? {
            Ok(Self::KWin)
        } else {
            Ok(Self::Wlroots)
        }
    }

    fn is_supported(&self) -> bool {
        match self {
            Self::X11 => x11::is_supported(),
            Self::Mutter => true,
            Self::KWin => kwin::is_supported(),
            Self::Hyprland => wayland::is_overlay_supported(),
            Self::Wlroots => wayland::is_gamma_supported(),
        }
    }

    fn uses_wayland_overlay(&self) -> bool {
        matches!(self, Self::KWin | Self::Hyprland)
    }

    fn start(&self) -> ResultType<Box<dyn Blackout>> {
        Ok(match self {
            Self::X11 => Box::new(x11::X11::start()?),
            Self::Mutter => mutter::start()?,
            Self::KWin => Box::new(kwin::KWin::start()?),
            Self::Hyprland => Box::new(HyprlandOverlay::start()?),
            Self::Wlroots => Box::new(wayland::Gamma::start()?),
        })
    }
}

/// Needs the root service, which blocks local input, and a desktop session (not a greeter).
pub fn is_supported() -> bool {
    if !std::path::Path::new(&Config::ipc_path("_uinput_control")).exists()
        || crate::platform::linux::is_prelogin()
    {
        return false;
    }
    match Backend::detect() {
        Ok(backend) => backend.is_supported(),
        Err(err) => {
            log::warn!("Privacy mode: cannot detect the display server: {}", err);
            false
        }
    }
}

/// Undoes a blackout left behind by a `--server` that was killed while privacy mode was on.
pub fn repair_stale() {
    let spawned = thread::Builder::new()
        .name("privacy-repair".to_owned())
        .spawn(|| REPAIRED.call_once_force(|_| repair()));
    if let Err(err) = spawned {
        log::error!(
            "Privacy mode: failed to start the stale state check: {}",
            err
        );
    }
}

/// The service's `ExecStopPost`: stopping the service kills `--server` before it can undo a
/// blackout, so the check a new `--server` would run is run in the session instead.
pub fn repair_after_stop(arg: Option<&str>) {
    const IN_SESSION: &str = "--in-session";
    if arg == Some(IN_SESSION) {
        repair();
    } else if crate::platform::is_root() {
        let marker = crate::server::uinput::privacy::marker_path();
        if !std::path::Path::new(&marker).exists() {
            return;
        }
        let args = vec!["--repair-privacy-mode", IN_SESSION];
        if let Err(err) = crate::platform::linux::run_in_seat0_session(args) {
            log::warn!("Privacy mode: stale state check after stop failed: {}", err);
        }
        std::fs::remove_file(marker).ok();
    }
}

fn repair() {
    let result = match Backend::detect() {
        Ok(Backend::X11) => x11::repair(),
        Ok(Backend::Mutter) => mutter::repair(),
        Ok(Backend::KWin) => kwin::repair(),
        Ok(Backend::Hyprland) | Ok(Backend::Wlroots) => Ok(()),
        Err(err) => Err(err),
    };
    if let Err(err) = result {
        log::warn!("Privacy mode: stale state check failed: {}", err);
    }
}

/// Lets a lock requested at session end take effect before the outputs are shown again.
pub async fn wait_locked(conn_id: i32) {
    if super::get_privacy_mode_conn_id() != Some(conn_id) {
        return;
    }
    let deadline = tokio::time::Instant::now() + LOCK_WAIT;
    while tokio::time::Instant::now() < deadline {
        let locked = tokio::time::timeout_at(
            deadline,
            tokio::task::spawn_blocking(crate::platform::linux::is_locked),
        )
        .await;
        if matches!(locked, Ok(Ok(true))) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    hbb_common::throttled_log!(
        LOG_INTERVAL,
        warn,
        "Privacy mode: the session did not report a lock in time"
    );
}

pub struct PrivacyModeImpl {
    impl_key: String,
    conn_id: i32,
    worker: Option<Worker>,
}

struct Worker {
    stop: oneshot::Sender<()>,
    thread: JoinHandle<()>,
}

impl PrivacyModeImpl {
    pub fn new(impl_key: &str) -> Self {
        Self {
            impl_key: impl_key.to_owned(),
            conn_id: INVALID_PRIVACY_MODE_CONN_ID,
            worker: None,
        }
    }

    /// Also collects a worker that ended on its own after losing protection.
    fn stop_worker(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.stop.send(()).ok();
            if worker.thread.join().is_err() {
                hbb_common::throttled_log!(
                    LOG_INTERVAL,
                    error,
                    "Privacy mode: the worker panicked"
                );
            }
        }
        self.conn_id = INVALID_PRIVACY_MODE_CONN_ID;
    }
}

impl PrivacyMode for PrivacyModeImpl {
    fn is_async_privacy_mode(&self) -> bool {
        true
    }

    fn init(&self) -> ResultType<()> {
        Ok(())
    }

    fn clear(&mut self) {
        self.stop_worker();
    }

    fn turn_on_privacy(&mut self, conn_id: i32) -> ResultType<bool> {
        if self.check_on_conn_id(conn_id)? {
            return Ok(true);
        }
        self.stop_worker();
        let wait_timeout = if needs_first_time_portal_auth() {
            FIRST_TIME_PORTAL_TURN_ON_TIMEOUT
        } else {
            TURN_ON_TIMEOUT
        };
        let (started_tx, started_rx) = mpsc::channel();
        let (stop, stop_rx) = oneshot::channel();
        let thread = thread::Builder::new()
            .name("privacy-mode".to_owned())
            .spawn(move || run(conn_id, started_tx, stop_rx))?;
        self.worker = Some(Worker { stop, thread });
        match started_rx.recv_timeout(wait_timeout) {
            Ok(Ok(())) => {
                self.conn_id = conn_id;
                Ok(true)
            }
            Ok(Err(err)) => Err(err),
            // The worker undoes whatever it did once it sees the stop, or that nobody waits.
            Err(_) => {
                if let Some(worker) = self.worker.as_mut() {
                    let (stop, _) = oneshot::channel();
                    std::mem::replace(&mut worker.stop, stop).send(()).ok();
                }
                Err(anyhow!("Timed out turning on privacy mode"))
            }
        }
    }

    fn turn_off_privacy(
        &mut self,
        conn_id: i32,
        _state: Option<PrivacyModeState>,
    ) -> ResultType<()> {
        self.check_off_conn_id(conn_id)?;
        self.stop_worker();
        Ok(())
    }

    /// A worker that lost protection has already restored everything and told its owner.
    fn pre_conn_id(&self) -> i32 {
        match &self.worker {
            Some(worker) if !worker.thread.is_finished() => self.conn_id,
            _ => INVALID_PRIVACY_MODE_CONN_ID,
        }
    }

    fn get_impl_key(&self) -> &str {
        &self.impl_key
    }
}

impl Drop for PrivacyModeImpl {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

#[tokio::main(flavor = "current_thread")]
async fn run(owner: i32, started: mpsc::Sender<ResultType<()>>, mut stop: oneshot::Receiver<()>) {
    let (mut input, mut blackout, _drm_guard) = match start().await {
        Ok(on) => on,
        Err(err) => {
            started.send(Err(err)).ok();
            return;
        }
    };
    if started.send(Ok(())).is_err() {
        return;
    }
    let mut tick = tokio::time::interval(TICK);
    let mut emergency_exit = false;
    let lost = loop {
        tokio::select! {
            _ = &mut stop => break None,
            res = input.next() => {
                if matches!(res, Ok(Some(crate::ipc::Data::LocalExitAndLockTriggered))) {
                    emergency_exit = true;
                    break None;
                }
                break Some(format!("the service stopped blocking local input ({:?})", res));
            }
            _ = tick.tick() => {
                if let Err(err) = blackout.tick() {
                    break Some(err.to_string());
                }
            }
        }
    };
    drop(blackout);
    drop(input);
    drop(_drm_guard);
    if emergency_exit {
        crate::privacy_wallpaper::trigger_local_emergency_exit_and_lock("linux-evdev-grab");
        return;
    }
    if let Some(reason) = lost {
        hbb_common::throttled_log!(LOG_INTERVAL, error, "Privacy mode turned off: {}", reason);
        notify_lost(owner);
    }
}

pub fn needs_first_time_portal_auth() -> bool {
    !crate::platform::linux::is_x11()
        && crate::platform::linux::raw_drm_capture_option_enabled()
        && !crate::server::wayland::is_pipewire_ready()
        && !scrap::wayland::pipewire::has_restore_token()
}

/// Self-test entry point used to verify Wayland stretched wallpaper overlay & KWin
/// `excludeFromCapture` script directly against the active session compositor.
#[no_mangle]
pub extern "C" fn laoluandesk_verify_wayland_overlay_ms(hold_ms: u32) -> i32 {
    let _guard = DrmSuppressGuard::enable();
    let backend = match Backend::detect() {
        Ok(b) => b,
        Err(e) => {
            log::error!("verify_wayland_overlay detect failed: {}", e);
            return -1;
        }
    };
    let mut blackout = match backend.start() {
        Ok(b) => b,
        Err(e) => {
            log::error!("verify_wayland_overlay start failed: {}", e);
            return -2;
        }
    };
    let steps = (hold_ms / 100).max(1);
    for _ in 0..steps {
        std::thread::sleep(Duration::from_millis(100));
        if let Err(e) = blackout.tick() {
            log::error!("verify_wayland_overlay tick failed: {}", e);
            return -3;
        }
    }
    drop(blackout);
    1
}

async fn start() -> ResultType<(
    crate::ipc::ConnectionTmpl<parity_tokio_ipc::ConnectionClient>,
    Box<dyn Blackout>,
    Option<DrmSuppressGuard>,
)> {
    REPAIRED.call_once_force(|_| repair());
    let backend = Backend::detect()?;
    let mut drm_guard = None;
    if backend.uses_wayland_overlay() && crate::platform::linux::raw_drm_capture_option_enabled() {
        // Keep DRM capture live until PipeWire CAP_DISPLAY_INFO is fully initialized,
        // so any first-time Wayland ScreenCast portal prompt can be seen and clicked
        // over the active DRM remote desktop session without freezing video.
        crate::server::wayland::ensure_pipewire_for_privacy().await?;
        drm_guard = Some(DrmSuppressGuard::enable());
    }
    let hotkey = crate::privacy_wallpaper::configured_local_exit_lock_hotkey()
        .map(|hk| hk.canonical_string());
    let input = crate::server::uinput::privacy::block_local_input_with_hotkey(hotkey).await?;
    let blackout = backend.start()?;
    Ok((input, blackout, drm_guard))
}

/// Arms or disarms the passive physical-keyboard exit-and-lock shortcut watcher
/// whenever incoming remote control connections are active on Linux.
pub fn sync_passive_hotkey_watch(has_active_connections: bool) {
    if let Ok(mut guard) = PASSIVE_WATCH_STOP.lock() {
        if let Some(stop_tx) = guard.take() {
            let _ = stop_tx.send(());
        }
        if !has_active_connections {
            return;
        }
        let Some(hk) = crate::privacy_wallpaper::configured_local_exit_lock_hotkey() else {
            return;
        };
        let hotkey_str = hk.canonical_string();
        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        *guard = Some(stop_tx);
        let _ = thread::Builder::new()
            .name("local-exit-hotkey".to_owned())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                rt.block_on(async move {
                    let Ok(mut conn) =
                        crate::server::uinput::privacy::watch_local_exit_hotkey(hotkey_str).await
                    else {
                        return;
                    };
                    tokio::select! {
                        _ = &mut stop_rx => {}
                        res = conn.next() => {
                            if matches!(res, Ok(Some(crate::ipc::Data::LocalExitAndLockTriggered))) {
                                crate::privacy_wallpaper::trigger_local_emergency_exit_and_lock("linux-evdev-passive");
                            }
                        }
                    }
                });
            });
    }
}

fn notify_lost(owner: i32) {
    let connections = crate::server::AUTHED_CONNS.lock().unwrap();
    let Some(connection) = connections.iter().find(|c| c.conn_id == owner) else {
        return;
    };
    let state = (
        owner,
        PrivacyModeState::OffUnknown,
        PRIVACY_MODE_IMPL.to_owned(),
    );
    if let Err(err) = connection
        .sender
        .send(crate::ipc::Data::PrivacyModeState(state))
    {
        hbb_common::throttled_log!(
            LOG_INTERVAL,
            error,
            "Privacy mode: failed to notify connection {}: {}",
            owner,
            err
        );
    }
}

fn zeros(size: usize) -> Vec<u16> {
    vec![0; size]
}

fn identity(size: usize) -> Vec<u16> {
    if size < 2 {
        return vec![u16::MAX; size];
    }
    (0..size)
        .map(|i| (i as u64 * u16::MAX as u64 / (size as u64 - 1)) as u16)
        .collect()
}

/// What this privacy mode writes; a working ramp never maps every level to black.
fn is_black(ramp: &[u16]) -> bool {
    !ramp.is_empty() && ramp.iter().all(|level| *level == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_ramp_spans_full_range() {
        let ramp = identity(256);
        assert_eq!((ramp[0], ramp[255]), (0, u16::MAX));
        assert!(ramp.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(!is_black(&ramp));
        assert!(is_black(&zeros(256)));
        assert!(!is_black(&[]));
    }
}
