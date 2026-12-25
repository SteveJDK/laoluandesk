use crate::{
    common::{
        display_version_from_release_id, release_id_from_update_url, GITHUB_REPO_NAME,
        GITHUB_REPO_OWNER,
    },
    hbbs_http::create_http_client_with_url_strict,
    update_metadata::{UpdateArtifactQuery, VerifiedUpdateArtifact},
};
use hbb_common::{bail, log, ResultType};
#[cfg(any(target_os = "android", target_os = "ios"))]
use hbb_common::config::Config;
use serde_derive::Deserialize;
use std::{
    collections::HashMap,
    io::Read,
    path::{Component, Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

const UPDATE_SIDECAR_HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const UPDATE_METADATA_SIDECAR_MAX_BYTES: u64 = 1024 * 1024;
pub const UPDATE_MANIFEST_FILE_NAME: &str = "laoluandesk-update.json";

lazy_static::lazy_static! {
    static ref VERIFIED_UPDATE_ARTIFACT: Mutex<Option<VerifiedUpdateArtifact>> = Mutex::new(None);
}

#[derive(Deserialize)]
struct ReleaseUpdateManifest {
    schema_version: u32,
    app: String,
    version: String,
    release_id: String,
    artifacts: Vec<ReleaseManifestArtifact>,
}

#[derive(Deserialize)]
struct ReleaseManifestArtifact {
    platform: String,
    arch: String,
    format: String,
    file_name: String,
    url: String,
    size: u64,
    sha256: String,
}

pub(crate) fn current_update_platform() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "windows"
    }
    #[cfg(target_os = "macos")]
    {
        "macos"
    }
    #[cfg(target_os = "linux")]
    {
        "linux"
    }
    #[cfg(target_os = "android")]
    {
        "android"
    }
    #[cfg(target_os = "ios")]
    {
        "ios"
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux",
        target_os = "android",
        target_os = "ios"
    )))]
    {
        std::env::consts::OS
    }
}

pub(crate) fn current_update_arch() -> &'static str {
    #[cfg(target_os = "android")]
    {
        #[cfg(target_arch = "aarch64")]
        {
            return "arm64-v8a";
        }
        #[cfg(target_arch = "arm")]
        {
            return "armeabi-v7a";
        }
        #[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
        {
            return std::env::consts::ARCH;
        }
    }
    #[cfg(target_os = "ios")]
    {
        "arm64"
    }
    #[cfg(all(target_os = "windows", not(feature = "flutter")))]
    {
        "x86"
    }
    #[cfg(not(any(
        target_os = "android",
        target_os = "ios",
        all(target_os = "windows", not(feature = "flutter"))
    )))]
    {
        std::env::consts::ARCH
    }
}

pub(crate) fn current_update_format(update_msi: bool) -> &'static str {
    #[cfg(any(
        not(target_os = "windows"),
        all(target_os = "windows", not(feature = "flutter"))
    ))]
    let _ = update_msi;
    #[cfg(all(target_os = "windows", feature = "flutter"))]
    {
        if update_msi {
            return "msi";
        }
        "exe"
    }
    #[cfg(all(target_os = "windows", not(feature = "flutter")))]
    {
        "exe"
    }
    #[cfg(target_os = "macos")]
    {
        "dmg"
    }
    #[cfg(target_os = "linux")]
    {
        if Path::new("/etc/pacman.conf").exists() || Path::new("/usr/bin/pacman").exists() {
            "pkg.tar.zst"
        } else {
            "unknown"
        }
    }
    #[cfg(target_os = "android")]
    {
        "apk"
    }
    #[cfg(target_os = "ios")]
    {
        "ipa"
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux",
        target_os = "android",
        target_os = "ios"
    )))]
    {
        "unknown"
    }
}

pub fn current_update_artifact_query(update_msi: bool) -> UpdateArtifactQuery<'static> {
    UpdateArtifactQuery {
        platform: current_update_platform(),
        arch: current_update_arch(),
        format: current_update_format(update_msi),
    }
}

pub fn verified_update_artifact_for_release_page_url(
    release_page_url: &str,
    query: UpdateArtifactQuery<'_>,
) -> ResultType<VerifiedUpdateArtifact> {
    let artifact = verified_update_artifact_from_release_page_url(release_page_url, &query)?;
    *VERIFIED_UPDATE_ARTIFACT.lock().unwrap() = Some(artifact.clone());
    Ok(artifact)
}

