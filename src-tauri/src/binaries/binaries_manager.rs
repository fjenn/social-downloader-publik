use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::binaries::binaries_extractor::{
  extract_tar_bz2, extract_tar_bz2_bundle, extract_zip, extract_zip_bundle,
};
use crate::binaries::binaries_state::CheckResult;
use crate::paths::PathsManager;
use base64::Engine;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use fs_extra::dir::{move_dir, CopyOptions};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Error, Manager, Runtime, Wry};
use tokio::fs;
use tokio::io::AsyncWriteExt;

const MANIFEST_URL: &str = "https://jely2002.github.io/youtube-dl-gui/manifest/manifest.json";
const MANIFEST_SIG_URL: &str = "https://jely2002.github.io/youtube-dl-gui/manifest/manifest.sig";
const MANIFEST_PUB_KEY: &str = "ae7988a00d92349e55ff560369e7ec6afdb4b22a7e1dbe62a6769e1f347fa073";
/// yt-dlp is taken straight from its own GitHub releases, so a new yt-dlp
/// reaches users within hours instead of waiting for the manifest above.
/// Redirects to `.../releases/tag/<tag>`; unlike the GitHub API it has no
/// 60-requests-an-hour limit per address.
const YTDLP_LATEST_PAGE: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest";
const YTDLP_DOWNLOAD_BASE: &str = "https://github.com/yt-dlp/yt-dlp/releases/download";

type AnyError = Box<dyn std::error::Error + Send + Sync + 'static>;

#[derive(Deserialize, Serialize)]
struct Manifest {
  #[serde(rename = "generatedAt")]
  generated_at: String,
  tools: IndexMap<String, ToolInfo>,
}

#[derive(Deserialize, Serialize)]
struct ToolInfo {
  version: String,
  files: HashMap<String, FileInfo>,
}

#[derive(Deserialize, Serialize)]
struct FileInfo {
  url: String,
  sha256: String,
  #[serde(default)]
  entry: Option<String>,
  #[serde(default)]
  bundle: Option<BundleInfo>,
}

#[derive(Deserialize, Serialize)]
struct BundleInfo {
  #[serde(default)]
  keep_folder: bool,
  #[serde(default)]
  folder_name: Option<String>,
  entry: String,
  #[serde(default)]
  rename_entry_to: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Metadata {
  versions: HashMap<String, String>,
  is_locked: bool,
}

#[derive(Default, Serialize, Deserialize, Clone)]
struct ToolError {
  tool: String,
  version: String,
  stage: String,
  error: String,
}

#[derive(Default, Serialize, Deserialize, Clone)]
struct ToolResult {
  successes: Vec<String>,
  failures: Vec<ToolError>,
  error: Option<String>,
}

#[derive(Default, Serialize, Deserialize, Clone)]
struct ToolStart {
  tool: String,
  version: String,
}

#[derive(Default, Serialize, Deserialize, Clone)]
struct ToolProgress {
  tool: String,
  total: u64,
  received: u64,
}

#[derive(Default, Serialize, Deserialize, Clone)]
struct ToolComplete {
  tool: String,
}

pub struct BinariesManager<R: Runtime = Wry> {
  app: AppHandle<R>,
  client: reqwest::Client,
  bin_dir: PathBuf,
  /// Serialises installs: the startup sync and the frontend's
  /// `binaries_ensure` wait for each other instead of racing.
  install_lock: tokio::sync::Mutex<()>,
}

/// The newest yt-dlp release tag, read from where /releases/latest redirects.
pub async fn latest_ytdlp_tag() -> Result<String, AnyError> {
  let client = reqwest::Client::builder()
    .redirect(reqwest::redirect::Policy::none())
    .build()?;
  let response = client
    .get(YTDLP_LATEST_PAGE)
    .header("User-Agent", "social-downloader")
    .send()
    .await?;
  let location = response
    .headers()
    .get(reqwest::header::LOCATION)
    .and_then(|v| v.to_str().ok())
    .ok_or("no redirect from yt-dlp's latest release page")?;
  tag_from_location(location).ok_or_else(|| format!("unexpected redirect {location}").into())
}

fn tag_from_location(location: &str) -> Option<String> {
  let tag = location
    .split("/releases/tag/")
    .nth(1)?
    .trim_end_matches('/');
  (!tag.is_empty() && tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '.'))
    .then(|| tag.to_string())
}

