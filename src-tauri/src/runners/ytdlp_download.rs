use crate::logging::LogStoreState;
use crate::models::download::{DownloadSection, VideoContainer};
use crate::models::progress::MediaDestinationPath;
use crate::models::{
  MediaDestination, MediaDiagnosticPayload, MediaFatalPayload, MediaProgress,
  MediaProgressComplete, MediaProgressStage, ProgressCategory, ProgressEvent, ProgressStage,
};
use crate::parsers::ytdlp_error::{DiagnosticMatcher, YtdlpErrorParser};
use crate::parsers::ytdlp_progress::{progress_category_for_track_type, YtdlpProgressParser};
use crate::paths::PathsManager;
use crate::runners::postprocess::{self, FinishEvent};
use crate::runners::url_rewrite::{needs_format_check, rewrite_for_ytdlp};
use crate::runners::youtube;
use crate::runners::ytdlp_runner::{YtdlpCommandEvent, YtdlpRunner};
use crate::scheduling::download_pipeline::DownloadEntry;
use crate::scheduling::group_state::subscribe_group;
use crate::snapchat;
use crate::tumblr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::watch;

#[derive(Debug)]
pub enum YtdlpDownloadError {
  InvalidArguments(String),
  InvalidDiagnosticRules(String),
  SpawnFailed(String),
  RunnerError(String),
  NonZeroExit(i32),
  EventStreamEnded,
}

impl fmt::Display for YtdlpDownloadError {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self {
      Self::InvalidArguments(e) => write!(f, "Invalid yt-dlp arguments: {e}"),
      Self::InvalidDiagnosticRules(e) => write!(f, "Invalid diagnostic rules: {e}"),
      Self::SpawnFailed(e) => write!(f, "Failed to spawn yt-dlp: {e}"),
      Self::RunnerError(e) => write!(f, "yt-dlp runner error: {e}"),
      Self::NonZeroExit(code) => write!(f, "yt-dlp exited with code {code}"),
      Self::EventStreamEnded => write!(f, "yt-dlp event stream ended unexpectedly"),
    }
  }
}

impl std::error::Error for YtdlpDownloadError {}

/// The yt-dlp invocation used to download one entry. Snapchat and Tumblr
/// entries are resolved to their direct media first.
pub async fn build_download_runner(
  runner: YtdlpRunner,
  entry: &DownloadEntry,
) -> Result<YtdlpRunner, String> {
  let overrides = entry.overrides.as_ref();
  let mut runner = runner
    .with_progress_args()
    .with_network_args(overrides)
    .with_sign_in_args(&entry.url)
    .with_subtitle_args(overrides, entry.subtitle_inventory.as_ref())
    .with_sponsorblock_args(overrides)
    .with_format_args(&entry.format, overrides)
    .with_input_filter_args(overrides)
    .with_input_args(overrides);
  let output_args = runner
    .output_args(&entry.format, overrides)
    .map_err(|err| format!("Invalid download configuration: {err}"))?;
  runner = runner.with_args(output_args).with_location_args(
    &entry.format.track_type,
    &entry.template_context,
    overrides,
  );

  if snapchat::is_snapchat_url(&entry.url) {
    let media = snapchat::resolve_media(&entry.url).await?;
    return Ok(
      runner
        .with_args(snapchat::ytdlp_metadata_args(&media))
        .with_url(&snapchat::ytdlp_media_url(&media)),
    );
  }

  if tumblr::is_tumblr_url(&entry.url) {
    let video = tumblr::resolve_media(&entry.url).await?;
    return Ok(
      runner
        .with_args(tumblr::ytdlp_metadata_args(&video))
        .with_url(&video.media_url),
    );
  }

  let url = rewrite_for_ytdlp(&entry.url);
  if needs_format_check(&url) {
    runner = runner.with_args(["--check-formats"]);
  }
  Ok(runner.with_url(&url))
}