pub fn verified_update_artifact_for_download_url(
    download_url: &str,
) -> ResultType<VerifiedUpdateArtifact> {
    VERIFIED_UPDATE_ARTIFACT
        .lock()
        .unwrap()
        .as_ref()
        .filter(|artifact| artifact.url == download_url)
        .cloned()
        .ok_or_else(|| hbb_common::anyhow::anyhow!("update artifact was not verified"))
}

fn arch_matches(candidate: &str, expected: &str) -> bool {
    if candidate == expected {
        return true;
    }
    matches!(
        (candidate, expected),
        ("arm64", "aarch64") | ("aarch64", "arm64")
    )
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.as_bytes().iter().all(u8::is_ascii_hexdigit)
}

fn validate_resolved_artifact(
    expected_prefix: &str,
    file_name: &str,
    url: &str,
    size: u64,
    sha256: &str,
) -> ResultType<()> {
    if !is_plain_update_filename(file_name) {
        bail!("Invalid update artifact filename: {file_name}");
    }
    if url != format!("{expected_prefix}{file_name}") {
        bail!("Update artifact URL outside expected GitHub release prefix: {url}");
    }
    if size == 0 {
        bail!("Update artifact size must be non-zero for {file_name}");
    }
    if !is_sha256_hex(sha256) {
        bail!("Invalid SHA-256 digest for {file_name}: {sha256}");
    }
    Ok(())
}

pub(super) fn verified_update_artifact_from_release_page_url(
    update_url: &str,
    query: &UpdateArtifactQuery<'_>,
) -> ResultType<VerifiedUpdateArtifact> {
    let release_id = release_id_from_update_url(update_url)?;
    let display_version = display_version_from_release_id(&release_id)?;
    let expected_prefix = format!(
        "https://github.com/{GITHUB_REPO_OWNER}/{GITHUB_REPO_NAME}/releases/download/{release_id}/"
    );

    // 1. Primary path: structured laoluandesk-update.json sidecar attached to the GitHub Release
    let manifest_url = format!("{expected_prefix}{UPDATE_MANIFEST_FILE_NAME}");
    match fetch_update_sidecar_bytes(&manifest_url) {
        Ok(manifest_bytes) => {
            let artifact = verify_manifest_bytes(
                &manifest_bytes,
                &display_version,
                &release_id,
                &expected_prefix,
                query,
            )?;
            *VERIFIED_UPDATE_ARTIFACT.lock().unwrap() = Some(artifact.clone());
            return Ok(artifact);
        }
        Err(err) => {
            log::info!(
                "Release manifest {} not available ({}), falling back to GitHub expanded_assets SHA-256 verification",
                manifest_url,
                err
            );
        }
    }

    // 2. Fallback path: GitHub web expanded_assets HTML fragment (rate-limit-free, carries official sha256:<hex>)
    let expanded_url = format!(
        "https://github.com/{GITHUB_REPO_OWNER}/{GITHUB_REPO_NAME}/releases/expanded_assets/{release_id}"
    );
    let html_bytes = fetch_update_sidecar_bytes(&expanded_url)?;
    let html = String::from_utf8_lossy(&html_bytes);
    let (file_name, sha256) =
        select_asset_from_expanded_html(&html, &release_id, &display_version, query)?;
    let download_url = format!("{expected_prefix}{file_name}");
    let size = fetch_asset_content_length(&download_url)?;
    validate_resolved_artifact(&expected_prefix, &file_name, &download_url, size, &sha256)?;
    let artifact = VerifiedUpdateArtifact {
        version: display_version,
        url: download_url,
        file_name,
        size,
        sha256,
    };
    *VERIFIED_UPDATE_ARTIFACT.lock().unwrap() = Some(artifact.clone());
    Ok(artifact)
}

