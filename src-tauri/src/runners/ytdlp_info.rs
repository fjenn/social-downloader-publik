use crate::logging::LogStoreState;
use crate::models::download::{DownloadOverrides, FormatOptions};
use crate::models::{MediaDiagnosticPayload, MediaFatalPayload, ParsedMedia, TrackType};
use crate::parsers::ytdlp_error::{DiagnosticMatcher, YtdlpErrorParser};
use crate::parsers::ytdlp_info::parse_ytdlp_info;
use crate::runners::youtube;
use crate::runners::ytdlp_runner::YtdlpRunner;
use crate::snapchat;
use crate::tumblr;
use std::borrow::Cow;
use std::fmt;
use tauri::{AppHandle, Emitter, Manager};

#[derive(Debug)]
pub enum YtdlpInfoFetchError {
  InvalidDiagnosticRules(String),
  RunnerFailed(String),
  NonZeroExit(i32),
  ParseFailed(String),
}

impl fmt::Display for YtdlpInfoFetchError {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self {
      Self::InvalidDiagnosticRules(e) => write!(f, "Invalid diagnostic rules: {e}"),
      Self::RunnerFailed(e) => write!(f, "yt-dlp invocation failed: {e}"),
      Self::NonZeroExit(code) => write!(f, "yt-dlp exited with code {code}"),
      Self::ParseFailed(e) => write!(f, "Failed to parse yt-dlp output: {e}"),
    }
  }
}

impl std::error::Error for YtdlpInfoFetchError {}

/// The yt-dlp invocation used to fetch metadata for a URL.
pub fn build_info_runner(
  runner: YtdlpRunner,
  url: &str,
  format: Option<FormatOptions>,
  overrides: Option<&DownloadOverrides>,
) -> YtdlpRunner {
  runner
    .with_format_args(
      &format.unwrap_or(FormatOptions {
        track_type: TrackType::Both,
        abr: None,
        height: None,
        fps: None,
        audio_encoding: None,
        video_encoding: None,
        audio_track: None,
        video_track: None,
      }),
      None,
    )
    .with_input_args(overrides)
    .with_input_filter_args(overrides)
    .with_network_args(overrides)
    .with_sign_in_args(url)
    .with_args(["-J", "--flat-playlist"])
    .with_url(url)
}

