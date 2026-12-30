use crate::i18n::UiLanguage;
use crate::settings::{DEFAULT_REPO_URL, vad_exists_in};
use anyhow::{Context, Result, anyhow};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tokio::io::AsyncWriteExt;

#[derive(Debug, Clone, PartialEq)]
pub struct DownloadProgress {
    pub model_file: String,
    pub stage_label: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_mb_s: f32,
}

impl DownloadProgress {
    pub fn percent(&self) -> f32 {
        match self.total_bytes {
            Some(total) if total > 0 => {
                ((self.downloaded_bytes as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
            }
            _ => 0.0,
        }
    }
}

/// Builds prioritized download URLs for `<filename>` inside `models/` of the configured GitHub repository.
/// Supports `https://github.com/<owner>/<repo>` as well as direct raw base URLs.
pub fn candidate_model_urls(repo_url: &str, filename: &str) -> Vec<String> {
    let trimmed = repo_url.trim().trim_end_matches('/');
    let base = if trimmed.is_empty() {
        DEFAULT_REPO_URL
    } else {
        trimmed
    };

    let mut urls = Vec::new();

    if let Some(rest) = base
        .strip_prefix("https://github.com/")
        .or_else(|| base.strip_prefix("http://github.com/"))
    {
        let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        if parts.len() >= 2 {
            let owner = parts[0];
            let repo = parts[1].trim_end_matches(".git");
            urls.push(format!(
                "https://raw.githubusercontent.com/{owner}/{repo}/main/models/{filename}"
            ));
            urls.push(format!(
                "https://github.com/{owner}/{repo}/raw/refs/heads/main/models/{filename}"
            ));
            urls.push(format!(
                "https://github.com/{owner}/{repo}/raw/main/models/{filename}"
            ));
            if owner.eq_ignore_ascii_case("dkaraush") && repo.eq_ignore_ascii_case("tinyasr") {
                urls.push(format!(
                    "https://dkaraush.github.io/tinyasr/models/{filename}"
                ));
            }
            return urls;
        }
    }

    if base.ends_with("/models") {
        urls.push(format!("{base}/{filename}"));
    } else {
        urls.push(format!("{base}/models/{filename}"));
        urls.push(format!("{base}/{filename}"));
    }
    urls
}

/// Downloads only `silero_vad.onnx.gz` into `models_dir` (for users bringing their own local `.tzf`/`.tzf.gz`).
pub async fn download_vad_only(
    repo_url: &str,
    models_dir: &Path,
    ui_lang: UiLanguage,
    cancel_flag: Arc<AtomicBool>,
    mut on_progress: impl FnMut(DownloadProgress),
) -> Result<()> {
    tokio::fs::create_dir_all(models_dir)
        .await
        .with_context(|| format!("Failed creating '{}'", models_dir.display()))?;

    let client = reqwest::Client::builder()
        .user_agent("tinyasr-gui/0.1")
        .connect_timeout(std::time::Duration::from_secs(20))
        .build()
        .context("Failed building HTTPS client")?;

    let vad_file = "silero_vad.onnx.gz";
    let vad_dest = models_dir.join(vad_file);
    let stage = match ui_lang {
        UiLanguage::Zh => "正在下载 Silero VAD（silero_vad.onnx.gz）…",
        UiLanguage::En => "Downloading Silero VAD (silero_vad.onnx.gz)…",
        UiLanguage::Fa => "در حال دانلود Silero VAD (silero_vad.onnx.gz)…",
    };

    download_single_asset(
        &client,
        repo_url,
        vad_file,
        &vad_dest,
        Some(1_950_000),
        vad_file,
        stage,
        &cancel_flag,
        &mut on_progress,
    )
    .await
}

/// Downloads `silero_vad.onnx.gz` (if not yet present) and `<model_file>.gz` from the repository
/// into `models_dir`, streaming byte-by-byte progress updates and supporting instant cancellation.
pub async fn download_model_bundle(
    repo_url: &str,
    models_dir: &Path,
    model_file: &str,
    fallback_mb: f32,
    ui_lang: UiLanguage,
    cancel_flag: Arc<AtomicBool>,
    mut on_progress: impl FnMut(DownloadProgress),
) -> Result<()> {
    tokio::fs::create_dir_all(models_dir)
        .await
        .with_context(|| format!("Failed creating '{}'", models_dir.display()))?;

    let client = reqwest::Client::builder()
        .user_agent("tinyasr-gui/0.1")
        .connect_timeout(std::time::Duration::from_secs(20))
        .build()
        .context("Failed building HTTPS client")?;

    let need_vad = !vad_exists_in(models_dir);
    if need_vad {
        let vad_file = "silero_vad.onnx.gz";
        let vad_dest = models_dir.join(vad_file);
        let vad_stage = match ui_lang {
            UiLanguage::Zh => "第 1 步，共 2 步 · 正在下载 Silero VAD…",
            UiLanguage::En => "Step 1/2 · Downloading Silero VAD (silero_vad.onnx.gz)…",
            UiLanguage::Fa => "مرحله ۱ از ۲ · دانلود Silero VAD…",
        };
        download_single_asset(
            &client,
            repo_url,
            vad_file,
            &vad_dest,
            Some(1_950_000),
            model_file,
            vad_stage,
            &cancel_flag,
            &mut on_progress,
        )
        .await?;
    }

    let gz_name = if model_file.ends_with(".gz") {
        model_file.to_string()
    } else {
        format!("{model_file}.gz")
    };
    let dest = models_dir.join(&gz_name);
    let approx_bytes = if fallback_mb > 0.0 {
        Some((fallback_mb * 1024.0 * 1024.0) as u64)
    } else {
        None
    };
    let stage = match (need_vad, ui_lang) {
        (true, UiLanguage::Zh) => format!("第 2 步，共 2 步 · 正在下载 {gz_name}…"),
        (false, UiLanguage::Zh) => format!("正在下载 {gz_name}…"),
        (true, UiLanguage::En) => format!("Step 2/2 · Downloading {gz_name}…"),
        (true, UiLanguage::Fa) => format!("مرحله ۲ از ۲ · دانلود {gz_name}…"),
        (false, UiLanguage::En) => format!("Downloading {gz_name}…"),
        (false, UiLanguage::Fa) => format!("در حال دانلود {gz_name}…"),
    };

    download_single_asset(
        &client,
        repo_url,
        &gz_name,
        &dest,
        approx_bytes,
        model_file,
        &stage,
        &cancel_flag,
        &mut on_progress,
    )
    .await?;

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn download_single_asset(
    client: &reqwest::Client,
    repo_url: &str,
    remote_filename: &str,
    dest_path: &Path,
    approx_total: Option<u64>,
    model_key: &str,
    stage_label: &str,
    cancel_flag: &Arc<AtomicBool>,
    on_progress: &mut impl FnMut(DownloadProgress),
) -> Result<()> {
    let urls = candidate_model_urls(repo_url, remote_filename);
    let mut last_err = None;

    for url in &urls {
        if cancel_flag.load(Ordering::Relaxed) {
            return Err(anyhow!("Download cancelled"));
        }

        match try_stream_to_file(
            client,
            url,
            dest_path,
            approx_total,
            model_key,
            stage_label,
            cancel_flag,
            on_progress,
        )
        .await
        {
            Ok(()) => return Ok(()),
            Err(e) => {
                if cancel_flag.load(Ordering::Relaxed) {
                    return Err(anyhow!("Download cancelled"));
                }
                last_err = Some(format!("{url}: {e}"));
            }
        }
    }

    Err(anyhow!(
        "Failed downloading '{remote_filename}' from '{}'. Last error: {}",
        repo_url,
        last_err.unwrap_or_else(|| "unknown network error".to_string())
    ))
}

#[allow(clippy::too_many_arguments)]
async fn try_stream_to_file(
    client: &reqwest::Client,
    url: &str,
    dest_path: &Path,
    approx_total: Option<u64>,
    model_key: &str,
    stage_label: &str,
    cancel_flag: &Arc<AtomicBool>,
    on_progress: &mut impl FnMut(DownloadProgress),
) -> Result<()> {
    let mut resp = client
        .get(url)
        .send()
        .await
        .context("Connection failed")?
        .error_for_status()
        .context("HTTP status error")?;

    let total_bytes = resp.content_length().or(approx_total);
    let part_path = dest_path.with_extension("gz.part");

    let mut file = tokio::fs::File::create(&part_path)
        .await
        .with_context(|| format!("Cannot create '{}'", part_path.display()))?;

    let mut downloaded: u64 = 0;
    let mut header_bytes = [0u8; 2];
    let started = Instant::now();
    let mut last_emit = Instant::now();

    on_progress(DownloadProgress {
        model_file: model_key.to_string(),
        stage_label: stage_label.to_string(),
        downloaded_bytes: 0,
        total_bytes,
        speed_mb_s: 0.0,
    });

    while let Some(chunk) = resp.chunk().await.context("Stream read interrupted")? {
        if cancel_flag.load(Ordering::Relaxed) {
            drop(file);
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(anyhow!("Download cancelled"));
        }

        for (i, &b) in chunk.iter().enumerate() {
            let pos = downloaded + i as u64;
            if pos < 2 {
                header_bytes[pos as usize] = b;
            } else {
                break;
            }
        }

        file.write_all(&chunk).await.context("Disk write failed")?;
        downloaded += chunk.len() as u64;

        if last_emit.elapsed().as_millis() >= 65 {
            last_emit = Instant::now();
            let secs = started.elapsed().as_secs_f32().max(0.05);
            let speed_mb_s = (downloaded as f32 / (1024.0 * 1024.0)) / secs;
            on_progress(DownloadProgress {
                model_file: model_key.to_string(),
                stage_label: stage_label.to_string(),
                downloaded_bytes: downloaded,
                total_bytes,
                speed_mb_s,
            });
        }
    }

    file.flush().await?;
    drop(file);

    // Validate gzip header (`0x1f 0x8b`) so HTML error/LFS pointer pages are never saved as models
    if downloaded < 1024 || header_bytes != [0x1f, 0x8b] {
        let _ = tokio::fs::remove_file(&part_path).await;
        return Err(anyhow!(
            "Downloaded response is not a valid .gz model archive ({} bytes)",
            downloaded
        ));
    }

    tokio::fs::rename(&part_path, dest_path)
        .await
        .context("Failed finalizing downloaded model file")?;

    let secs = started.elapsed().as_secs_f32().max(0.05);
    let speed_mb_s = (downloaded as f32 / (1024.0 * 1024.0)) / secs;
    on_progress(DownloadProgress {
        model_file: model_key.to_string(),
        stage_label: stage_label.to_string(),
        downloaded_bytes: downloaded,
        total_bytes: Some(downloaded),
        speed_mb_s,
    });

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_github_raw_and_mirror_urls_from_repo_link() {
        let urls = candidate_model_urls("https://github.com/dkaraush/tinyasr", "en-fa.tzf.gz");
        assert_eq!(
            urls[0],
            "https://raw.githubusercontent.com/dkaraush/tinyasr/main/models/en-fa.tzf.gz"
        );
        assert!(
            urls.iter()
                .any(|u| u == "https://dkaraush.github.io/tinyasr/models/en-fa.tzf.gz")
        );
    }

    #[test]
    fn candidate_urls_support_forks_mirrors_and_empty_fallback() {
        let fork = candidate_model_urls("https://github.com/alice/my-asr.git/", "fa.tzf.gz");
        assert_eq!(
            fork[0],
            "https://raw.githubusercontent.com/alice/my-asr/main/models/fa.tzf.gz"
        );
        assert!(!fork.iter().any(|u| u.contains("dkaraush.github.io")));

        let mirror = candidate_model_urls("https://cdn.example.org/models/", "fa.tzf.gz");
        assert_eq!(mirror, vec!["https://cdn.example.org/models/fa.tzf.gz"]);

        let fallback = candidate_model_urls("   ", "en-fa.tzf.gz");
        assert!(fallback[0].contains("dkaraush/tinyasr"));
    }

    #[test]
    fn download_progress_percent_clamps_and_handles_missing_total() {
        let make = |dl, total| DownloadProgress {
            model_file: "en-fa.tzf".into(),
            stage_label: String::new(),
            downloaded_bytes: dl,
            total_bytes: total,
            speed_mb_s: 1.0,
        };
        assert_eq!(make(0, None).percent(), 0.0);
        assert_eq!(make(50, Some(0)).percent(), 0.0);
        assert!((make(50, Some(200)).percent() - 25.0).abs() < 1e-4);
        assert_eq!(make(500, Some(200)).percent(), 100.0);
    }
}