pub async fn run_ytdlp_download(
  app: AppHandle,
  entry: DownloadEntry,
) -> Result<(), YtdlpDownloadError> {
  static RULES_JSON: &str = include_str!("../diagnostic_rules.json");
  if let Err(err) = DiagnosticMatcher::from_json(RULES_JSON) {
    emit_internal_fatal(
      &app,
      &entry,
      format!("Invalid diagnostic rules: {err}"),
      Some(err.to_string()),
    );
    return Err(YtdlpDownloadError::InvalidDiagnosticRules(err.to_string()));
  }

  let mut entry = entry;
  let mut blocked_retries = 0;
  let mut mkv_fallback = false;
  let mut recovery = crate::runners::recovery::Attempts::default();
  // yt-dlp writes each finished file's final path here for post-processing.
  let paths_file = std::env::temp_dir().join(format!("social-downloader-{}-paths.txt", entry.id));
  loop {
    let _ = std::fs::remove_file(&paths_file);
    let base = YtdlpRunner::new(&app).with_args([
      "--print-to-file".to_string(),
      "after_move:filepath".to_string(),
      paths_file.display().to_string(),
    ]);
    let runner = match build_download_runner(base, &entry).await {
      Ok(runner) => runner,
      Err(err) => {
        emit_internal_fatal(&app, &entry, err.clone(), Some(err.clone()));
        return Err(YtdlpDownloadError::InvalidArguments(err));
      }
    };
    let matcher = DiagnosticMatcher::from_json(RULES_JSON)
      .map_err(|err| YtdlpDownloadError::InvalidDiagnosticRules(err.to_string()))?;

    let permit = youtube::permit_for(&entry.url).await;
    let attempt = run_attempt(&app, &entry, runner, matcher, &paths_file).await;
    drop(permit);
    let _ = std::fs::remove_file(&paths_file);

    let (exit, log, diagnostics) = match attempt {
      Attempt::Done(result) => return result,
      Attempt::Failed {
        exit,
        log,
        diagnostics,
      } => (exit, log, diagnostics),
    };

    let output = log.join("\n");
    if youtube::should_retry(&entry.url, &output, blocked_retries) {
      let delay = youtube::backoff(blocked_retries);
      blocked_retries += 1;
      tracing::info!(
        "YouTube blocked download {}; retry {blocked_retries} in {delay:?}",
        entry.id
      );
      tokio::time::sleep(delay).await;
      if is_cancelled_now(&subscribe_group(&entry.group_id)) {
        return Ok(());
      }
      continue;
    }
    if !mkv_fallback && is_merge_failure(&output) {
      tracing::info!("mp4 merge failed for {}; retrying as mkv", entry.id);
      mkv_fallback = true;
      entry = with_mkv_container(entry);
      continue;
    }
    if !matches!(
      recovery.next(&app, &entry.url, &output).await,
      crate::runners::recovery::Recovery::GiveUp
    ) {
      continue;
    }

    for diagnostic in diagnostics {
      app.emit("media_diagnostic", diagnostic).ok();
    }
    let _ = app.emit(
      "media_fatal",
      MediaFatalPayload::with_exit(
        entry.group_id.clone(),
        entry.id.clone(),
        exit,
        format!("Download failed for group {}", entry.group_id),
      ),
    );
    return Err(YtdlpDownloadError::NonZeroExit(exit));
  }
}

enum Attempt {
  /// Finished for good: success, cancellation or an unrecoverable error
  /// (already reported to the frontend).
  Done(Result<(), YtdlpDownloadError>),
  /// yt-dlp exited non-zero; the caller decides between retry and failure.
  Failed {
    exit: i32,
    log: Vec<String>,
    diagnostics: Vec<MediaDiagnosticPayload>,
  },
}

/// yt-dlp couldn't merge or remux into mp4 (codec not allowed in mp4).
fn is_merge_failure(output: &str) -> bool {
  output.contains("ERROR: Postprocessing")
    && (output.contains("Conversion failed")
      || output.contains("Could not write header")
      || output.contains("not currently supported in container"))
}

