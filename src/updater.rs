mod artifact;
mod download;

use crate::common::do_check_software_update;
use artifact::verified_update_artifact_from_release_page_url;
pub(crate) use artifact::{current_update_arch, current_update_format, current_update_platform};
pub use artifact::{
    current_update_artifact_query, get_update_download_file_from_url,
    verified_update_artifact_for_download_url, verified_update_artifact_for_release_page_url,
};
use base::config::keys;
use download::ensure_verified_update_artifact;
pub(crate) use download::remove_update_file;
use hbb_common::{bail, config, log, ResultType};
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, Once},
    time::Duration,
};

#[cfg(not(any(target_os = "android", target_os = "ios")))]
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::{channel, Receiver, Sender},
    },
    time::Instant,
};

#[cfg(target_os = "android")]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::os::{
    fd::AsRawFd,
    unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
};

/// Initial wait after startup before the first background update check (25 seconds).
pub const INITIAL_CHECK_DELAY: Duration = Duration::from_secs(25);

/// Default periodic interval between background GitHub Release checks (30 minutes).
pub const AUTO_CHECK_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// Legacy constant retained for compatibility.
#[allow(dead_code)]
pub const DUR_ONE_DAY: Duration = Duration::from_secs(60 * 60 * 24);

/// Minimum interval between consecutive automatic background checks (60 seconds).
pub const MIN_INTERVAL: Duration = Duration::from_secs(60);

/// Retry interval when an update check fails or a remote session is active (15 minutes).
pub const RETRY_INTERVAL: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Default)]
struct MobileUpdateStatus {
    state: String,
    version: String,
    url: String,
    path: String,
    error: String,
}

lazy_static::lazy_static! {
    static ref MOBILE_UPDATE_STATUS: Mutex<MobileUpdateStatus> = Mutex::new(MobileUpdateStatus {
        state: "idle".to_owned(),
        ..Default::default()
    });
}

static MOBILE_LOOP_STARTED: Once = Once::new();
#[cfg(target_os = "android")]
static ANDROID_DOWNLOAD_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

pub fn ensure_mobile_auto_update_loop() {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        MOBILE_LOOP_STARTED.call_once(|| {
            let _ = std::thread::Builder::new()
                .name("mobile-auto-update".into())
                .spawn(|| loop {
                    std::thread::sleep(AUTO_CHECK_INTERVAL);
                    if config::Config::get_bool_option(keys::OPTION_ALLOW_AUTO_UPDATE) {
                        if let Err(err) = do_check_software_update() {
                            log::debug!("Periodic mobile update check failed: {err}");
                        }
                    }
                });
        });
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = &MOBILE_LOOP_STARTED;
    }
}

pub fn get_mobile_update_status_json() -> String {
    let st = MOBILE_UPDATE_STATUS.lock().unwrap().clone();
    let current_url = crate::common::SOFTWARE_UPDATE_URL.lock().unwrap().clone();
    let state = if st.state == "idle" && !current_url.is_empty() {
        "available"
    } else {
        st.state.as_str()
    };
    let version = if !st.version.is_empty() {
        st.version
    } else {
        crate::ui_interface::get_new_version()
    };
    let url = if !st.url.is_empty() {
        st.url
    } else {
        current_url
    };
    serde_json::json!({
        "state": state,
        "version": version,
        "url": url,
        "path": st.path,
        "error": st.error,
    })
    .to_string()
}

#[cfg(target_os = "android")]
fn push_mobile_update_event(st: &MobileUpdateStatus) {
    #[cfg(feature = "flutter")]
    {
        let payload = serde_json::json!({
            "name": "mobile_update_status",
            "state": st.state,
            "version": st.version,
            "url": st.url,
            "path": st.path,
            "error": st.error,
        });
        let _ = crate::flutter::push_global_event(
            crate::flutter::APP_TYPE_MAIN,
            payload.to_string(),
        );
    }
}