pub async fn run_ytdlp_info_fetch(
  app: &AppHandle,
  id: String,
  group_id: String,
  url: &str,
  format: Option<FormatOptions>,
  overrides: Option<DownloadOverrides>,
) -> Result<Option<ParsedMedia>, YtdlpInfoFetchError> {
  static RULES_JSON: &str = include_str!("../diagnostic_rules.json");

  if snapchat::is_snapchat_url(url) {
    return match snapchat::fetch_parsed(url, id.clone()).await {
      Ok(media) => Ok(Some(media)),
      Err(message) => {
        let _ = app.emit(
          "media_fatal",
          MediaFatalPayload::with_exit(group_id, id, 1, message.clone()),
        );
        Err(YtdlpInfoFetchError::RunnerFailed(message))
      }
    };
  }

  // yt-dlp can't read Tumblr posts logged out (#17914); posts that only embed
  // another site continue below with that site's URL.
  let tumblr_external;
  let url = if tumblr::post_ref(url).is_some() {
    match tumblr::resolve(url).await {
      Ok(tumblr::Resolved::Native(post)) => {
        return tumblr::parsed_media(&post, id.clone())
          .map(Some)
          .map_err(YtdlpInfoFetchError::ParseFailed);
      }
      Ok(tumblr::Resolved::External(external)) => {
        tumblr_external = external;
        tumblr_external.as_str()
      }
      Err(message) => {
        let _ = app.emit(
          "media_fatal",
          MediaFatalPayload::with_exit(group_id, id, 1, message.clone()),
        );
        return Err(YtdlpInfoFetchError::RunnerFailed(message));
      }
    }
  } else {
    url
  };

  let matcher = match DiagnosticMatcher::from_json(RULES_JSON) {
    Ok(m) => m,
    Err(e) => {
      let _ = app.emit(
        "media_fatal",
        MediaFatalPayload::internal(
          group_id.clone(),
          id.clone(),
          format!("Invalid diagnostic rules: {e}"),
          None,
        ),
      );
      return Err(YtdlpInfoFetchError::InvalidDiagnosticRules(e.to_string()));
    }
  };

  let error_parser = YtdlpErrorParser::new(&id, &group_id, matcher);

  let mut blocked_retries = 0;
  let mut recovery = crate::runners::recovery::Attempts::default();
  let output = loop {
    let runner = build_info_runner(
      YtdlpRunner::new(app),
      url,
      format.clone(),
      overrides.as_ref(),
    );
    let permit = youtube::permit_for(url).await;
    let result = runner.output().await;
    drop(permit);
    let output = match result {
      Ok(o) => o,
      Err(e) => {
        let _ = app.emit(
          "media_fatal",
          MediaFatalPayload::with_exit(
            group_id.clone(),
            id.clone(),
            1,
            format!("Failed to spawn yt-dlp: {e}"),
          ),
        );
        return Err(YtdlpInfoFetchError::RunnerFailed(e));
      }
    };
    if !output.status.success()
      && youtube::should_retry(
        url,
        &String::from_utf8_lossy(&output.stderr),
        blocked_retries,
      )
    {
      let delay = youtube::backoff(blocked_retries);
      blocked_retries += 1;
      tracing::info!("YouTube blocked info fetch {id}; retry {blocked_retries} in {delay:?}");
      tokio::time::sleep(delay).await;
      continue;
    }
    if !output.status.success() {
      let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
      );
      if !matches!(
        recovery.next(app, url, &text).await,
        crate::runners::recovery::Recovery::GiveUp
      ) {
        continue;
      }
    }
    break output;
  };

  let stdout_text = String::from_utf8_lossy(&output.stdout);
  let stderr_text = String::from_utf8_lossy(&output.stderr);

  let log_state = app.state::<LogStoreState>();

  {
    let mut lines: Vec<&str> = Vec::new();
    if !stderr_text.is_empty() {
      lines.extend(stderr_text.lines());
    }
    if !stdout_text.is_empty() {
      lines.extend(stdout_text.lines());
    }

    {
      let mut store = log_state.write();
      store.append_lines(app, &group_id, stderr_text.lines());
    }

    let events = error_parser.parse_lines(lines);
    for event in events {
      let _ = app.emit(
        "media_diagnostic",
        MediaDiagnosticPayload::from_diagnostic_event(event),
      );
    }
  }

  let status_code: i32 = output.status.code().unwrap_or(1);
  if status_code != 0 {
    let parsed_events =
      error_parser.parse_lines(stderr_text.lines().chain(stdout_text.lines()).collect());

    // Truncate very large stderr payloads.
    let stderr_snippet: Cow<str> = if stderr_text.len() > 8_192 {
      Cow::Owned(format!(
        "{}… (truncated, {} bytes total)",
        &stderr_text[..8_192],
        stderr_text.len()
      ))
    } else if stderr_text.is_empty() {
      if let Some(last_event) = parsed_events.last() {
        Cow::Owned(last_event.raw.clone())
      } else {
        Cow::Owned(format!("yt-dlp exited with code {status_code}"))
      }
    } else {
      stderr_text.clone()
    };

    let _ = app.emit(
      "media_fatal",
      MediaFatalPayload::with_exit(
        group_id.clone(),
        id.clone(),
        status_code,
        stderr_snippet.into_owned(),
      ),
    );
    return Err(YtdlpInfoFetchError::NonZeroExit(status_code));
  }

  match parse_ytdlp_info(&stdout_text, id.clone()) {
    Ok(media) => {
      // Lets the Transcript box skip a second lookup of the same video.
      crate::transcript::remember_info(url, &stdout_text);
      Ok(Some(media))
    }
    Err(e) => {
      let _ = app.emit(
        "media_fatal",
        MediaFatalPayload::with_exit(
          group_id.clone(),
          id.clone(),
          1,
          format!("Failed to parse yt-dlp output: {e}"),
        ),
      );
      Err(YtdlpInfoFetchError::ParseFailed(e.to_string()))
    }
  }
}