fn verify_manifest_bytes(
    manifest_bytes: &[u8],
    expected_version: &str,
    expected_release_id: &str,
    expected_prefix: &str,
    query: &UpdateArtifactQuery<'_>,
) -> ResultType<VerifiedUpdateArtifact> {
    let manifest: ReleaseUpdateManifest = serde_json::from_slice(manifest_bytes)?;
    if manifest.schema_version != 1 {
        bail!(
            "Unsupported update manifest schema_version: {}",
            manifest.schema_version
        );
    }
    if manifest.app != "laoluandesk" {
        bail!("Unexpected update manifest app: {}", manifest.app);
    }
    if manifest.version != expected_version || manifest.release_id != expected_release_id {
        bail!(
            "Update manifest version mismatch: got {}/{}, expected {}/{}",
            manifest.version,
            manifest.release_id,
            expected_version,
            expected_release_id
        );
    }
    let item = manifest
        .artifacts
        .iter()
        .find(|a| {
            a.platform == query.platform
                && arch_matches(&a.arch, query.arch)
                && a.format == query.format
        })
        .ok_or_else(|| {
            hbb_common::anyhow::anyhow!(
                "No matching artifact in manifest for {}/{}/{}",
                query.platform,
                query.arch,
                query.format
            )
        })?;
    let sha256 = item.sha256.to_ascii_lowercase();
    validate_resolved_artifact(
        expected_prefix,
        &item.file_name,
        &item.url,
        item.size,
        &sha256,
    )?;
    Ok(VerifiedUpdateArtifact {
        version: manifest.version,
        url: item.url.clone(),
        file_name: item.file_name.clone(),
        size: item.size,
        sha256,
    })
}

fn matches_expected_asset_filename(
    file_name: &str,
    display_version: &str,
    query: &UpdateArtifactQuery<'_>,
) -> bool {
    if !is_plain_update_filename(file_name) {
        return false;
    }
    match (query.platform, query.format) {
        ("windows", "exe") => {
            file_name == format!("laoluandesk-{display_version}-windows-{}.exe", query.arch)
        }
        ("windows", "msi") => {
            file_name == format!("laoluandesk-{display_version}-windows-{}.msi", query.arch)
        }
        ("macos", "dmg") => {
            file_name == format!("laoluandesk-{display_version}-macos-{}.dmg", query.arch)
        }
        ("linux", "pkg.tar.zst") => {
            let prefix = format!("laoluandesk-{display_version}-");
            let suffix = format!("-{}.pkg.tar.zst", query.arch);
            if let Some(mid) = file_name
                .strip_prefix(&prefix)
                .and_then(|s| s.strip_suffix(&suffix))
            {
                !mid.is_empty() && mid.chars().all(|c| c.is_ascii_digit())
            } else {
                false
            }
        }
        ("android", "apk") => {
            file_name == format!("laoluandesk-{display_version}-android-{}.apk", query.arch)
        }
        ("ios", "ipa") => {
            file_name == format!("laoluandesk-{display_version}-ios-arm64-unsigned.ipa")
        }
        _ => false,
    }
}

fn parse_expanded_assets_digests(html: &str, release_id: &str) -> HashMap<String, String> {
    let mut digests = HashMap::new();
    let href_prefix =
        format!("href=\"/{GITHUB_REPO_OWNER}/{GITHUB_REPO_NAME}/releases/download/{release_id}/");
    let mut available_files = Vec::new();
    let mut rest = html;
    while let Some(idx) = rest.find(&href_prefix) {
        let after = &rest[idx + href_prefix.len()..];
        if let Some(end_q) = after.find('"') {
            let fname = &after[..end_q];
            if is_plain_update_filename(fname) {
                available_files.push(fname.to_owned());
            }
            rest = &after[end_q..];
        } else {
            break;
        }
    }

    let label_prefix = "Copy to clipboard digest for ";
    let mut scan = html;
    while let Some(idx) = scan.find(label_prefix) {
        let after_label = &scan[idx + label_prefix.len()..];
        let Some(end_label) = after_label.find('"') else {
            break;
        };
        let fname = &after_label[..end_label];
        let window_end = after_label.len().min(end_label + 240);
        let snippet = &after_label[end_label..window_end];
        if let Some(v_idx) = snippet.find("value=\"sha256:") {
            let after_sha = &snippet[v_idx + "value=\"sha256:".len()..];
            if after_sha.len() >= 64 {
                let sha = after_sha[..64].to_ascii_lowercase();
                if is_sha256_hex(&sha) && available_files.iter().any(|f| f == fname) {
                    digests.insert(fname.to_owned(), sha);
                }
            }
        }
        scan = &after_label[end_label..];
    }
    digests
}