/// Parses `SHA2-256SUMS` ("<hash>  <file>" per line) and points every file of
/// `template` at release `tag`. Fails if any file is missing from the sums.
fn ytdlp_entry_for_release(
  template: &ToolInfo,
  tag: &str,
  sums: &str,
) -> Result<ToolInfo, AnyError> {
  let hashes: HashMap<&str, &str> = sums
    .lines()
    .filter_map(|line| {
      let mut parts = line.split_whitespace();
      let hash = parts.next()?;
      let file = parts.next()?.trim_start_matches('*');
      (hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit())).then_some((file, hash))
    })
    .collect();
  let mut files = HashMap::new();
  for (platform, file) in &template.files {
    let name = file.url.rsplit('/').next().unwrap_or_default();
    let Some(hash) = hashes.get(name) else {
      return Err(format!("{name} missing from yt-dlp {tag} SHA2-256SUMS").into());
    };
    files.insert(
      platform.clone(),
      FileInfo {
        url: format!("{YTDLP_DOWNLOAD_BASE}/{tag}/{name}"),
        sha256: (*hash).to_string(),
        entry: file.entry.clone(),
        bundle: file.bundle.as_ref().map(|b| BundleInfo {
          keep_folder: b.keep_folder,
          folder_name: b.folder_name.clone(),
          entry: b.entry.clone(),
          rename_entry_to: b.rename_entry_to.clone(),
        }),
      },
    );
  }
  Ok(ToolInfo {
    version: tag.to_string(),
    files,
  })
}

impl<R: Runtime> BinariesManager<R> {
  pub fn new(app: &AppHandle<R>) -> Self {
    let paths_manager = app.state::<PathsManager>();
    Self::with_bin_dir(app, paths_manager.bin_dir().clone())
  }

  pub fn with_bin_dir(app: &AppHandle<R>, bin_dir: PathBuf) -> Self {
    Self {
      app: app.clone(),
      client: reqwest::Client::new(),
      bin_dir,
      install_lock: tokio::sync::Mutex::new(()),
    }
  }

  /// Whether yt-dlp/ffmpeg/... are being installed or updated right now.
  pub fn is_installing(&self) -> bool {
    self.install_lock.try_lock().is_err()
  }

  fn canonical_path(&self, tool: &str) -> Result<PathBuf, Error> {
    let base = &self.bin_dir;
    #[cfg(windows)]
    {
      Ok(base.join(format!("{tool}.exe")))
    }
    #[cfg(not(windows))]
    {
      Ok(base.join(tool))
    }
  }

  fn current_platform() -> String {
    let os = match std::env::consts::OS {
      "macos" => "darwin",
      other => other,
    };
    format!("{}-{}", os, std::env::consts::ARCH)
  }

