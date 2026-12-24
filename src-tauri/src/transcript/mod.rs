//! Video transcripts: the site's own captions when it has them, otherwise
//! speech recognition on this computer (whisper.cpp, model downloaded once).

pub mod captions;
pub mod local;
mod parse;
pub mod translate;

use crate::runners::ytdlp_runner::YtdlpRunner;
use crate::{snapchat, tumblr};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use tauri::{AppHandle, Emitter};

pub const CANCELLED: &str = "cancelled";

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Segment {
  /// Seconds from the start of the video.
  pub start: f64,
  pub text: String,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum TranscriptSource {
  Captions,
  AutoCaptions,
  Local,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Transcript {
  pub source: TranscriptSource,
  pub language: Option<String>,
  pub segments: Vec<Segment>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionsResult {
  pub transcript: Option<Transcript>,
  /// Languages the user can switch to.
  pub tracks: Vec<captions::Track>,
  /// The track `transcript` came from.
  pub selected: Option<captions::Pick>,
  /// The speech model is already on this computer.
  pub model_ready: bool,
  pub model_bytes: u64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProgressPayload<'a> {
  request_id: &'a str,
  stage: &'a str,
  percent: Option<f64>,
}

pub(crate) fn progress(app: &AppHandle, request_id: &str, stage: &str, percent: Option<f64>) {
  let _ = app.emit(
    "transcript_progress",
    ProgressPayload {
      request_id,
      stage,
      percent,
    },
  );
}

/// A scratch folder removed when dropped.
pub struct WorkDir(PathBuf);

impl WorkDir {
  pub(crate) fn new() -> Result<Self, String> {
    let dir = std::env::temp_dir().join(format!(
      "social-downloader-transcript-{}",
      uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(Self(dir))
  }

  pub fn path(&self) -> &Path {
    &self.0
  }
}

impl Drop for WorkDir {
  fn drop(&mut self) {
    let _ = std::fs::remove_dir_all(&self.0);
  }
}

static RUNNING: LazyLock<Mutex<HashMap<String, Arc<AtomicBool>>>> =
  LazyLock::new(|| Mutex::new(HashMap::new()));

struct Registration(String, Arc<AtomicBool>);

impl Registration {
  fn new(request_id: &str) -> Self {
    let flag = Arc::new(AtomicBool::new(false));
    RUNNING
      .lock()
      .expect("transcript registry")
      .insert(request_id.to_string(), flag.clone());
    Self(request_id.to_string(), flag)
  }

  fn check(&self) -> Result<(), String> {
    if self.1.load(Ordering::Relaxed) {
      Err(CANCELLED.into())
    } else {
      Ok(())
    }
  }
}

impl Drop for Registration {
  fn drop(&mut self) {
    RUNNING.lock().expect("transcript registry").remove(&self.0);
  }
}

/// The last few yt-dlp `-J` results from previews, by URL.
static INFO_CACHE: LazyLock<Mutex<Vec<(String, std::time::Instant, String)>>> =
  LazyLock::new(|| Mutex::new(Vec::new()));
const INFO_CACHE_LEN: usize = 16;
/// Media URLs in the JSON expire after a few hours.
const INFO_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(60 * 60);

pub fn remember_info(url: &str, json: &str) {
  let mut cache = INFO_CACHE.lock().expect("info cache");
  cache.retain(|(u, _, _)| u != url);
  cache.push((url.to_string(), std::time::Instant::now(), json.to_string()));
  let excess = cache.len().saturating_sub(INFO_CACHE_LEN);
  cache.drain(..excess);
}

fn cached_info(url: &str) -> Option<serde_json::Value> {
  let cache = INFO_CACHE.lock().expect("info cache");
  let (_, at, json) = cache.iter().find(|(u, _, _)| u == url)?;
  if at.elapsed() > INFO_MAX_AGE {
    return None;
  }
  let value: serde_json::Value = serde_json::from_str(json).ok()?;
  // Playlists come back flat, without captions.
  (value.get("_type").and_then(|t| t.as_str()) != Some("playlist")).then_some(value)
}

/// What yt-dlp should read for this link. Snapchat and Tumblr posts are
/// resolved by the app's own modules, as for downloads.
pub(crate) enum Target {
  Page(String),
  Media(String),
}

pub(crate) async fn resolve_target(url: &str) -> Result<Target, String> {
  if snapchat::is_snapchat_url(url) {
    let media = snapchat::resolve_media(url).await?;
    return Ok(Target::Media(snapchat::ytdlp_media_url(&media)));
  }
  if tumblr::post_ref(url).is_some() {
    return match tumblr::resolve(url).await? {
      tumblr::Resolved::Native(_) => Ok(Target::Media(tumblr::resolve_media(url).await?.media_url)),
      tumblr::Resolved::External(external) => Ok(Target::Page(external)),
    };
  }
  Ok(Target::Page(url.to_string()))
}

fn preferred_languages(app: &AppHandle, ui_language: Option<String>) -> Vec<String> {
  use tauri::Manager;
  let cfg = app.state::<crate::SharedConfig>().load();
  let mut out: Vec<String> = Vec::new();
  out.extend(ui_language);
  out.extend(cfg.subtitles.languages.iter().cloned());
  out.push("en".into());
  out.dedup();
  out
}

type Captions = (
  Option<Transcript>,
  Vec<captions::Track>,
  Option<captions::Pick>,
);

async fn captions_from(
  new_runner: &(dyn Fn() -> YtdlpRunner + Sync),
  info: &serde_json::Value,
  dir: &WorkDir,
  preferred: &[String],
  wanted: Option<&captions::Pick>,
) -> Result<Captions, String> {
  let selected = wanted
    .cloned()
    .or_else(|| captions::choose(info, preferred));
  let transcript = match &selected {
    Some(pick) => captions::fetch(new_runner, dir, pick).await?,
    None => None,
  };
  Ok((transcript, captions::tracks(info, preferred), selected))
}

/// Finds the video's own captions. `transcript: None` means it has none.
/// `track` is the language the user picked; without it the best one is chosen.
#[tauri::command]
pub async fn transcript_captions(
  app: AppHandle,
  request_id: String,
  url: String,
  ui_language: Option<String>,
  track: Option<captions::Pick>,
) -> Result<CaptionsResult, String> {
  let reg = Registration::new(&request_id);
  let (transcript, tracks, selected) = match resolve_target(&url).await? {
    Target::Media(_) => (None, Vec::new(), None),
    Target::Page(page) => {
      let started = std::time::Instant::now();
      let new_runner = || YtdlpRunner::new(&app);
      let preferred = preferred_languages(&app, ui_language);
      let mut found = None;
      // The preview already looked the video up; reuse that when we can.
      if let Some(info) = cached_info(&page) {
        let dir = WorkDir::new()?;
        std::fs::write(dir.path().join("info.json"), info.to_string())
          .map_err(|e| e.to_string())?;
        match captions_from(&new_runner, &info, &dir, &preferred, track.as_ref()).await {
          Ok(result) => found = Some(result),
          Err(e) => tracing::info!("transcript: cached info failed ({e}); fetching again"),
        }
      }
      let result = match found {
        Some(result) => result,
        None => {
          let dir = WorkDir::new()?;
          let info = captions::fetch_info(Some(&app), &new_runner, &page, &dir).await?;
          reg.check()?;
          // Switching language afterwards then needs no second lookup.
          remember_info(&page, &info.to_string());
          captions_from(&new_runner, &info, &dir, &preferred, track.as_ref()).await?
        }
      };
      tracing::info!("transcript: captions in {:?}", started.elapsed());
      result
    }
  };
  reg.check()?;
  Ok(CaptionsResult {
    transcript,
    tracks,
    selected,
    model_ready: local::model_ready(&app),
    model_bytes: local::MODEL_BYTES,
  })
}

/// Transcribes the video's speech on this computer.
#[tauri::command]
pub async fn transcript_local(
  app: AppHandle,
  request_id: String,
  url: String,
) -> Result<Transcript, String> {
  let reg = Registration::new(&request_id);
  let model = local::ensure_model(&app, &request_id, &reg.1).await?;
  reg.check()?;

  progress(&app, &request_id, "audio", None);
  let dir = WorkDir::new()?;
  let source = match resolve_target(&url).await? {
    Target::Media(media) | Target::Page(media) => media,
  };
  let new_runner = || YtdlpRunner::new(&app);
  let audio = local::download_audio(Some(&app), &new_runner, &source, &dir).await?;
  reg.check()?;

  let ffmpeg = local::ffmpeg_path(&app);
  let pcm = tauri::async_runtime::spawn_blocking(move || local::decode_pcm(&ffmpeg, &audio))
    .await
    .map_err(|e| e.to_string())??;
  reg.check()?;

  progress(&app, &request_id, "transcribing", Some(0.0));
  let cancel = reg.1.clone();
  let emitter = app.clone();
  let id = request_id.clone();
  let transcript = tauri::async_runtime::spawn_blocking(move || {
    local::transcribe(&model, &pcm, cancel, move |p| {
      progress(&emitter, &id, "transcribing", Some(p as f64))
    })
  })
  .await
  .map_err(|e| e.to_string())??;
  drop(dir);
  Ok(transcript)
}

#[tauri::command]
pub fn transcript_cancel(request_id: String) {
  if let Some(flag) = RUNNING
    .lock()
    .expect("transcript registry")
    .get(&request_id)
  {
    flag.store(true, Ordering::Relaxed);
  }
}

#[tauri::command]
pub fn transcript_save(path: String, text: String) -> Result<(), String> {
  std::fs::write(path, text).map_err(|e| e.to_string())
}