#[cfg(target_os = "android")]
pub fn trigger_android_auto_download(release_url: String) {
    {
        let st = MOBILE_UPDATE_STATUS.lock().unwrap();
        if st.state == "ready" && st.url == release_url && Path::new(&st.path).is_file() {
            push_mobile_update_event(&st);
            return;
        }
    }
    if ANDROID_DOWNLOAD_IN_FLIGHT
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    std::thread::spawn(move || {
        let res = (|| -> ResultType<(String, PathBuf)> {
            let query = current_update_artifact_query(false);
            let artifact =
                verified_update_artifact_for_release_page_url(&release_url, query)?;
            {
                let mut st = MOBILE_UPDATE_STATUS.lock().unwrap();
                st.state = "downloading".to_owned();
                st.version = artifact.version.clone();
                st.url = release_url.clone();
                st.error.clear();
                push_mobile_update_event(&st);
            }
            let Some(file_path) = get_update_download_file_from_url(&artifact.url) else {
                bail!("Invalid Android APK download URL: {}", artifact.url);
            };
            if let Some(parent) = file_path.parent() {
                let _ = std::fs::create_dir_all(parent);
                // Clean older pre-downloaded APKs to avoid wasting device storage
                if let Ok(entries) = std::fs::read_dir(parent) {
                    for entry in entries.flatten() {
                        let p = entry.path();
                        if p != file_path
                            && p.extension().and_then(|e| e.to_str()) == Some("apk")
                        {
                            let _ = std::fs::remove_file(p);
                        }
                    }
                }
            }
            ensure_verified_update_artifact(
                &artifact.url,
                &file_path,
                artifact.size,
                &artifact.sha256,
            )?;
            Ok((artifact.version, file_path))
        })();

        match res {
            Ok((version, file_path)) => {
                let mut st = MOBILE_UPDATE_STATUS.lock().unwrap();
                st.state = "ready".to_owned();
                st.version = version;
                st.url = release_url;
                st.path = file_path.to_string_lossy().to_string();
                st.error.clear();
                log::info!("Android update APK downloaded and SHA-256 verified: {}", st.path);
                push_mobile_update_event(&st);
            }
            Err(err) => {
                log::warn!("Android background APK pre-download failed: {err}");
                let mut st = MOBILE_UPDATE_STATUS.lock().unwrap();
                st.state = "error".to_owned();
                st.url = release_url;
                st.error = err.to_string();
                push_mobile_update_event(&st);
            }
        }
        ANDROID_DOWNLOAD_IN_FLIGHT.store(false, Ordering::SeqCst);
    });
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct RootUpdateLock {
    _file: std::fs::File,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn acquire_root_update_lock(lock_path: &str) -> ResultType<RootUpdateLock> {
    let path = PathBuf::from(lock_path);
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .custom_flags(hbb_common::libc::O_NOFOLLOW | hbb_common::libc::O_CLOEXEC)
        .open(&path)?;
    let metadata = handle.metadata()?;
    if !metadata.file_type().is_file() || metadata.uid() != 0 {
        bail!("[root-update] update lock is not a root-owned regular file");
    }
    handle.set_permissions(std::fs::Permissions::from_mode(0o600))?;

    let lock_result = unsafe {
        hbb_common::libc::flock(
            handle.as_raw_fd(),
            hbb_common::libc::LOCK_EX | hbb_common::libc::LOCK_NB,
        )
    };
    if lock_result != 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::WouldBlock {
            bail!("[root-update] another update is already running");
        }
        return Err(err.into());
    }
    Ok(RootUpdateLock { _file: handle })
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
enum UpdateMsg {
    CheckUpdate,
    Exit,
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
lazy_static::lazy_static! {
    static ref TX_MSG: Mutex<Sender<UpdateMsg>> = Mutex::new(start_auto_update_check());
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
static CONTROLLING_SESSION_COUNT: AtomicUsize = AtomicUsize::new(0);

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn update_controlling_session_count(count: usize) {
    CONTROLLING_SESSION_COUNT.store(count, Ordering::SeqCst);
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[allow(dead_code)]
pub fn start_auto_update() {
    drop(TX_MSG.lock().unwrap());
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[allow(dead_code)]
pub fn manually_check_update() -> ResultType<()> {
    let sender = TX_MSG.lock().unwrap();
    sender.send(UpdateMsg::CheckUpdate)?;
    Ok(())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[allow(dead_code)]
pub fn stop_auto_update() {
    let sender = TX_MSG.lock().unwrap();
    sender.send(UpdateMsg::Exit).unwrap_or_default();
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[inline]
/// Returns true when there are no active incoming or outgoing connections.
/// Used to avoid updating while a remote session is in progress.
pub fn has_no_active_conns() -> bool {
    let conns = crate::Connection::alive_conns();
    conns.is_empty() && has_no_controlling_conns()
}

#[cfg(all(
    not(any(target_os = "android", target_os = "ios")),
    any(not(target_os = "windows"), feature = "flutter")
))]
fn has_no_controlling_conns() -> bool {
    CONTROLLING_SESSION_COUNT.load(Ordering::SeqCst) == 0
}

#[cfg(all(target_os = "windows", not(feature = "flutter")))]
fn has_no_controlling_conns() -> bool {
    let app_exe = format!("{}.exe", crate::get_app_name().to_lowercase());
    for arg in [
        "--connect",
        "--play",
        "--file-transfer",
        "--view-camera",
        "--port-forward",
        "--rdp",
    ] {
        if !crate::platform::get_pids_of_process_with_first_arg(&app_exe, arg).is_empty() {
            return false;
        }
    }
    true
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn start_auto_update_check() -> Sender<UpdateMsg> {
    let (tx, rx) = channel();
    let _ = std::thread::Builder::new()
        .name("auto-update-check".into())
        .spawn(move || start_auto_update_check_(rx));
    tx
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn start_auto_update_check_(rx_msg: Receiver<UpdateMsg>) {
    std::thread::sleep(INITIAL_CHECK_DELAY);
    if has_no_active_conns() {
        if let Err(e) = check_update(false) {
            log::warn!("Initial background update check failed: {}", e);
        }
    }

    let mut last_check_time = Instant::now();
    let mut check_interval = AUTO_CHECK_INTERVAL;
    loop {
        let recv_res = rx_msg.recv_timeout(check_interval);
        match &recv_res {
            Ok(UpdateMsg::CheckUpdate) | Err(_) => {
                let manual = matches!(recv_res, Ok(UpdateMsg::CheckUpdate));
                if !manual && last_check_time.elapsed() < MIN_INTERVAL {
                    continue;
                }
                if !has_no_active_conns() {
                    check_interval = RETRY_INTERVAL;
                    continue;
                }
                if let Err(e) = check_update(manual) {
                    log::warn!("Background update check failed: {}", e);
                    check_interval = RETRY_INTERVAL;
                } else {
                    last_check_time = Instant::now();
                    check_interval = AUTO_CHECK_INTERVAL;
                }
            }
            Ok(UpdateMsg::Exit) => break,
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn check_update(manually: bool) -> ResultType<()> {
    // On macOS and Linux, silent background auto-update runs in the root service daemon.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if !manually {
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    let update_msi = crate::platform::is_msi_installed()? && !crate::is_custom_client();
    #[cfg(not(target_os = "windows"))]
    let update_msi = false;
    if !(manually || config::Config::get_bool_option(keys::OPTION_ALLOW_AUTO_UPDATE)) {
        return Ok(());
    }
    do_check_software_update()?;

    let update_url = crate::common::SOFTWARE_UPDATE_URL.lock().unwrap().clone();
    if update_url.is_empty() {
        log::debug!("No update available.");
    } else {
        let update_format = current_update_format(update_msi);
        if update_format == "unknown" {
            log::debug!("Automatic update is not supported on this platform.");
            return Ok(());
        }
        let query = crate::update_metadata::UpdateArtifactQuery {
            platform: current_update_platform(),
            arch: current_update_arch(),
            format: update_format,
        };
        let artifact = verified_update_artifact_from_release_page_url(&update_url, &query)?;
        let download_url = artifact.url.as_str();
        #[cfg(target_os = "windows")]
        let version = artifact.version.as_str();
        let Some(file_path) = get_update_download_file_from_url(download_url) else {
            bail!("Failed to get the file path from the URL: {}", download_url);
        };
        ensure_verified_update_artifact(download_url, &file_path, artifact.size, &artifact.sha256)?;
        if has_no_active_conns() {
            #[cfg(target_os = "windows")]
            update_new_version(update_msi, version, &file_path, &artifact.sha256);
            #[cfg(target_os = "macos")]
            {
                let Some(file_path) = file_path.to_str() else {
                    bail!("Invalid UTF-8 path: {}", file_path.display());
                };
                crate::platform::macos::update_to_verified_dmg(
                    file_path,
                    &artifact.sha256,
                    Some(artifact.size),
                )?;
            }
            #[cfg(target_os = "linux")]
            {
                install_linux_update_from_gui(&file_path, &artifact.sha256, artifact.size)?;
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn verified_update_path(
    p: &str,
    expected_sha256: &str,
    kind: &str,
    file_path: &Path,
) -> Option<(crate::platform::VerifiedUpdateFile, String)> {
    let update_file = match crate::platform::copy_and_verify_update_file_sha256(p, expected_sha256)
    {
        Ok(update_file) => update_file,
        Err(e) => {
            log::error!("Refusing to update from invalid {}: {}", kind, e);
            remove_update_file(file_path);
            return None;
        }
    };
    let update_path = match update_file.path_str() {
        Ok(path) => path.to_owned(),
        Err(e) => {
            log::error!("Failed to get verified {} path: {}", kind, e);
            update_file.cleanup();
            remove_update_file(file_path);
            return None;
        }
    };
    Some((update_file, update_path))
}

#[cfg(target_os = "windows")]
fn update_new_version(update_msi: bool, version: &str, file_path: &PathBuf, expected_sha256: &str) {
    log::info!(
        "New version is downloaded, update begin, update msi: {update_msi}, version: {version}, file: {:?}",
        file_path.to_str()
    );
    if let Some(p) = file_path.to_str() {
        if let Some(session_id) = crate::platform::get_current_process_session_id() {
            if update_msi {
                let Some((update_file, update_path)) =
                    verified_update_path(p, expected_sha256, "msi", file_path)
                else {
                    return;
                };
                let result = crate::platform::update_me_msi(&update_path, expected_sha256, true);
                update_file.cleanup();
                if let Err(e) = result {
                    log::error!("Failed to install the new msi version \"{}\": {}", version, e);
                    remove_update_file(file_path);
                }
            } else {
                let Some((update_file, update_path)) =
                    verified_update_path(p, expected_sha256, "exe", file_path)
                else {
                    return;
                };
                let custom_client_staging_dir = if crate::is_custom_client() {
                    let custom_client_staging_dir =
                        crate::platform::get_custom_client_staging_dir();
                    if let Err(e) = crate::platform::handle_custom_client_staging_dir_before_update(
                        &custom_client_staging_dir,
                    ) {
                        log::error!(
                            "Failed to handle custom client staging dir before update: {}",
                            e
                        );
                        update_file.cleanup();
                        remove_update_file(file_path);
                        return;
                    }
                    Some(custom_client_staging_dir)
                } else {
                    let staging_dir = crate::platform::get_custom_client_staging_dir();
                    hbb_common::allow_err!(crate::platform::remove_custom_client_staging_dir(
                        &staging_dir
                    ));
                    None
                };
                let update_launched = match crate::platform::launch_privileged_process(
                    session_id,
                    &format!("\"{}\" --update", update_path),
                ) {
                    Ok(h) => {
                        if h.is_null() {
                            log::error!("Failed to update to the new version: {}", version);
                            false
                        } else {
                            unsafe {
                                winapi::um::handleapi::CloseHandle(h);
                            }
                            true
                        }
                    }
                    Err(e) => {
                        log::error!("Failed to run the new version: {}", e);
                        false
                    }
                };
                if !update_launched {
                    if let Some(dir) = custom_client_staging_dir {
                        hbb_common::allow_err!(crate::platform::remove_custom_client_staging_dir(
                            &dir
                        ));
                    }
                    update_file.cleanup();
                    remove_update_file(file_path);
                }
            }
        } else {
            log::error!(
                "Failed to get the current process session id, Error {}",
                std::io::Error::last_os_error()
            );
            remove_update_file(file_path);
        }
    }
}

#[cfg(target_os = "macos")]
pub fn has_no_active_conns_ipc() -> bool {
    let result = match hbb_common::tokio::runtime::Runtime::new() {
        Ok(rt) => rt.block_on(query_no_active_conns_ipc()),
        Err(err) => Err(hbb_common::anyhow::anyhow!(
            "failed to create IPC runtime: {err}"
        )),
    };
    match result {
        Ok(no_active_conns) => no_active_conns,
        Err(err) => {
            log::warn!(
                "[root-update] Unable to determine active connection state; deferring update: {}",
                err
            );
            false
        }
    }
}

#[cfg(target_os = "macos")]
async fn query_no_active_conns_ipc() -> ResultType<bool> {
    const IPC_TIMEOUT_MS: u64 = 1_000;
    let uids = crate::platform::get_logged_in_uids();
    for uid in uids {
        let mut conn = crate::ipc::connect_for_uid(IPC_TIMEOUT_MS, uid, "")
            .await
            .map_err(|err| {
                hbb_common::anyhow::anyhow!("IPC connection failed for uid {uid}: {err}")
            })?;
        conn.send(&crate::ipc::Data::HasNoActiveConns(None))
            .await
            .map_err(|err| hbb_common::anyhow::anyhow!("IPC send failed for uid {uid}: {err}"))?;
        match conn.next_timeout(IPC_TIMEOUT_MS).await {
            Ok(Some(crate::ipc::Data::HasNoActiveConns(Some(true)))) => {}
            Ok(Some(crate::ipc::Data::HasNoActiveConns(Some(false)))) => return Ok(false),
            Ok(Some(_)) => bail!("unexpected active-connection IPC response for uid {uid}"),
            Ok(None) => bail!("active-connection IPC closed for uid {uid}"),
            Err(err) => bail!("active-connection IPC failed for uid {uid}: {err}"),
        }
    }
    Ok(true)
}

#[cfg(target_os = "macos")]
fn wait_for_failed_update_retry() {
    const FAILURE_MARKER: &str = "/var/root/.rustdeskupdate_failed";
    let marker = Path::new(FAILURE_MARKER);
    if !marker.exists() {
        return;
    }
    let remaining = std::fs::metadata(marker)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| {
            std::time::SystemTime::now()
                .duration_since(modified)
                .ok()
        })
        .map(|elapsed| RETRY_INTERVAL.saturating_sub(elapsed))
        .unwrap_or(RETRY_INTERVAL);
    if !remaining.is_zero() {
        std::thread::sleep(remaining);
    }
    let _ = std::fs::remove_file(marker);
}

#[cfg(target_os = "macos")]
pub fn start_auto_update_macos() {
    let _ = std::thread::Builder::new()
        .name("macos-root-auto-update".into())
        .spawn(|| {
            std::thread::sleep(INITIAL_CHECK_DELAY);
            loop {
                wait_for_failed_update_retry();
                let next_wait = match check_update_as_root() {
                    Ok(_) => AUTO_CHECK_INTERVAL,
                    Err(err) => {
                        log::warn!("[root-update] macOS auto-update check deferred/failed: {err}");
                        RETRY_INTERVAL
                    }
                };
                std::thread::sleep(next_wait);
            }
        });
}

#[cfg(target_os = "macos")]
pub fn check_update_as_root() -> ResultType<bool> {
    let _update_lock = acquire_root_update_lock("/var/run/laoluandesk-update.lock")?;
    if !config::Config::get_bool_option(keys::OPTION_ALLOW_AUTO_UPDATE) {
        log::debug!("[root-update] Auto update is disabled, skipping.");
        return Ok(false);
    }
    if crate::is_custom_client() {
        return Ok(false);
    }
    if !has_no_active_conns_ipc() {
        return Ok(false);
    }
    if let Ok(entries) = std::fs::read_dir("/tmp") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with(".rustdeskupdate-root-")
                || name_str.starts_with(".rustdeskdownload-")
                || name_str.starts_with(".laoluandesk-download-")
            {
                let path = entry.path();
                let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                let mode = metadata.mode() & 0o7777;
                let is_stale = metadata
                    .modified()
                    .ok()
                    .and_then(|modified| std::time::SystemTime::now().duration_since(modified).ok())
                    .is_some_and(|age| age >= RETRY_INTERVAL);
                if metadata.file_type().is_dir() && metadata.uid() == 0 && mode == 0o700 && is_stale
                {
                    let _ = std::fs::remove_dir_all(&path);
                }
            }
        }
    }
    if let Err(e) = do_check_software_update() {
        bail!("[root-update] Failed to check for software update: {}", e);
    }
    let update_url = crate::common::SOFTWARE_UPDATE_URL.lock().unwrap().clone();
    if update_url.is_empty() {
        return Ok(false);
    }
    let query = current_update_artifact_query(false);
    let artifact = verified_update_artifact_from_release_page_url(&update_url, &query)?;
    let dmg_url = artifact.url.as_str();
    let Some(_) = get_update_download_file_from_url(dmg_url) else {
        bail!("[root-update] URL failed allowlist check: {}", dmg_url);
    };
    let private_tmp_output = std::process::Command::new("/usr/bin/mktemp")
        .args(["-d", "/tmp/.laoluandesk-download-XXXXXX"])
        .output()?;
    if !private_tmp_output.status.success() {
        bail!(
            "[root-update] Failed to create private download directory: {}",
            String::from_utf8_lossy(&private_tmp_output.stderr).trim()
        );
    }
    let private_tmp = String::from_utf8(private_tmp_output.stdout)?
        .trim()
        .to_owned();
    if private_tmp.is_empty() {
        bail!("[root-update] mktemp returned an empty download directory");
    }
    std::fs::set_permissions(&private_tmp, std::fs::Permissions::from_mode(0o700))?;
    let file_path = Path::new(&private_tmp).join(&artifact.file_name);
    let tmp_path = file_path.to_string_lossy().to_string();
    if let Err(err) =
        ensure_verified_update_artifact(dmg_url, &file_path, artifact.size, &artifact.sha256)
    {
        let _ = std::fs::remove_dir_all(&private_tmp);
        return Err(err);
    }
    if !has_no_active_conns_ipc() {
        let _ = std::fs::remove_dir_all(&private_tmp);
        bail!("[root-update] Active session started during download, deferring update.");
    }
    let result = crate::platform::update_from_dmg_as_root(&tmp_path, &artifact.version);
    let _ = std::fs::remove_dir_all(&private_tmp);
    result.map(|_| true)
}

#[cfg(target_os = "linux")]
pub fn start_auto_update_linux() {
    if unsafe { hbb_common::libc::geteuid() != 0 } {
        return;
    }
    if !Path::new("/etc/pacman.conf").exists() || !Path::new("/usr/bin/pacman").exists() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("linux-root-auto-update".into())
        .spawn(|| {
            std::thread::sleep(INITIAL_CHECK_DELAY);
            loop {
                let next_wait = match apply_linux_update_as_root(false) {
                    Ok(_) => AUTO_CHECK_INTERVAL,
                    Err(err) => {
                        log::warn!("[root-update] Arch Linux auto-update deferred/failed: {err}");
                        RETRY_INTERVAL
                    }
                };
                std::thread::sleep(next_wait);
            }
        });
}

#[cfg(target_os = "linux")]
fn has_no_active_conns_linux() -> bool {
    // 1. Check /proc for any --cm or --connect / --file-transfer / --port-forward session processes
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let pid_name = entry.file_name();
            if !pid_name.to_string_lossy().chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let exe_path = entry.path().join("exe");
            let Ok(exe) = std::fs::read_link(&exe_path) else {
                continue;
            };
            let Some(bin) = exe.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if bin != "laoluandesk" {
                continue;
            }
            let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
                continue;
            };
            let args: Vec<&str> = cmdline
                .split(|b| *b == 0)
                .filter_map(|s| std::str::from_utf8(s).ok())
                .filter(|s| !s.is_empty())
                .collect();
            if args.iter().skip(1).any(|a| {
                matches!(
                    *a,
                    "--cm"
                        | "cli"
                        | "--cli"
                        | "--connect"
                        | "--play"
                        | "--file-transfer"
                        | "--view-camera"
                        | "--port-forward"
                        | "--rdp"
                )
            }) {
                return false;
            }
        }
    }

    // 2. Also query any active user --server IPC socket for HasNoActiveConns
    let mut uids = Vec::new();
    if let Ok(uid) = crate::platform::linux::get_active_userid_fresh().parse::<u32>() {
        uids.push(uid);
    }
    if let Ok(entries) = std::fs::read_dir("/run/user") {
        for entry in entries.flatten() {
            if let Ok(uid) = entry.file_name().to_string_lossy().parse::<u32>() {
                if !uids.contains(&uid) {
                    uids.push(uid);
                }
            }
        }
    }
    if let Ok(rt) = hbb_common::tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        for uid in uids {
            let sock = config::Config::ipc_path_for_uid(uid, "");
            if !Path::new(&sock).exists() {
                continue;
            }
            let idle = rt.block_on(async {
                if let Ok(mut conn) = crate::ipc::connect_for_uid(1_000, uid, "").await {
                    if conn.send(&crate::ipc::Data::HasNoActiveConns(None)).await.is_ok() {
                        if let Ok(Some(crate::ipc::Data::HasNoActiveConns(Some(no_conns)))) =
                            conn.next_timeout(1_000).await
                        {
                            return no_conns;
                        }
                    }
                }
                true
            });
            if !idle {
                return false;
            }
        }
    }
    true
}

#[cfg(target_os = "linux")]
#[derive(Clone)]
struct OpenGuiSession {
    pid: u32,
    username: String,
    envs: Vec<(String, String)>,
}

#[cfg(target_os = "linux")]
fn detect_open_linux_gui_session() -> Option<OpenGuiSession> {
    let entries = std::fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == std::process::id() {
            continue;
        }
        let Ok(exe) = std::fs::read_link(entry.path().join("exe")) else {
            continue;
        };
        if exe.file_name().and_then(|s| s.to_str()) != Some("laoluandesk") {
            continue;
        }
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let args: Vec<&str> = cmdline
            .split(|b| *b == 0)
            .filter_map(|s| std::str::from_utf8(s).ok())
            .filter(|s| !s.is_empty())
            .collect();
        if args.is_empty() {
            continue;
        }
        // Pure GUI window has no --service / --server / --cm / --tray flag
        if args.iter().skip(1).any(|a| a.starts_with("--")) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(entry.path()) else {
            continue;
        };
        let uid = meta.uid();
        if uid == 0 {
            continue;
        }
        let username = hbb_common::users::get_user_by_uid(uid)
            .and_then(|u| u.name().to_str().map(|s| s.to_owned()))?;
        let mut envs = Vec::new();
        if let Ok(raw_env) = std::fs::read(entry.path().join("environ")) {
            for item in raw_env.split(|b| *b == 0) {
                if let Ok(kv) = std::str::from_utf8(item) {
                    if let Some((k, v)) = kv.split_once('=') {
                        if matches!(
                            k,
                            "DISPLAY"
                                | "WAYLAND_DISPLAY"
                                | "XAUTHORITY"
                                | "XDG_RUNTIME_DIR"
                                | "DBUS_SESSION_BUS_ADDRESS"
                                | "XDG_CURRENT_DESKTOP"
                                | "XDG_SESSION_TYPE"
                                | "HOME"
                                | "LANG"
                        ) && !v.contains(['\'', '\n', '\r', '\0'])
                        {
                            envs.push((k.to_owned(), v.to_owned()));
                        }
                    }
                }
            }
        }
        return Some(OpenGuiSession {
            pid,
            username,
            envs,
        });
    }
    None
}

#[cfg(target_os = "linux")]
fn stage_existing_temp_pkg_if_regular(src: &Path, dst: &Path) {
    let Ok(mut src_file) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(hbb_common::libc::O_NOFOLLOW)
        .open(src)
    else {
        return;
    };
    let Ok(meta) = src_file.metadata() else {
        return;
    };
    if !meta.file_type().is_file() {
        return;
    }
    if let Ok(mut dst_file) = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dst)
    {
        let _ = std::io::copy(&mut src_file, &mut dst_file);
    }
}

#[cfg(target_os = "linux")]
fn verify_arch_pkgname(pkg_path: &Path) -> ResultType<()> {
    let out = std::process::Command::new("/usr/bin/pacman")
        .arg("-Qp")
        .arg(pkg_path)
        .output()?;
    if !out.status.success() {
        bail!(
            "pacman -Qp rejected package {}: {}",
            pkg_path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let first_line = stdout.lines().next().unwrap_or_default().trim();
    if !first_line.starts_with("laoluandesk ") {
        bail!("Unexpected package identity in archive: {}", first_line);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn apply_linux_update_as_root(manual: bool) -> ResultType<bool> {
    if unsafe { hbb_common::libc::geteuid() != 0 } {
        bail!("apply_linux_update_as_root requires root privileges");
    }
    if !Path::new("/etc/pacman.conf").exists() || !Path::new("/usr/bin/pacman").exists() {
        bail!("Automatic pacman update is only supported on Arch Linux systems");
    }
    let _lock = acquire_root_update_lock("/var/run/laoluandesk-update.lock")?;
    if !manual && !config::Config::get_bool_option(keys::OPTION_ALLOW_AUTO_UPDATE) {
        return Ok(false);
    }
    if !manual && !has_no_active_conns_linux() {
        log::info!("[root-update] Active remote session detected on Linux; deferring update.");
        return Ok(false);
    }

    do_check_software_update()?;
    let update_url = crate::common::SOFTWARE_UPDATE_URL.lock().unwrap().clone();
    if update_url.is_empty() {
        return Ok(false);
    }
    let query = current_update_artifact_query(false);
    let artifact = verified_update_artifact_from_release_page_url(&update_url, &query)?;
    let Some(user_cache_candidate) = get_update_download_file_from_url(&artifact.url) else {
        bail!("[root-update] URL failed allowlist check: {}", artifact.url);
    };

    let mktemp_out = std::process::Command::new("/usr/bin/mktemp")
        .args(["-d", "/tmp/.laoluandesk-root-upd-XXXXXX"])
        .output()?;
    if !mktemp_out.status.success() {
        bail!(
            "[root-update] mktemp failed: {}",
            String::from_utf8_lossy(&mktemp_out.stderr).trim()
        );
    }
    let private_tmp = String::from_utf8(mktemp_out.stdout)?.trim().to_owned();
    if private_tmp.is_empty() {
        bail!("[root-update] mktemp returned empty path");
    }
    std::fs::set_permissions(&private_tmp, std::fs::Permissions::from_mode(0o700))?;
    let staged_pkg = Path::new(&private_tmp).join(&artifact.file_name);

    // Reuse GUI-downloaded archive if present, still enforcing full size + SHA-256 verification inside root 0700 dir
    if user_cache_candidate.exists() {
        stage_existing_temp_pkg_if_regular(&user_cache_candidate, &staged_pkg);
    }
    if let Err(err) = ensure_verified_update_artifact(
        &artifact.url,
        &staged_pkg,
        artifact.size,
        &artifact.sha256,
    ) {
        let _ = std::fs::remove_dir_all(&private_tmp);
        return Err(err);
    }
    if let Err(err) = verify_arch_pkgname(&staged_pkg) {
        let _ = std::fs::remove_dir_all(&private_tmp);
        return Err(err);
    }
    if !manual && !has_no_active_conns_linux() {
        let _ = std::fs::remove_dir_all(&private_tmp);
        bail!("[root-update] Active session started during download; deferring update.");
    }

    let open_gui = detect_open_linux_gui_session();
    let relaunch_snippet = if let Some(gui) = open_gui {
        let env_exports = gui
            .envs
            .iter()
            .map(|(k, v)| format!("{k}='{v}'"))
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "kill {pid} >/dev/null 2>&1 || true; sleep 0.4; su - {user} -c \"{envs} nohup /usr/bin/laoluandesk >/dev/null 2>&1 &\" >/dev/null 2>&1 || true;",
            pid = gui.pid,
            user = gui.username,
            envs = env_exports,
        )
    } else {
        String::new()
    };

    let script = format!(
        "sleep 0.6; /usr/bin/pacman -U --noconfirm '{pkg}'; rc=$?; rm -rf '{dir}' '{user_pkg}'; if [ \"$rc\" -eq 0 ]; then {relaunch} fi; exit \"$rc\"",
        pkg = staged_pkg.to_string_lossy(),
        dir = private_tmp,
        user_pkg = user_cache_candidate.to_string_lossy(),
        relaunch = relaunch_snippet,
    );

    let unit_name = format!(
        "laoluandesk-self-update-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    );
    let launched = if Path::new("/usr/bin/systemd-run").exists() {
        std::process::Command::new("/usr/bin/systemd-run")
            .args(["--no-block", "--collect", "--unit", &unit_name, "/bin/sh", "-c", &script])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    } else {
        false
    };
    if !launched {
        std::process::Command::new("/bin/sh")
            .args(["-c", &format!("nohup /bin/sh -c \"{}\" >/dev/null 2>&1 &", script.replace('"', "\\\""))])
            .spawn()?;
    }

    log::info!(
        "[root-update] Launched detached Arch Linux package upgrade to v{}",
        artifact.version
    );
    Ok(true)
}

#[cfg(target_os = "linux")]
pub fn install_linux_update_from_gui(
    file_path: &Path,
    expected_sha256: &str,
    expected_size: u64,
) -> ResultType<()> {
    if !Path::new("/etc/pacman.conf").exists() || !Path::new("/usr/bin/pacman").exists() {
        bail!("One-click package installation requires Arch Linux (pacman)");
    }
    // 1. Zero-prompt path through authenticated root laoluandesk.service IPC
    match crate::ipc::trigger_linux_root_update() {
        Ok(()) => return Ok(()),
        Err(err) => {
            log::warn!("Root service IPC update unavailable ({err}), falling back to pkexec pacman -U");
        }
    }

    // 2. Fallback path when systemd service is stopped: verify SHA-256 in private 0700 dir & invoke pkexec
    let mktemp_out = std::process::Command::new("/usr/bin/mktemp")
        .args(["-d", "/tmp/.laoluandesk-gui-upd-XXXXXX"])
        .output()?;
    if !mktemp_out.status.success() {
        bail!("Failed to create temporary update directory");
    }
    let private_dir = String::from_utf8(mktemp_out.stdout)?.trim().to_owned();
    std::fs::set_permissions(&private_dir, std::fs::Permissions::from_mode(0o700))?;
    let file_name = file_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| hbb_common::anyhow::anyhow!("Invalid package filename"))?;
    let verified_copy = Path::new(&private_dir).join(file_name);
    stage_existing_temp_pkg_if_regular(file_path, &verified_copy);
    // Re-verify size and SHA-256 before passing to pkexec
    let meta = std::fs::symlink_metadata(&verified_copy)?;
    if !meta.file_type().is_file() || meta.len() != expected_size {
        let _ = std::fs::remove_dir_all(&private_dir);
        bail!("Downloaded update package size mismatch");
    }
    {
        use hbb_common::sha2::{Digest, Sha256};
        let bytes = std::fs::read(&verified_copy)?;
        let digest = format!("{:x}", Sha256::digest(&bytes));
        if !digest.eq_ignore_ascii_case(expected_sha256) {
            let _ = std::fs::remove_dir_all(&private_dir);
            bail!("Downloaded update package SHA-256 verification failed");
        }
    }
    verify_arch_pkgname(&verified_copy)?;

    let pkg_str = verified_copy.to_string_lossy().to_string();
    std::thread::spawn(move || {
        let status = std::process::Command::new("/usr/bin/pkexec")
            .args(["/usr/bin/pacman", "-U", "--noconfirm", &pkg_str])
            .status();
        let _ = std::fs::remove_dir_all(&private_dir);
        if matches!(status, Ok(s) if s.success()) {
            let _ = std::process::Command::new("/usr/bin/laoluandesk").spawn();
            std::process::exit(0);
        }
    });
    Ok(())
}