  fn select_file<'a>(
    files: &'a HashMap<String, FileInfo>,
    arch: &'a str,
  ) -> Option<(&'a str, &'a FileInfo)> {
    if let Some(f) = files.get(arch) {
      return Some((arch, f));
    }
    let platform = arch.split('-').next().unwrap_or("");
    files
      .iter()
      .find(|(k, _)| k.starts_with(platform))
      .map(|(k, v)| (k.as_str(), v))
  }

  async fn build_plan<'a>(
    &self,
    manifest: &'a Manifest,
    meta: &Metadata,
    arch: &str,
    allow: Option<&[String]>,
  ) -> Result<Vec<(&'a str, &'a ToolInfo)>, AnyError> {
    let mut plan = Vec::new();
    for (name, info) in &manifest.tools {
      if let Some(allow) = allow {
        if !allow.iter().any(|n| n == name) {
          continue;
        }
      }

      if Self::select_file(&info.files, arch).is_none() {
        continue;
      }

      let version_ok = meta.versions.get(name).is_some_and(|v| v == &info.version);
      let canonical = self.canonical_path(name)?;
      let exists = tokio::fs::metadata(&canonical).await.is_ok();

      if !version_ok || !exists {
        plan.push((name.as_str(), info));
      }
    }
    Ok(plan)
  }

  pub async fn check(&self) -> Result<CheckResult, AnyError> {
    let bin = &self.bin_dir;
    tokio::fs::create_dir_all(&bin).await?;

    let meta_path = bin.join("metadata.json");
    let meta = self.load_metadata(&meta_path).await?;
    if meta.is_locked {
      return Ok(CheckResult { tools: Vec::new() });
    }
    let arch = Self::current_platform();

    let manifest = self.fetch_manifest_with_latest_ytdlp().await?;
    let plan = self.build_plan(&manifest, &meta, &arch, None).await?;
    let tools: Vec<String> = plan.iter().map(|(n, _)| (*n).to_string()).collect();

    Ok(CheckResult { tools })
  }

  /// Called when a fetch or download fails: if yt-dlp has a newer release,
  /// installs it now so the caller can retry with the fix. Checks at most once
  /// every 10 minutes app-wide. Returns true when a new yt-dlp was installed.
  pub async fn refresh_ytdlp_now(&self) -> bool {
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    {
      let mut last = LAST.lock().unwrap();
      if last.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(600)) {
        return false;
      }
      *last = Some(std::time::Instant::now());
    }
    let tools = match self.check().await {
      Ok(result) => result.tools,
      Err(e) => {
        tracing::warn!("yt-dlp refresh check failed: {e}");
        return false;
      }
    };
    if !tools.iter().any(|t| t == "yt-dlp") {
      return false;
    }
    match self.ensure(Some(&["yt-dlp".to_string()])).await {
      Ok(()) => {
        tracing::info!("installed newer yt-dlp after a failed run");
        true
      }
      Err(e) => {
        tracing::warn!("yt-dlp refresh install failed: {e}");
        false
      }
    }
  }

  /// Startup sync, independent of the frontend: installs missing tools, and
  /// updates outdated ones when `allow_updates` is set.
  pub async fn sync_on_startup(&self, allow_updates: bool) -> Result<Vec<String>, AnyError> {
    let mut tools = self.check().await?.tools;
    if !allow_updates {
      tools.retain(|tool| self.canonical_path(tool).is_ok_and(|path| !path.exists()));
    }
    if !tools.is_empty() {
      self.ensure(Some(&tools)).await?;
    }
    Ok(tools)
  }

  pub async fn ensure(&self, allow: Option<&[String]>) -> Result<(), AnyError> {
    let _install = self.install_lock.lock().await;
    let bin = &self.bin_dir;
    tokio::fs::create_dir_all(&bin).await?;

    let meta_path = bin.join("metadata.json");
    let mut meta = self.load_metadata(&meta_path).await?;
    if meta.is_locked {
      return Ok(());
    }
    let arch = Self::current_platform();

    let manifest = self.fetch_manifest_with_latest_ytdlp().await?;
    let plan = self.build_plan(&manifest, &meta, &arch, allow).await?;
    if plan.is_empty() {
      return Ok(());
    }

    let mut successes: Vec<String> = Vec::new();
    let mut failures: Vec<ToolError> = Vec::new();

    for (name, info) in plan {
      match self.install_single_tool(bin, &arch, name, info).await {
        Ok(()) => {
          // only update meta + successes on fully successful install
          meta.versions.insert(name.to_string(), info.version.clone());
          successes.push(name.to_string());
        }
        Err(err) => {
          failures.push(err);
        }
      }
    }

    meta.is_locked = false;

    if let Err(e) = self.save_metadata(&meta_path, &meta).await {
      let msg = e.to_string();
      let _ = self.app.emit(
        "binary_update_complete",
        ToolResult {
          successes,
          failures: failures.clone(),
          error: Some(msg),
        },
      );
      return Err(e);
    }

    let _ = self.app.emit(
      "binary_update_complete",
      ToolResult {
        successes,
        failures: failures.clone(),
        error: None,
      },
    );

    if !failures.is_empty() {
      return Err("one or more tools failed to install".into());
    }

    Ok(())
  }

  async fn install_single_tool(
    &self,
    bin: &Path,
    arch: &str,
    name: &str,
    info: &ToolInfo,
  ) -> Result<(), ToolError> {
    let Some((_key, file)) = Self::select_file(&info.files, arch) else {
      return self.fail_stage(
        name,
        &info.version,
        "select_file",
        "no compatible file for current platform".to_string(),
      );
    };

    let url = &file.url;
    let Some(filename) = url.rsplit('/').next() else {
      return self.fail_stage(
        name,
        &info.version,
        "parse_filename",
        "missing file name in URL".to_string(),
      );
    };
    let dest = bin.join(filename);

    let _ = self.app.emit(
      "binary_download_start",
      ToolStart {
        tool: name.to_string(),
        version: info.version.to_string(),
      },
    );

    if let Err(e) = self
      .download_and_verify(
        name,
        url,
        &file.sha256,
        &dest,
        file.entry.as_deref(),
        file.bundle.as_ref(),
      )
      .await
    {
      return self.fail_stage(name, &info.version, "download_verify", e.to_string());
    }

    let canonical = self.canonical_path(name).map_err(|e| {
      self
        .fail_stage(name, &info.version, "canonical_path", e.to_string())
        .err()
        .unwrap()
    })?;

    if tokio::fs::metadata(&canonical).await.is_err() {
      let err = format!(
        "canonical binary missing after install: {}",
        canonical.display()
      );
      return self.fail_stage(name, &info.version, "post_install_check", err);
    }

    let _ = self.app.emit(
      "binary_download_complete",
      ToolComplete {
        tool: name.to_string(),
      },
    );

    Ok(())
  }

  fn fail_stage(
    &self,
    name: &str,
    version: &str,
    stage: &str,
    msg: String,
  ) -> Result<(), ToolError> {
    self.emit_tool_error(name, version, stage, &msg);
    Err(ToolError {
      tool: name.to_string(),
      version: version.to_string(),
      stage: stage.to_string(),
      error: msg,
    })
  }

  /// The manifest, with its yt-dlp entry swapped for yt-dlp's latest GitHub
  /// release when that is reachable. Falls back to the manifest's entry.
  async fn fetch_manifest_with_latest_ytdlp(&self) -> Result<Manifest, AnyError> {
    let mut manifest = self.fetch_manifest().await?;
    if let Some(template) = manifest.tools.get("yt-dlp") {
      match self.latest_ytdlp(template).await {
        Ok(Some(latest)) => {
          manifest.tools.insert("yt-dlp".to_string(), latest);
        }
        Ok(None) => {}
        Err(e) => tracing::warn!("yt-dlp latest release check failed, using manifest: {e}"),
      }
    }
    Ok(manifest)
  }

  /// Builds a yt-dlp entry for the latest GitHub release, reusing the
  /// manifest entry's per-platform file names and bundle layout. Hashes come
  /// from the release's SHA2-256SUMS. `None` when the manifest is current.
  async fn latest_ytdlp(&self, template: &ToolInfo) -> Result<Option<ToolInfo>, AnyError> {
    let tag = latest_ytdlp_tag().await?;
    if tag.is_empty() || !tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '.') {
      return Err(format!("unexpected yt-dlp tag {tag:?}").into());
    }
    if tag == template.version {
      return Ok(None);
    }
    let sums = self
      .client
      .get(format!("{YTDLP_DOWNLOAD_BASE}/{tag}/SHA2-256SUMS"))
      .header("User-Agent", "social-downloader")
      .send()
      .await?
      .error_for_status()?
      .text()
      .await?;
    Ok(Some(ytdlp_entry_for_release(template, &tag, &sums)?))
  }

  async fn fetch_manifest(&self) -> Result<Manifest, AnyError> {
    let manifest_bytes = self.client.get(MANIFEST_URL).send().await?.bytes().await?;

    let sig_b64 = self
      .client
      .get(MANIFEST_SIG_URL)
      .send()
      .await?
      .bytes()
      .await?;
    let sig_raw = base64::engine::general_purpose::STANDARD.decode(sig_b64)?;
    let sig = Signature::from_slice(&sig_raw)?;

    let key_vec = hex::decode(MANIFEST_PUB_KEY)?;
    let key_bytes: [u8; 32] = key_vec.as_slice().try_into().map_err(|_| {
      format!(
        "invalid public key length: expected 32, got {}",
        key_vec.len()
      )
    })?;

    let vk = VerifyingKey::from_bytes(&key_bytes)?;
    vk.verify(&manifest_bytes, &sig)?;

    let manifest: Manifest = serde_json::from_slice(&manifest_bytes)?;
    Ok(manifest)
  }

  async fn download_and_verify(
    &self,
    tool: &str,
    url: &str,
    sha256: &str,
    dest: &Path,
    entry: Option<&str>,
    bundle: Option<&BundleInfo>,
  ) -> Result<(), AnyError> {
    let mut res = self.client.get(url).send().await?;

    let tmp = dest.with_extension("tmp");
    let mut file = fs::File::create(&tmp).await?;
    let mut hasher = Sha256::new();

    let total = res.content_length().unwrap_or(0);
    let mut received: u64 = 0;

    while let Some(chunk) = res.chunk().await? {
      received += chunk.len() as u64;
      hasher.update(&chunk);
      file.write_all(&chunk).await?;
      let _ = self.app.emit(
        "binary_download_progress",
        ToolProgress {
          tool: tool.to_string(),
          received,
          total,
        },
      );
    }

    let hash = hex::encode(hasher.finalize());
    if hash != sha256 {
      return Err("sha256 mismatch".into());
    }

    fs::rename(&tmp, dest).await?;

    let canonical = self.canonical_path(tool)?;
    let parent = dest.parent().unwrap();

    if let Some(ext) = dest.extension().and_then(|e| e.to_str()) {
      match ext {
        "zip" => {
          if let Some(b) = bundle {
            let (dir, _entry_abs) = extract_zip_bundle(
              dest,
              parent,
              b.folder_name.as_deref(),
              Path::new(&b.entry),
              b.rename_entry_to.as_deref(),
            )
            .await?;
            fs::remove_file(dest).await?;
            self
              .hoist_bundle_contents_into_bin(&dir, &canonical)
              .await?;
          } else {
            extract_zip(tool, canonical.clone(), dest, parent, entry).await?;
            fs::remove_file(dest).await?;
          }
        }
        "bz2" => {
          if let Some(b) = bundle {
            let (dir, _entry_abs) = extract_tar_bz2_bundle(
              dest,
              parent,
              b.folder_name.as_deref(),
              Path::new(&b.entry),
              b.rename_entry_to.as_deref(),
            )
            .await?;
            fs::remove_file(dest).await?;
            self
              .hoist_bundle_contents_into_bin(&dir, &canonical)
              .await?;
          } else {
            extract_tar_bz2(tool, canonical.clone(), dest, parent, entry).await?;
            fs::remove_file(dest).await?;
          }
        }
        _ => {
          fs::rename(dest, &canonical).await?;
        }
      }
    } else {
      fs::rename(dest, &canonical).await?;
    }

    #[cfg(unix)]
    {
      use std::os::unix::fs::PermissionsExt;
      let mut perms = std::fs::metadata(&canonical)?.permissions();
      if perms.mode() & 0o111 == 0 {
        perms.set_mode(0o755);
        std::fs::set_permissions(&canonical, perms)?;
      }
    }

    Ok(())
  }

  async fn load_metadata(&self, path: &Path) -> Result<Metadata, AnyError> {
    if let Ok(bytes) = fs::read(path).await {
      let meta = serde_json::from_slice(&bytes)?;
      Ok(meta)
    } else {
      Ok(Metadata::default())
    }
  }

  async fn save_metadata(&self, path: &Path, meta: &Metadata) -> Result<(), AnyError> {
    let bytes = serde_json::to_vec(meta)?;
    fs::write(path, bytes).await?;
    Ok(())
  }

  fn emit_tool_error(&self, tool: &str, version: &str, stage: &str, error: impl Into<String>) {
    let _ = self.app.emit(
      "binary_download_error",
      ToolError {
        tool: tool.to_string(),
        version: version.to_string(),
        stage: stage.to_string(),
        error: error.into(),
      },
    );
  }

  pub async fn hoist_bundle_contents_into_bin(
    &self,
    bundle_root: &Path,
    canonical: &Path,
  ) -> Result<(), AnyError> {
    let bin_dir = canonical
      .parent()
      .ok_or("canonical has no parent directory")?
      .to_path_buf();

    tokio::fs::create_dir_all(&bin_dir).await?;

    let src = bundle_root.to_path_buf();
    let dest = bin_dir.clone();

    tokio::task::spawn_blocking(move || {
      let mut opts = CopyOptions::new();
      opts.overwrite = true;
      opts.copy_inside = false;
      opts.content_only = true;
      move_dir(&src, &dest, &opts)?;
      Ok::<(), fs_extra::error::Error>(())
    })
    .await??;

    let _ = fs::remove_dir_all(bundle_root).await;

    Ok(())
  }
}