fn with_mkv_container(mut entry: DownloadEntry) -> DownloadEntry {
  let overrides = entry.overrides.get_or_insert_with(Default::default);
  let output = overrides.output.get_or_insert_with(Default::default);
  let video = output.video.get_or_insert_with(Default::default);
  video.container = Some(VideoContainer::Mkv);
  entry
}

/// One yt-dlp run. Diagnostics are held back until we know whether this run
/// is the final one, so a retried failure doesn't flash errors in the UI.
async fn run_attempt(
  app: &AppHandle,
  entry: &DownloadEntry,
  runner: YtdlpRunner,
  matcher: DiagnosticMatcher,
  paths_file: &Path,
) -> Attempt {
  let error_parser = YtdlpErrorParser::new(&entry.id, &entry.group_id, matcher);
  let partial_download_duration_secs = entry
    .overrides
    .as_ref()
    .and_then(|overrides| overrides.output.as_ref())
    .and_then(|output| output.partial_download.as_ref())
    .and_then(|partial| partial.section.as_ref())
    .and_then(download_section_duration_secs)
    .filter(|value| *value > 0.0);
  let mut progress_parser = YtdlpProgressParser::new(
    &entry.id,
    &entry.group_id,
    progress_category_for_track_type(&entry.format.track_type),
    partial_download_duration_secs,
  );

  let (mut rx, child) = match runner.spawn() {
    Ok(result) => result,
    Err(err) => {
      let message = format!("Failed to spawn yt-dlp: {err}");
      let _ = app.emit(
        "media_fatal",
        MediaFatalPayload::with_exit(entry.group_id.clone(), entry.id.clone(), 1, message),
      );
      return Attempt::Done(Err(YtdlpDownloadError::SpawnFailed(err)));
    }
  };
  let mut cancel_rx = subscribe_group(&entry.group_id);
  let mut log: Vec<String> = Vec::new();
  let mut diagnostics: Vec<MediaDiagnosticPayload> = Vec::new();
  let mut written = WrittenFiles::default();

  loop {
    tokio::select! {
      event = rx.recv() => {
        let Some(event) = event else {
          break;
        };

        if is_cancelled_now(&cancel_rx) {
          tracing::info!("Cancelled processing for group_id {}", entry.group_id);
          let _ = child.kill_tree();
          written.remove_leftovers().await;
          return Attempt::Done(Ok(()));
        }

        match event {
          YtdlpCommandEvent::Stdout(line) | YtdlpCommandEvent::Stderr(line) => {
            let line_str = String::from_utf8_lossy(&line).into_owned();
            written.observe(&line_str);
            store_log_line(&line_str, entry, app.state::<LogStoreState>(), app);
            parse_progress_line(&line_str, &mut progress_parser, app);
            if let Some(event) = error_parser.parse_line(&line_str) {
              diagnostics.push(MediaDiagnosticPayload::from_diagnostic_event(event));
            }
            if line_str.starts_with("ERROR") || line_str.starts_with("WARNING") {
              log.push(line_str);
            }
          }
          YtdlpCommandEvent::Terminated(term) => {
            if term.code == Some(0) {
              if !finish_files(app, entry, paths_file, &mut cancel_rx).await {
                tracing::info!("Cancelled processing for group_id {}", entry.group_id);
                return Attempt::Done(Ok(()));
              }
              for diagnostic in diagnostics {
                app.emit("media_diagnostic", diagnostic).ok();
              }
              let _ = app.emit(
                "media_complete",
                MediaProgressComplete {
                  id: entry.id.clone(),
                  group_id: entry.group_id.clone(),
                },
              );
              return Attempt::Done(Ok(()));
            }
            return Attempt::Failed {
              exit: term.code.unwrap_or(1),
              log,
              diagnostics,
            };
          }
          YtdlpCommandEvent::Error(err) => {
            let msg = format!("Download failed for group {}: {}", entry.group_id, err);
            emit_internal_fatal(app, entry, msg, Some(err.clone()));
            return Attempt::Done(Err(YtdlpDownloadError::RunnerError(err)));
          }
        }
      }
      _ = cancel_rx.changed() => {
        if is_cancelled_now(&cancel_rx) {
          tracing::info!("Cancelled processing for group_id {}", entry.group_id);
          let _ = child.kill_tree();
          written.remove_leftovers().await;
          return Attempt::Done(Ok(()));
        }
      }
    }
  }

  emit_internal_fatal(
    app,
    entry,
    "yt-dlp event stream ended unexpectedly".to_string(),
    None,
  );
  Attempt::Done(Err(YtdlpDownloadError::EventStreamEnded))
}

