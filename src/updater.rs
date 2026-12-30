use crate::i18n::UiLanguage;
use anyhow::{Context, Result, anyhow};
use flate2::read::GzDecoder;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tokio::io::AsyncWriteExt;

pub const APP_REPO_OWNER: &str = "Torala";
pub const APP_REPO_NAME: &str = "tinyasr-gui";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, PartialEq)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag_name: String,
    pub notes: String,
    pub html_url: String,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub checksums_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum UpdateCheckResult {
    UpToDate { current: String },
    UpdateAvailable(ReleaseInfo),
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpdateProgress {
    pub stage: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_mb_s: f32,
}

impl UpdateProgress {
    pub fn percent(&self) -> f32 {
        match self.total_bytes {
            Some(total) if total > 0 => {
                ((self.downloaded_bytes as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
            }
            _ => 0.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingChangelog {
    pub version: String,
    pub notes: String,
    pub release_url: String,
}

#[derive(Debug, Deserialize)]
struct GitHubReleaseApi {
    tag_name: String,
    #[serde(default)]
    body: String,
    html_url: String,
    #[serde(default)]
    assets: Vec<GitHubAssetApi>,
}

#[derive(Debug, Deserialize)]
struct GitHubAssetApi {
    name: String,
    browser_download_url: String,
}

/// Parses a version tag (e.g. `"v0.3.0"` or `"0.3.0"`) into a `semver::Version`.
pub fn parse_semver(raw: &str) -> Option<Version> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    Version::parse(trimmed).ok()
}

/// Returns `true` if `latest_tag` is strictly newer than `current` according to SemVer.
pub fn is_newer_version(current: &str, latest_tag: &str) -> bool {
    match (parse_semver(current), parse_semver(latest_tag)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => {
            let c = current.trim().trim_start_matches(['v', 'V']);
            let l = latest_tag.trim().trim_start_matches(['v', 'V']);
            !l.is_empty() && l != c
        }
    }
}

/// Returns the expected release asset filename built by `.github/workflows/release.yml` for the current platform.
pub fn expected_asset_name(version: &str) -> Option<String> {
    let ver = version.trim().trim_start_matches(['v', 'V']);
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some(format!("tinyasr-gui-{ver}-linux-x86_64.tar.gz"))
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some(format!("tinyasr-gui-{ver}-linux-aarch64.tar.gz"))
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some(format!("tinyasr-gui-{ver}-windows-x86_64.zip"))
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some(format!("tinyasr-gui-{ver}-macos-aarch64.tar.gz"))
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some(format!("tinyasr-gui-{ver}-macos-x86_64.tar.gz"))
    } else {
        None
    }
}

/// Returns `true` if the current user can write inside the directory containing the running executable
/// (i.e. portable/user install vs read-only `/usr/bin` system package install).
pub fn can_self_update() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Some(dir) = exe.parent() else {
        return false;
    };
    let probe = dir.join(format!(".tinyasr-update-probe-{}", std::process::id()));
    match File::create(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

pub fn pending_changelog_path() -> PathBuf {
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("tinyasr-gui").join("pending_changelog.json")
}

pub fn save_pending_changelog(path: &Path, changelog: &PendingChangelog) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(changelog)?;
    fs::write(path, json)?;
    Ok(())
}

/// Reads and removes `pending_changelog.json` if it exists and matches `current_version`.
pub fn take_pending_changelog_at(path: &Path, current_version: &str) -> Option<PendingChangelog> {
    let raw = fs::read_to_string(path).ok()?;
    let parsed: PendingChangelog = serde_json::from_str(&raw).ok()?;
    let cur_clean = current_version.trim().trim_start_matches(['v', 'V']);
    let pend_clean = parsed.version.trim().trim_start_matches(['v', 'V']);
    if pend_clean == cur_clean {
        let _ = fs::remove_file(path);
        Some(parsed)
    } else {
        // Stale pending changelog from an older/aborted update; remove silently
        let _ = fs::remove_file(path);
        None
    }
}

pub fn take_pending_changelog() -> Option<PendingChangelog> {
    take_pending_changelog_at(&pending_changelog_path(), CURRENT_VERSION)
}

/// Cleans up leftover `.old` executable from a previous Windows self-update.
pub fn cleanup_old_binary_on_startup() {
    if let Ok(exe) = std::env::current_exe() {
        let old = old_backup_path(&exe);
        if old.exists() {
            let _ = fs::remove_file(old);
        }
    }
}

fn old_backup_path(exe: &Path) -> PathBuf {
    let mut os = exe.as_os_str().to_os_string();
    os.push(".old");
    PathBuf::from(os)
}

/// Checks GitHub Releases for a newer version than `CURRENT_VERSION`.
pub async fn check_for_update() -> Result<UpdateCheckResult> {
    let client = reqwest::Client::builder()
        .user_agent(format!("tinyasr-gui/{CURRENT_VERSION}"))
        .connect_timeout(std::time::Duration::from_secs(12))
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .context("Failed building HTTPS client")?;

    let api_url =
        format!("https://api.github.com/repos/{APP_REPO_OWNER}/{APP_REPO_NAME}/releases/latest");
    let resp = client
        .get(&api_url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await;

    let release = match resp {
        Ok(r) if r.status().is_success() => {
            let raw_json = r
                .text()
                .await
                .context("Failed reading GitHub release response body")?;
            let parsed: GitHubReleaseApi =
                serde_json::from_str(&raw_json).context("Failed parsing GitHub release JSON")?;
            let clean_ver = parsed
                .tag_name
                .trim()
                .trim_start_matches(['v', 'V'])
                .to_string();
            let want_asset = expected_asset_name(&clean_ver);
            let matched_asset = want_asset.as_deref().and_then(|wanted| {
                parsed
                    .assets
                    .iter()
                    .find(|a| a.name == wanted)
                    .map(|a| (a.name.clone(), a.browser_download_url.clone()))
            });
            let checksums_url = parsed
                .assets
                .iter()
                .find(|a| a.name == "SHA256SUMS.txt")
                .map(|a| a.browser_download_url.clone());

            ReleaseInfo {
                version: clean_ver,
                tag_name: parsed.tag_name,
                notes: parsed.body,
                html_url: parsed.html_url,
                asset_name: matched_asset.as_ref().map(|(n, _)| n.clone()),
                asset_url: matched_asset.map(|(_, u)| u),
                checksums_url,
            }
        }
        Ok(r) if r.status().as_u16() == 403 || r.status().as_u16() == 429 => {
            // Fallback when GitHub REST API is rate-limited: resolve HTML redirect of /releases/latest
            fetch_release_via_redirect(&client).await?
        }
        Ok(r) => {
            return Err(anyhow!(
                "GitHub update check returned HTTP {}",
                r.status().as_u16()
            ));
        }
        Err(e) => {
            return Err(anyhow!("Network error while checking updates: {e}"));
        }
    };

    if is_newer_version(CURRENT_VERSION, &release.version) {
        Ok(UpdateCheckResult::UpdateAvailable(release))
    } else {
        Ok(UpdateCheckResult::UpToDate {
            current: CURRENT_VERSION.to_string(),
        })
    }
}

async fn fetch_release_via_redirect(client: &reqwest::Client) -> Result<ReleaseInfo> {
    let latest_url = format!("https://github.com/{APP_REPO_OWNER}/{APP_REPO_NAME}/releases/latest");
    let resp = client
        .get(&latest_url)
        .send()
        .await
        .context("Failed reaching GitHub releases page")?;
    let final_url = resp.url().as_str().to_string();
    let tag_name = final_url
        .rsplit("/tag/")
        .next()
        .filter(|t| !t.is_empty() && !t.contains('/'))
        .ok_or_else(|| anyhow!("Could not determine latest release tag from '{final_url}'"))?
        .to_string();
    let clean_ver = tag_name.trim_start_matches(['v', 'V']).to_string();
    let asset_name = expected_asset_name(&clean_ver);
    let asset_url = asset_name.as_ref().map(|name| {
        format!(
            "https://github.com/{APP_REPO_OWNER}/{APP_REPO_NAME}/releases/download/{tag_name}/{name}"
        )
    });
    let checksums_url = Some(format!(
        "https://github.com/{APP_REPO_OWNER}/{APP_REPO_NAME}/releases/download/{tag_name}/SHA256SUMS.txt"
    ));

    Ok(ReleaseInfo {
        version: clean_ver,
        tag_name,
        notes: String::new(),
        html_url: final_url,
        asset_name,
        asset_url,
        checksums_url,
    })
}

/// Parses a `SHA256SUMS.txt` file and returns the expected lowercase hex digest for `filename`.
pub fn parse_sha256_for_asset(sums_text: &str, filename: &str) -> Option<String> {
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if name == filename && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

pub fn sha256_file_hex(path: &Path) -> Result<String> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 32768];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// Extracts `tinyasr-gui` (or `TinyASR Studio.app/Contents/MacOS/tinyasr-gui`) from a `.tar.gz` archive.
pub fn extract_binary_from_tar_gz(archive_path: &Path, dest_bin_path: &Path) -> Result<()> {
    let f = File::open(archive_path)?;
    let dec = GzDecoder::new(f);
    let mut archive = tar::Archive::new(dec);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?;
        let is_target_bin = path
            .file_name()
            .is_some_and(|n| n == "tinyasr-gui" || n == "tinyasr-gui.exe");
        if is_target_bin && entry.header().entry_type().is_file() {
            let mut out = File::create(dest_bin_path)?;
            io::copy(&mut entry, &mut out)?;
            out.sync_all()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(dest_bin_path, fs::Permissions::from_mode(0o755))?;
            }
            return Ok(());
        }
    }
    Err(anyhow!(
        "Release archive '{}' did not contain a tinyasr-gui executable",
        archive_path.display()
    ))
}

/// Extracts `tinyasr-gui.exe` (or `tinyasr-gui`) from a `.zip` archive.
pub fn extract_binary_from_zip(archive_path: &Path, dest_bin_path: &Path) -> Result<()> {
    let f = File::open(archive_path)?;
    let mut zip = zip::ZipArchive::new(f).context("Invalid .zip release archive")?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_string();
        if Path::new(&name)
            .file_name()
            .is_some_and(|n| n == "tinyasr-gui.exe" || n == "tinyasr-gui")
        {
            let mut out = File::create(dest_bin_path)?;
            io::copy(&mut entry, &mut out)?;
            out.sync_all()?;
            return Ok(());
        }
    }
    Err(anyhow!(
        "Release zip '{}' did not contain tinyasr-gui.exe",
        archive_path.display()
    ))
}

/// Downloads the release archive, verifies SHA-256 against `SHA256SUMS.txt` (when available),
/// extracts and atomically replaces the current executable, saves `pending_changelog.json`,
/// and returns the path to relaunch.
pub async fn download_and_install_update(
    release: &ReleaseInfo,
    ui_lang: UiLanguage,
    cancel_flag: Arc<AtomicBool>,
    mut on_progress: impl FnMut(UpdateProgress),
) -> Result<PathBuf> {
    let asset_name = release
        .asset_name
        .as_deref()
        .ok_or_else(|| anyhow!("No release archive available for this platform"))?;
    let asset_url = release
        .asset_url
        .as_deref()
        .ok_or_else(|| anyhow!("Release download URL missing"))?;

    let current_exe = std::env::current_exe().context("Cannot locate current executable")?;
    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| anyhow!("Cannot determine executable directory"))?;

    let client = reqwest::Client::builder()
        .user_agent(format!("tinyasr-gui/{CURRENT_VERSION}"))
        .connect_timeout(std::time::Duration::from_secs(20))
        .build()
        .context("Failed building HTTPS client")?;

    let stage_dl = match ui_lang {
        UiLanguage::Zh => format!("正在下载 v{}（{asset_name}）…", release.version),
        UiLanguage::En => format!("Downloading v{} ({asset_name})…", release.version),
        UiLanguage::Fa => format!("در حال دانلود نسخه {} ({asset_name})…", release.version),
    };

    let tmp_dir = std::env::temp_dir().join(format!("tinyasr-update-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir)?;
    let archive_path = tmp_dir.join(asset_name);

    // 1. Stream archive to temp file
    let mut resp = client
        .get(asset_url)
        .send()
        .await
        .context("Failed connecting to release download URL")?
        .error_for_status()
        .context("Release asset download returned HTTP error")?;

    let total_bytes = resp.content_length();
    let mut out_file = tokio::fs::File::create(&archive_path).await?;
    let mut downloaded: u64 = 0;
    let started = Instant::now();
    let mut last_emit = Instant::now();

    on_progress(UpdateProgress {
        stage: stage_dl.clone(),
        downloaded_bytes: 0,
        total_bytes,
        speed_mb_s: 0.0,
    });

    while let Some(chunk) = resp.chunk().await.context("Download stream interrupted")? {
        if cancel_flag.load(Ordering::Relaxed) {
            drop(out_file);
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(anyhow!("Update cancelled"));
        }
        out_file.write_all(&chunk).await?;
        downloaded += chunk.len() as u64;
        if last_emit.elapsed().as_millis() >= 65 {
            last_emit = Instant::now();
            let secs = started.elapsed().as_secs_f32().max(0.05);
            on_progress(UpdateProgress {
                stage: stage_dl.clone(),
                downloaded_bytes: downloaded,
                total_bytes,
                speed_mb_s: (downloaded as f32 / 1_048_576.0) / secs,
            });
        }
    }
    out_file.flush().await?;
    drop(out_file);

    // 2. Verify SHA-256 against SHA256SUMS.txt if present
    let stage_verify = match ui_lang {
        UiLanguage::Zh => "正在校验 SHA-256…".to_string(),
        UiLanguage::En => "Verifying SHA-256 checksum…".to_string(),
        UiLanguage::Fa => "در حال بررسی اصالت فایل (SHA-256)…".to_string(),
    };
    on_progress(UpdateProgress {
        stage: stage_verify,
        downloaded_bytes: downloaded,
        total_bytes: Some(downloaded),
        speed_mb_s: 0.0,
    });

    if let Some(sums_url) = &release.checksums_url
        && let Ok(r) = client.get(sums_url).send().await
        && r.status().is_success()
        && let Ok(sums_txt) = r.text().await
        && let Some(expected_hash) = parse_sha256_for_asset(&sums_txt, asset_name)
    {
        let actual_hash = sha256_file_hex(&archive_path)?;
        if actual_hash != expected_hash {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(anyhow!(
                "SHA-256 mismatch for {asset_name}: expected {expected_hash}, got {actual_hash}"
            ));
        }
    }

    // 3. Extract new executable into staging file beside current_exe
    let stage_install = match ui_lang {
        UiLanguage::Zh => "正在安装更新…".to_string(),
        UiLanguage::En => "Installing update…".to_string(),
        UiLanguage::Fa => "در حال نصب نسخه جدید…".to_string(),
    };
    on_progress(UpdateProgress {
        stage: stage_install,
        downloaded_bytes: downloaded,
        total_bytes: Some(downloaded),
        speed_mb_s: 0.0,
    });

    let staged_bin = exe_dir.join(format!(".tinyasr-gui-update-{}.new", std::process::id()));
    let extract_res = if asset_name.ends_with(".zip") {
        extract_binary_from_zip(&archive_path, &staged_bin)
    } else {
        extract_binary_from_tar_gz(&archive_path, &staged_bin)
    };
    let _ = fs::remove_dir_all(&tmp_dir);
    extract_res?;

    // 4. Persist pending changelog so the newly launched version displays the "What's New" pop-up
    let notes = if release.notes.trim().is_empty() {
        format!(
            "Updated TinyASR Studio to v{}.\n\nView full release details at {}",
            release.version, release.html_url
        )
    } else {
        release.notes.clone()
    };
    save_pending_changelog(
        &pending_changelog_path(),
        &PendingChangelog {
            version: release.version.clone(),
            notes,
            release_url: release.html_url.clone(),
        },
    )?;

    // 5. Atomic executable swap
    #[cfg(target_os = "windows")]
    {
        let backup = old_backup_path(&current_exe);
        let _ = fs::remove_file(&backup);
        fs::rename(&current_exe, &backup)
            .context("Failed moving running executable aside for update")?;
        if let Err(e) = fs::rename(&staged_bin, &current_exe) {
            let _ = fs::rename(&backup, &current_exe);
            let _ = fs::remove_file(&staged_bin);
            return Err(anyhow!("Failed placing updated executable: {e}"));
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Err(e) = fs::rename(&staged_bin, &current_exe) {
            let _ = fs::remove_file(&staged_bin);
            return Err(anyhow!("Failed replacing executable: {e}"));
        }
    }

    Ok(current_exe)
}

/// Spawns the updated executable as a detached child process.
pub fn spawn_relaunch(exe_path: &Path) -> Result<()> {
    Command::new(exe_path)
        .spawn()
        .with_context(|| format!("Failed relaunching '{}'", exe_path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;

    #[test]
    fn compares_semver_versions_accurately() {
        assert!(is_newer_version("0.2.0", "v0.2.1"));
        assert!(is_newer_version("0.2.0", "v0.10.0"));
        assert!(is_newer_version("0.2.0", "1.0.0"));
        assert!(!is_newer_version("0.2.0", "v0.2.0"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
    }

    #[test]
    fn parses_sha256sums_and_computes_file_digest() {
        let dir = std::env::temp_dir().join(format!("tinyasr-upd-sha-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let sample = dir.join("sample.bin");
        fs::write(&sample, b"tinyasr-update-payload").unwrap();

        let hex = sha256_file_hex(&sample).unwrap();
        assert_eq!(hex.len(), 64);

        let sums = format!(
            "0000000000000000000000000000000000000000000000000000000000000000  other.tar.gz\n{hex}  tinyasr-gui-0.3.0-linux-x86_64.tar.gz\n"
        );
        assert_eq!(
            parse_sha256_for_asset(&sums, "tinyasr-gui-0.3.0-linux-x86_64.tar.gz"),
            Some(hex)
        );
        assert_eq!(parse_sha256_for_asset(&sums, "missing.tar.gz"), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_binary_from_tar_gz_and_handles_pending_changelog_once() {
        let dir = std::env::temp_dir().join(format!("tinyasr-upd-tar-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let payload = b"#!/bin/sh\necho tinyasr-v0.3.0\n";
        let archive_path = dir.join("tinyasr-gui-0.3.0-linux-x86_64.tar.gz");
        {
            let tar_gz = File::create(&archive_path).unwrap();
            let enc = GzEncoder::new(tar_gz, Compression::fast());
            let mut builder = tar::Builder::new(enc);
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, "tinyasr-gui", &payload[..])
                .unwrap();
            builder.finish().unwrap();
        }

        let extracted = dir.join("tinyasr-gui.new");
        extract_binary_from_tar_gz(&archive_path, &extracted).unwrap();
        assert_eq!(fs::read(&extracted).unwrap(), payload);

        let changelog_path = dir.join("pending_changelog.json");
        let pending = PendingChangelog {
            version: "0.3.0".to_string(),
            notes: "## What's New\n- Self-update support".to_string(),
            release_url: "https://github.com/Hr-ArshA/tinyasr-gui/releases/tag/v0.3.0".to_string(),
        };
        save_pending_changelog(&changelog_path, &pending).unwrap();

        let loaded = take_pending_changelog_at(&changelog_path, "0.3.0").unwrap();
        assert_eq!(loaded, pending);
        assert!(
            take_pending_changelog_at(&changelog_path, "0.3.0").is_none(),
            "pending changelog should only be shown once"
        );

        // Stale pending changelog for a different version is discarded and returns None
        save_pending_changelog(&changelog_path, &pending).unwrap();
        assert!(take_pending_changelog_at(&changelog_path, "0.2.0").is_none());
        assert!(!changelog_path.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_windows_binary_from_zip_archive_and_computes_progress() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let dir = std::env::temp_dir().join(format!("tinyasr-upd-zip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let payload = b"MZ-fake-tinyasr-windows-exe";
        let zip_path = dir.join("tinyasr-gui-0.3.0-windows-x86_64.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file("README.md", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"# TinyASR").unwrap();
            writer
                .start_file("tinyasr-gui.exe", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(payload).unwrap();
            writer.finish().unwrap();
        }

        let extracted = dir.join("tinyasr-gui.exe.new");
        extract_binary_from_zip(&zip_path, &extracted).unwrap();
        assert_eq!(fs::read(&extracted).unwrap(), payload);

        let asset = expected_asset_name("v0.3.0").unwrap();
        assert!(asset.starts_with("tinyasr-gui-0.3.0-"));
        assert!(asset.ends_with(".tar.gz") || asset.ends_with(".zip"));

        let prog = UpdateProgress {
            stage: "Downloading".into(),
            downloaded_bytes: 512,
            total_bytes: Some(1024),
            speed_mb_s: 2.0,
        };
        assert!((prog.percent() - 50.0).abs() < 1e-4);

        let _ = fs::remove_dir_all(&dir);
    }
}