#[cfg(test)]
mod ytdlp_release_tests {
  use super::*;

  fn template() -> ToolInfo {
    let mut files = HashMap::new();
    files.insert(
      "darwin-aarch64".to_string(),
      FileInfo {
        url: format!("{YTDLP_DOWNLOAD_BASE}/2026.11.23/yt-dlp_macos.zip"),
        sha256: "old".into(),
        entry: None,
        bundle: Some(BundleInfo {
          keep_folder: true,
          folder_name: Some("yt-dlp_macos".into()),
          entry: "yt-dlp_macos".into(),
          rename_entry_to: Some("yt-dlp".into()),
        }),
      },
    );
    ToolInfo {
      version: "2026.11.23".into(),
      files,
    }
  }

  #[test]
  fn rewrites_url_and_hash_for_new_tag() {
    let h = "a".repeat(64);
    let sums = format!("{h}  yt-dlp_macos.zip\n{}  yt-dlp.exe\n", "b".repeat(64));
    let info = ytdlp_entry_for_release(&template(), "2026.12.06", &sums).unwrap();
    let f = &info.files["darwin-aarch64"];
    assert_eq!(info.version, "2026.12.06");
    assert_eq!(
      f.url,
      format!("{YTDLP_DOWNLOAD_BASE}/2026.12.06/yt-dlp_macos.zip")
    );
    assert_eq!(f.sha256, h);
    assert_eq!(
      f.bundle.as_ref().unwrap().rename_entry_to.as_deref(),
      Some("yt-dlp")
    );
  }

  #[test]
  fn tag_from_release_redirect() {
    assert_eq!(
      tag_from_location("https://github.com/yt-dlp/yt-dlp/releases/tag/2026.12.06").as_deref(),
      Some("2026.12.06")
    );
    assert_eq!(
      tag_from_location("https://github.com/yt-dlp/yt-dlp/releases"),
      None
    );
    assert_eq!(tag_from_location("https://x/releases/tag/a;rm"), None);
  }

  #[test]
  fn fails_when_file_missing_from_sums() {
    let sums = format!("{}  yt-dlp.exe\n", "b".repeat(64));
    assert!(ytdlp_entry_for_release(&template(), "2026.12.06", &sums).is_err());
  }
}