/// Post-processes every file yt-dlp finished (audio-only video downloads to
/// m4a; VP9/AV1 to HEVC on macOS), reporting a "converting" stage in the row.
/// Returns false when the download was cancelled meanwhile.
async fn finish_files(
  app: &AppHandle,
  entry: &DownloadEntry,
  paths_file: &Path,
  cancel_rx: &mut watch::Receiver<bool>,
) -> bool {
  let Ok(listing) = tokio::fs::read_to_string(paths_file).await else {
    return true;
  };
  let bin_dir = app.state::<PathsManager>().bin_dir().clone();
  let apple_playback = cfg!(target_os = "macos")
    && app
      .state::<crate::SharedConfig>()
      .load()
      .output
      .apple_playback;
  for line in listing.lines().filter(|line| !line.trim().is_empty()) {
    let path = PathBuf::from(line.trim());
    if !path.is_file() {
      continue;
    }
    let finished = postprocess::finish(&bin_dir, &path, apple_playback, cancel_rx, |event| {
      emit_finish_event(app, entry, event)
    })
    .await;
    if !finished {
      return false;
    }
  }
  true
}

fn emit_finish_event(app: &AppHandle, entry: &DownloadEntry, event: FinishEvent) {
  match event {
    FinishEvent::Converting => {
      let stage = MediaProgressStage {
        id: entry.id.clone(),
        group_id: entry.group_id.clone(),
        stage: ProgressStage::Converting,
      };
      app.emit("media_progress_stage", stage).ok();
    }
    FinishEvent::Progress(percent) => {
      let progress = MediaProgress {
        id: entry.id.clone(),
        group_id: entry.group_id.clone(),
        category: ProgressCategory::Video,
        percentage: Some(percent),
        speed_bps: None,
        eta_secs: None,
      };
      app.emit("media_progress", progress).ok();
    }
    FinishEvent::Moved(path) => {
      let destination = MediaDestination {
        id: entry.id.clone(),
        group_id: entry.group_id.clone(),
        is_merged: false,
        destination: MediaDestinationPath {
          confidence: 100,
          path: path.display().to_string(),
        },
      };
      app.emit("media_destination", destination).ok();
    }
  }
}

/// Files a yt-dlp run has started writing (streams, fragments, thumbnail),
/// so a cancelled download doesn't leave `.part`/`.ytdl` junk behind.
#[derive(Default)]
struct WrittenFiles(Vec<PathBuf>);

impl WrittenFiles {
  fn observe(&mut self, line: &str) {
    let line = line.trim_end();
    let path = if let Some(rest) = line.strip_prefix("[download] Destination: ") {
      Some(rest)
    } else if line.starts_with("[info] Writing video thumbnail") {
      line.split_once(" to: ").map(|(_, path)| path)
    } else if let Some(rest) = line.strip_prefix("[Merger] Merging formats into \"") {
      rest.strip_suffix('"')
    } else {
      None
    };
    if let Some(path) = path.filter(|path| !path.is_empty()) {
      self.0.push(PathBuf::from(path));
    }
  }

  /// Deletes every tracked file plus its siblings that extend its name
  /// (`x.mp4.part`, `x.mp4.part-Frag3.part`, `x.mp4.ytdl`).
  async fn remove_leftovers(&self) {
    if self.0.is_empty() {
      return;
    }
    // Let the killed process tree release its handles first.
    tokio::time::sleep(Duration::from_millis(300)).await;
    for path in &self.0 {
      let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
      else {
        continue;
      };
      let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        continue;
      };
      while let Ok(Some(item)) = entries.next_entry().await {
        if item
          .file_name()
          .to_str()
          .is_some_and(|n| n.starts_with(name))
        {
          let _ = tokio::fs::remove_file(item.path()).await;
        }
      }
    }
  }
}

