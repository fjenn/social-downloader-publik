//! Captions the site already has, fetched through yt-dlp without the video.

use super::parse::parse_subtitles;
use super::{Transcript, TranscriptSource, WorkDir};
use crate::runners::youtube;
use crate::runners::ytdlp_runner::YtdlpRunner;
use serde_json::Value;
use std::path::Path;

/// Tracks that are not speech captions.
const NOT_CAPTIONS: [&str; 3] = ["live_chat", "danmaku", "comments"];

/// Runs yt-dlp `-J` for one video and saves the JSON, so later steps can
/// reuse it with `--load-info-json` instead of extracting again.
///
/// With `app`, a failed or blocked run gets the same second chances as a
/// download: a newer yt-dlp, then the user's browser sign-in.
pub async fn fetch_info(
  app: Option<&tauri::AppHandle>,
  new_runner: &(dyn Fn() -> YtdlpRunner + Sync),
  url: &str,
  dir: &WorkDir,
) -> Result<Value, String> {
  let mut blocked_retries = 0;
  let mut recovery = crate::runners::recovery::Attempts::default();
  let output = loop {
    let runner = new_runner()
      .with_network_args(None)
      .with_sign_in_args(url)
      .with_args([
        "-J",
        "--no-playlist",
        "--skip-download",
        "--ignore-no-formats-error",
      ])
      .with_url(url);
    let permit = youtube::permit_for(url).await;
    let output = runner.output().await?;
    drop(permit);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() && youtube::should_retry(url, &stderr, blocked_retries) {
      tokio::time::sleep(youtube::backoff(blocked_retries)).await;
      blocked_retries += 1;
      continue;
    }
    // --ignore-no-formats-error lets a blocked page "succeed" without its
    // tracks, so a sign-in hint counts as a failure here too.
    let blocked = crate::runners::recovery::needs_sign_in(&stderr);
    if !output.status.success() || blocked {
      if let Some(app) = app {
        if !matches!(
          recovery.next(app, url, &stderr).await,
          crate::runners::recovery::Recovery::GiveUp
        ) {
          continue;
        }
      }
      if !output.status.success() {
        return Err(last_error_line(&stderr));
      }
    }
    break output;
  };
  std::fs::write(dir.path().join("info.json"), &output.stdout).map_err(|e| e.to_string())?;
  serde_json::from_slice(&output.stdout).map_err(|e| format!("Unreadable video info: {e}"))
}

pub fn last_error_line(stderr: &str) -> String {
  stderr
    .lines()
    .rev()
    .find(|l| l.contains("ERROR"))
    .or_else(|| stderr.lines().rev().find(|l| !l.trim().is_empty()))
    .unwrap_or("yt-dlp failed")
    .trim()
    .to_string()
}

#[derive(Debug, PartialEq)]
pub struct Pick {
  pub key: String,
  pub auto: bool,
}

fn keys(info: &Value, field: &str) -> Vec<String> {
  let Some(map) = info.get(field).and_then(Value::as_object) else {
    return Vec::new();
  };
  let mut keys: Vec<String> = map
    .iter()
    .filter(|(k, v)| {
      !NOT_CAPTIONS.contains(&k.as_str()) && v.as_array().is_some_and(|a| !a.is_empty())
    })
    .map(|(k, _)| k.clone())
    .collect();
  keys.sort();
  keys
}

fn base(code: &str) -> String {
  code
    .split(['-', '_'])
    .next()
    .unwrap_or(code)
    .to_ascii_lowercase()
}

fn find(keys: &[String], want: &str) -> Option<String> {
  keys
    .iter()
    .find(|k| k.eq_ignore_ascii_case(want))
    .or_else(|| keys.iter().find(|k| base(k) == base(want)))
    .cloned()
}

/// Picks the best caption track: real captions in the spoken language, then
/// in the user's languages, then any; otherwise the auto-generated track in
/// the spoken language (never a machine translation of it when avoidable).
pub fn choose(info: &Value, preferred: &[String]) -> Option<Pick> {
  let manual = keys(info, "subtitles");
  let auto = keys(info, "automatic_captions");
  let spoken = info.get("language").and_then(Value::as_str);

  let mut wants: Vec<&str> = Vec::new();
  wants.extend(spoken);
  wants.extend(preferred.iter().map(String::as_str));

  if let Some(key) = wants
    .iter()
    .find_map(|w| find(&manual, w))
    .or_else(|| manual.first().cloned())
  {
    return Some(Pick { key, auto: false });
  }

  let key = auto
    .iter()
    .find(|k| k.ends_with("-orig"))
    .cloned()
    .or_else(|| spoken.and_then(|s| find(&auto, s)))
    .or_else(|| (auto.len() <= 3).then(|| auto.first().cloned()).flatten())
    .or_else(|| preferred.iter().find_map(|w| find(&auto, w)))
    .or_else(|| auto.first().cloned())?;
  Some(Pick { key, auto: true })
}