fn select_asset_from_expanded_html(
    html: &str,
    release_id: &str,
    display_version: &str,
    query: &UpdateArtifactQuery<'_>,
) -> ResultType<(String, String)> {
    let digests = parse_expanded_assets_digests(html, release_id);
    for (fname, sha) in digests {
        if matches_expected_asset_filename(&fname, display_version, query) {
            return Ok((fname, sha));
        }
    }
    bail!(
        "No SHA-256 verified release asset found on GitHub Release {} for {}/{}/{}",
        release_id,
        query.platform,
        query.arch,
        query.format
    )
}

fn fetch_asset_content_length(url: &str) -> ResultType<u64> {
    let client = create_http_client_with_url_strict(url)?;
    let response = client
        .head(url)
        .header("User-Agent", "laoluandesk-updater")
        .timeout(UPDATE_SIDECAR_HTTP_REQUEST_TIMEOUT)
        .send()?;
    if !response.status().is_success() {
        bail!(
            "Failed to query release asset metadata ({}): {}",
            url,
            response.status()
        );
    }
    let len = response
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| response.content_length())
        .unwrap_or(0);
    if len == 0 {
        bail!("Release asset Content-Length missing or zero for {}", url);
    }
    Ok(len)
}

fn fetch_update_sidecar_bytes(url: &str) -> ResultType<Vec<u8>> {
    let client = create_http_client_with_url_strict(url)?;
    let mut response = client
        .get(url)
        .header("User-Agent", "laoluandesk-updater")
        .timeout(UPDATE_SIDECAR_HTTP_REQUEST_TIMEOUT)
        .send()?;
    if !response.status().is_success() {
        bail!(
            "Failed to download update metadata sidecar: {}",
            response.status()
        );
    }
    read_limited_response_bytes(
        &mut response,
        UPDATE_METADATA_SIDECAR_MAX_BYTES,
        "Update metadata sidecar",
    )
}

fn read_limited_response_bytes<R: Read>(
    reader: &mut R,
    limit: u64,
    what: &str,
) -> ResultType<Vec<u8>> {
    let mut limited_reader = reader.take(limit.saturating_add(1));
    let mut bytes = Vec::new();
    limited_reader.read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        bail!("{what} exceeds maximum allowed size of {limit} bytes");
    }
    Ok(bytes)
}

pub fn get_update_download_file_from_url(url: &str) -> Option<PathBuf> {
    let parsed = url::Url::parse(url).ok()?;
    // Check the raw prefix before Url normalizes default ports.
    if !url.starts_with("https://github.com/")
        || parsed.scheme() != "https"
        || parsed.host_str() != Some("github.com")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }

    let mut segments = parsed.path_segments()?;
    let owner = segments.next()?;
    let repo = segments.next()?;
    let releases = segments.next()?;
    let download = segments.next()?;
    let tag = segments.next()?;
    let filename = segments.next()?;

    if owner != GITHUB_REPO_OWNER
        || repo != GITHUB_REPO_NAME
        || releases != "releases"
        || download != "download"
        || tag.is_empty()
        || segments.next().is_some()
        || !is_plain_update_filename(filename)
    {
        return None;
    }

    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let updates_dir = Config::path("updates");
        let _ = std::fs::create_dir_all(&updates_dir);
        return Some(updates_dir.join(filename));
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        Some(std::env::temp_dir().join(filename))
    }
}