fn emit_internal_fatal(
  app: &AppHandle,
  entry: &DownloadEntry,
  message: String,
  details: Option<String>,
) {
  let _ = app.emit(
    "media_fatal",
    MediaFatalPayload::internal(entry.group_id.clone(), entry.id.clone(), message, details),
  );
}

fn is_cancelled_now(cancel_rx: &watch::Receiver<bool>) -> bool {
  !*cancel_rx.borrow()
}

fn store_log_line(
  line: &str,
  entry: &DownloadEntry,
  log_state: State<LogStoreState>,
  app: &AppHandle,
) {
  if line.is_empty() || line.starts_with("RAW") {
    return;
  }
  let mut store = log_state.write();
  store.append_line(app, &entry.group_id, line);
}

fn parse_progress_line(line: &str, progress_parser: &mut YtdlpProgressParser, app: &AppHandle) {
  let progress_events = progress_parser.parse_line(line);

  for progress_event in progress_events {
    match progress_event {
      ProgressEvent::Destination(destination) => {
        app.emit("media_destination", destination).ok();
      }
      ProgressEvent::Progress(progress) => {
        app.emit("media_progress", progress).ok();
      }
      ProgressEvent::StageChange(progress) => {
        app.emit("media_progress_stage", progress).ok();
      }
    }
  }
}

fn download_section_duration_secs(section: &DownloadSection) -> Option<f64> {
  let start = parse_clock_secs(&section.start)?;
  let end = parse_clock_secs(&section.end)?;
  (end > start).then_some(end - start)
}

fn parse_clock_secs(value: &str) -> Option<f64> {
  let mut total = 0.0;
  let parts = value.trim().split(':').collect::<Vec<_>>();
  if parts.len() != 3 {
    return None;
  }

  for (index, part) in parts.iter().enumerate() {
    let component = part.trim().parse::<f64>().ok()?;
    total += component
      * match index {
        0 => 3600.0,
        1 => 60.0,
        2 => 1.0,
        _ => unreachable!(),
      };
  }

  Some(total)
}

#[cfg(test)]
mod written_files_tests {
  use super::WrittenFiles;
  use std::path::PathBuf;

  #[test]
  fn tracks_destinations_thumbnails_and_merges() {
    let mut files = WrittenFiles::default();
    files.observe("[download] Destination: /dl/A [x].f628.mp4\n");
    files.observe("[info] Writing video thumbnail 41 to: /dl/A [x].webp");
    files.observe("[Merger] Merging formats into \"/dl/A [x].mp4\"");
    files.observe("[download]  12.0% of 10MiB");
    assert_eq!(
      files.0,
      vec![
        PathBuf::from("/dl/A [x].f628.mp4"),
        PathBuf::from("/dl/A [x].webp"),
        PathBuf::from("/dl/A [x].mp4"),
      ]
    );
  }

  #[tokio::test]
  async fn removes_partial_files_only() {
    let dir = std::env::temp_dir().join(format!(
      "social-downloader-leftovers-{}",
      std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    for name in [
      "v.f1.mp4.part",
      "v.f1.mp4.part-Frag2.part",
      "v.f1.mp4.ytdl",
      "keep.mp4",
    ] {
      std::fs::write(dir.join(name), b"x").unwrap();
    }
    let mut files = WrittenFiles::default();
    files.observe(&format!(
      "[download] Destination: {}",
      dir.join("v.f1.mp4").display()
    ));
    files.remove_leftovers().await;
    let left: Vec<_> = std::fs::read_dir(&dir)
      .unwrap()
      .map(|e| e.unwrap().file_name())
      .collect();
    assert_eq!(left, vec![std::ffi::OsString::from("keep.mp4")]);
    std::fs::remove_dir_all(&dir).unwrap();
  }
}