pub async fn fetch(
  new_runner: &(dyn Fn() -> YtdlpRunner + Sync),
  info: &Value,
  dir: &WorkDir,
  preferred: &[String],
) -> Result<Option<Transcript>, String> {
  let Some(pick) = choose(info, preferred) else {
    return Ok(None);
  };
  let out = dir.path().join("sub");
  let output = new_runner()
    .with_network_args(None)
    .with_args([
      "--load-info-json",
      &dir.path().join("info.json").display().to_string(),
      "--skip-download",
      "--ignore-no-formats-error",
      if pick.auto {
        "--write-auto-subs"
      } else {
        "--write-subs"
      },
      "--sub-langs",
      &regex_escape(&pick.key),
      "--sub-format",
      "json3/vtt/srt/ttml/best",
      "-o",
      &out.display().to_string(),
    ])
    .output()
    .await?;
  let Some(file) = find_sub_file(dir.path()) else {
    let stderr = String::from_utf8_lossy(&output.stderr);
    return Err(last_error_line(&stderr));
  };
  let ext = file
    .extension()
    .and_then(|e| e.to_str())
    .unwrap_or_default()
    .to_ascii_lowercase();
  let body = std::fs::read(&file).map_err(|e| e.to_string())?;
  let segments = parse_subtitles(&ext, &String::from_utf8_lossy(&body));
  if segments.is_empty() {
    return Ok(None);
  }
  Ok(Some(Transcript {
    source: if pick.auto {
      TranscriptSource::AutoCaptions
    } else {
      TranscriptSource::Captions
    },
    language: Some(pick.key.trim_end_matches("-orig").to_string()),
    segments,
  }))
}

fn regex_escape(key: &str) -> String {
  format!("^{}$", regex::escape(key))
}

fn find_sub_file(dir: &Path) -> Option<std::path::PathBuf> {
  std::fs::read_dir(dir)
    .ok()?
    .flatten()
    .map(|e| e.path())
    .find(|p| {
      p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("sub.") && !n.ends_with(".part"))
    })
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  fn prefs() -> Vec<String> {
    vec!["de".into(), "en".into()]
  }

  #[test]
  fn prefers_manual_in_spoken_language() {
    let info = json!({
      "language": "fr",
      "subtitles": {"en": [{"ext":"vtt"}], "fr-FR": [{"ext":"vtt"}], "live_chat": [{"ext":"json"}]},
      "automatic_captions": {"fr-orig": [{"ext":"vtt"}]}
    });
    assert_eq!(
      choose(&info, &prefs()),
      Some(Pick {
        key: "fr-FR".into(),
        auto: false
      })
    );
  }

  #[test]
  fn manual_falls_back_to_user_language_then_any() {
    let info = json!({"subtitles": {"ja": [{"ext":"vtt"}], "en": [{"ext":"vtt"}]}});
    assert_eq!(choose(&info, &prefs()).unwrap().key, "en");
    let info = json!({"subtitles": {"ja": [{"ext":"vtt"}]}});
    assert_eq!(choose(&info, &prefs()).unwrap().key, "ja");
  }

  #[test]
  fn auto_uses_original_track_not_translation() {
    let info = json!({
      "language": "es",
      "subtitles": {"live_chat": [{"ext":"json"}]},
      "automatic_captions": {"de": [{"ext":"vtt"}], "en": [{"ext":"vtt"}], "es": [{"ext":"vtt"}], "es-orig": [{"ext":"vtt"}]}
    });
    assert_eq!(
      choose(&info, &prefs()),
      Some(Pick {
        key: "es-orig".into(),
        auto: true
      })
    );
  }

  #[test]
  fn no_tracks_means_none() {
    assert_eq!(choose(&json!({"subtitles": {}}), &prefs()), None);
    assert_eq!(choose(&json!({"subtitles": {"en": []}}), &prefs()), None);
  }
}