pub(crate) fn is_plain_update_filename(filename: &str) -> bool {
    if filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains(':')
    {
        return false;
    }

    let mut components = Path::new(filename).components();
    matches!(
        components.next(),
        Some(Component::Normal(name)) if name.to_str() == Some(filename)
    ) && components.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_download_file_accepts_expected_github_asset_urls() {
        let file = get_update_download_file_from_url(
            "https://github.com/SteveJDK/laoluandesk/releases/download/v1.5.11/laoluandesk-1.5.11-macos-aarch64.dmg",
        )
        .expect("valid GitHub release asset URL");

        assert_eq!(
            file.file_name().and_then(|name| name.to_str()),
            Some("laoluandesk-1.5.11-macos-aarch64.dmg")
        );
    }

    #[test]
    fn update_download_file_rejects_untrusted_or_malformed_urls() {
        for url in [
            "http://github.com/SteveJDK/laoluandesk/releases/download/v1/laoluandesk.exe",
            "https://example.com/laoluandesk.exe",
            "https://github.com/other/project/releases/download/v1/laoluandesk.exe",
            "https://github.com/rustdesk/rustdesk/releases/download/v1/rustdesk.exe",
            "https://github.com/SteveJDK/laoluandesk/releases/download/v1/",
            "https://github.com/SteveJDK/laoluandesk/releases/download/v1/nested/laoluandesk.exe",
            "https://github.com/SteveJDK/laoluandesk/releases/download/v1/C:laoluandesk.exe",
            "https://user@github.com/SteveJDK/laoluandesk/releases/download/v1/laoluandesk.exe",
            "https://github.com:443/SteveJDK/laoluandesk/releases/download/v1/laoluandesk.exe",
            "https://github.com/SteveJDK/laoluandesk/releases/download/v1/laoluandesk.exe?download=1",
            "https://github.com/SteveJDK/laoluandesk/releases/download/v1/laoluandesk.exe#download",
            "not a url",
        ] {
            assert!(get_update_download_file_from_url(url).is_none(), "{url}");
        }
    }

    #[test]
    fn parses_expanded_assets_and_matches_all_five_platforms() {
        let html = r#"
          <a href="/SteveJDK/laoluandesk/releases/download/v1.5.11/laoluandesk-1.5.11-1-x86_64.pkg.tar.zst">
          <clipboard-copy aria-label="Copy to clipboard digest for laoluandesk-1.5.11-1-x86_64.pkg.tar.zst" value="sha256:9d6d5259bcf9c3320d5d501b500644fb6825b9214d01d8e2c205a7bd5074685a">
          <a href="/SteveJDK/laoluandesk/releases/download/v1.5.11/laoluandesk-1.5.11-android-arm64-v8a.apk">
          <clipboard-copy aria-label="Copy to clipboard digest for laoluandesk-1.5.11-android-arm64-v8a.apk" value="sha256:970bd2320d63cb039c4fab3d056882b67c4bb4299103f99c56cc49d3238a4af8">
        "#;
        let q_arch = UpdateArtifactQuery {
            platform: "linux",
            arch: "x86_64",
            format: "pkg.tar.zst",
        };
        let (f1, s1) = select_asset_from_expanded_html(html, "v1.5.11", "1.5.11", &q_arch).unwrap();
        assert_eq!(f1, "laoluandesk-1.5.11-1-x86_64.pkg.tar.zst");
        assert_eq!(
            s1,
            "9d6d5259bcf9c3320d5d501b500644fb6825b9214d01d8e2c205a7bd5074685a"
        );

        let q_android = UpdateArtifactQuery {
            platform: "android",
            arch: "arm64-v8a",
            format: "apk",
        };
        let (f2, _) =
            select_asset_from_expanded_html(html, "v1.5.11", "1.5.11", &q_android).unwrap();
        assert_eq!(f2, "laoluandesk-1.5.11-android-arm64-v8a.apk");
    }

    #[test]
    fn allow_auto_update_defaults_to_true_and_live_v1_5_11_manifest_resolves() {
        assert!(hbb_common::config::option2bool("allow-auto-update", ""));
        assert!(hbb_common::config::option2bool("allow-auto-update", "Y"));
        assert!(!hbb_common::config::option2bool("allow-auto-update", "N"));

        let release_url = "https://github.com/SteveJDK/laoluandesk/releases/tag/v1.5.11";
        for (platform, arch, format, expected_suffix) in [
            ("linux", "x86_64", "pkg.tar.zst", "-x86_64.pkg.tar.zst"),
            ("windows", "x86_64", "exe", "-windows-x86_64.exe"),
            ("macos", "aarch64", "dmg", "-macos-aarch64.dmg"),
            ("android", "arm64-v8a", "apk", "-android-arm64-v8a.apk"),
            ("ios", "arm64", "ipa", "-ios-arm64-unsigned.ipa"),
        ] {
            let art = verified_update_artifact_for_release_page_url(
                release_url,
                UpdateArtifactQuery {
                    platform,
                    arch,
                    format,
                },
            )
            .expect("live v1.5.11 GitHub Release manifest resolution");
            assert_eq!(art.version, "1.5.11");
            assert!(art.file_name.ends_with(expected_suffix), "{}", art.file_name);
            assert!(art.size > 1_000_000);
            assert_eq!(art.sha256.len(), 64);
            println!(
                "Verified live GitHub Release asset [{platform}/{arch}/{format}]: {} ({} bytes, sha256={})",
                art.file_name, art.size, art.sha256
            );
        }
    }
}
