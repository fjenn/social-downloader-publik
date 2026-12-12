//! Transcription on this computer with whisper.cpp, for videos without captions.

use super::{progress, Segment, Transcript, TranscriptSource, WorkDir};
use crate::paths::PathsManager;
use crate::runners::ytdlp_runner::YtdlpRunner;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Manager};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

pub const MODEL_FILE: &str = "ggml-small-q8_0.bin";
pub const MODEL_URL: &str =
  "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q8_0.bin";
const MODEL_SHA256: &str = "49c8fb02b65e6049d5fa6c04f81f53b867b5ec9540406812c643f177317f779f";
pub const MODEL_BYTES: u64 = 264_464_607;
const SAMPLE_RATE: usize = 16_000;

pub fn models_dir(app: &AppHandle) -> PathBuf {
  app.state::<PathsManager>().app_dir().join("models")
}

pub fn model_ready(app: &AppHandle) -> bool {
  models_dir(app).join(MODEL_FILE).is_file()
}

/// Downloads the speech model once, checking its SHA-256 before use.
pub async fn ensure_model(
  app: &AppHandle,
  request_id: &str,
  cancel: &AtomicBool,
) -> Result<PathBuf, String> {
  download_model(&models_dir(app), cancel, |percent| {
    progress(app, request_id, "model", Some(percent))
  })
  .await
}

/// Puts the speech model in `dir` (download + SHA-256 check) unless it is there.
pub async fn download_model(
  dir: &Path,
  cancel: &AtomicBool,
  on_progress: impl Fn(f64),
) -> Result<PathBuf, String> {
  let path = dir.join(MODEL_FILE);
  if path.is_file() {
    return Ok(path);
  }
  std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
  let part = dir.join(format!("{MODEL_FILE}.part"));
  let client = reqwest::Client::builder()
    .user_agent("SocialDownloader")
    .build()
    .map_err(|e| e.to_string())?;
  let mut response = client
    .get(MODEL_URL)
    .send()
    .await
    .and_then(|r| r.error_for_status())
    .map_err(|e| format!("Couldn't download the speech model: {e}"))?;
  let total = response.content_length().unwrap_or(MODEL_BYTES);
  let mut file = std::fs::File::create(&part).map_err(|e| e.to_string())?;
  let mut hasher = Sha256::new();
  let mut done: u64 = 0;
  let mut last_percent = u64::MAX;
  loop {
    if cancel.load(Ordering::Relaxed) {
      drop(file);
      let _ = std::fs::remove_file(&part);
      return Err(super::CANCELLED.into());
    }
    let chunk = match response.chunk().await {
      Ok(Some(chunk)) => chunk,
      Ok(None) => break,
      Err(e) => {
        drop(file);
        let _ = std::fs::remove_file(&part);
        return Err(format!("Couldn't download the speech model: {e}"));
      }
    };
    hasher.update(&chunk);
    file.write_all(&chunk).map_err(|e| e.to_string())?;
    done += chunk.len() as u64;
    let percent = done * 100 / total.max(1);
    if percent != last_percent {
      last_percent = percent;
      on_progress(percent as f64);
    }
  }
  file.flush().map_err(|e| e.to_string())?;
  drop(file);
  if hex::encode(hasher.finalize()) != MODEL_SHA256 {
    let _ = std::fs::remove_file(&part);
    return Err("The speech model download was damaged. Please try again.".into());
  }
  std::fs::rename(&part, &path).map_err(|e| e.to_string())?;
  Ok(path)
}

/// Downloads only the audio of the video (smallest useful stream). With `app`,
/// a failed run gets the same second chances as a download (newer yt-dlp,
/// browser sign-in).
pub async fn download_audio(
  app: Option<&AppHandle>,
  new_runner: &(dyn Fn() -> YtdlpRunner + Sync),
  url: &str,
  dir: &WorkDir,
) -> Result<PathBuf, String> {
  let out = dir.path().join("audio.%(ext)s");
  let mut blocked_retries = 0;
  let mut recovery = crate::runners::recovery::Attempts::default();
  loop {
    let runner = new_runner()
      .with_network_args(None)
      .with_args([
        "-f",
        "ba[abr<=160]/ba/b[height<=480]/b/bv*+ba",
        "--no-playlist",
        "--no-part",
        "-o",
        &out.display().to_string(),
      ])
      .with_sign_in_args(url)
      .with_url(url);
    let permit = crate::runners::youtube::permit_for(url).await;
    let output = runner.output().await?;
    drop(permit);
    let found = std::fs::read_dir(dir.path())
      .map_err(|e| e.to_string())?
      .flatten()
      .map(|e| e.path())
      .find(|p| {
        p.file_name()
          .and_then(|n| n.to_str())
          .is_some_and(|n| n.starts_with("audio."))
      });
    if let Some(path) = found {
      return Ok(path);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if crate::runners::youtube::should_retry(url, &stderr, blocked_retries) {
      tokio::time::sleep(crate::runners::youtube::backoff(blocked_retries)).await;
      blocked_retries += 1;
      continue;
    }
    if let Some(app) = app {
      if !matches!(
        recovery.next(app, url, &stderr).await,
        crate::runners::recovery::Recovery::GiveUp
      ) {
        continue;
      }
    }
    return Err(super::captions::last_error_line(&stderr));
  }
}

/// Decodes any media file to 16 kHz mono f32 with the bundled ffmpeg.
pub fn decode_pcm(ffmpeg: &Path, input: &Path) -> Result<Vec<f32>, String> {
  let mut command = Command::new(ffmpeg);
  command
    .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
    .arg(input)
    .args(["-vn", "-ac", "1", "-ar", "16000", "-f", "f32le", "-"])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
  crate::runners::ytdlp_process::configure_command(&mut command).map_err(|e| e.to_string())?;
  let output = command
    .output()
    .map_err(|e| format!("ffmpeg failed to run: {e}"))?;
  if !output.status.success() {
    return Err(format!(
      "Couldn't read the audio: {}",
      String::from_utf8_lossy(&output.stderr).trim()
    ));
  }
  Ok(
    output
      .stdout
      .as_chunks::<4>()
      .0
      .iter()
      .map(|b| f32::from_le_bytes(*b))
      .collect(),
  )
}

pub fn ffmpeg_path(app: &AppHandle) -> PathBuf {
  let bin = app.state::<PathsManager>().bin_dir().clone();
  let exe = bin.join(if cfg!(windows) {
    "ffmpeg.exe"
  } else {
    "ffmpeg"
  });
  if exe.is_file() {
    exe
  } else {
    PathBuf::from("ffmpeg")
  }
}

/// Runs whisper on the samples. `on_progress` gets 0–100.
pub fn transcribe(
  model: &Path,
  pcm: &[f32],
  cancel: Arc<AtomicBool>,
  on_progress: impl FnMut(i32) + 'static,
) -> Result<Transcript, String> {
  whisper_rs::install_logging_hooks();
  #[cfg(target_arch = "x86_64")]
  if !(is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma")) {
    return Err("Transcribing on this computer needs a newer processor (2013 or later).".into());
  }
  if pcm.len() < SAMPLE_RATE / 2 {
    return Err("This video has no audio to transcribe.".into());
  }
  let ctx = WhisperContext::new_with_params(model, WhisperContextParameters::default())
    .map_err(|e| format!("Couldn't load the speech model: {e}"))?;
  let mut state = ctx.create_state().map_err(|e| e.to_string())?;
  let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
  let threads = std::thread::available_parallelism()
    .map(|n| n.get())
    .unwrap_or(4)
    .clamp(1, 8);
  params.set_n_threads(threads as i32);
  params.set_language(Some("auto"));
  params.set_translate(false);
  params.set_print_special(false);
  params.set_print_progress(false);
  params.set_print_realtime(false);
  params.set_print_timestamps(false);
  params.set_suppress_blank(true);
  params.set_progress_callback_safe(on_progress);
  // Not `set_abort_callback_safe`: in whisper-rs 0.16 its trampoline reads
  // the closure as the wrong type and aborts at random.
  unsafe extern "C" fn should_abort(data: *mut std::ffi::c_void) -> bool {
    (*(data as *const AtomicBool)).load(Ordering::Relaxed)
  }
  // SAFETY: `cancel` outlives `state.full` below, and the flag is atomic.
  unsafe {
    params.set_abort_callback(Some(should_abort));
    params.set_abort_callback_user_data(Arc::as_ptr(&cancel) as *mut std::ffi::c_void);
  }

  let result = state.full(params, pcm);
  if cancel.load(Ordering::Relaxed) {
    return Err(super::CANCELLED.into());
  }
  result.map_err(|e| format!("Transcription failed: {e}"))?;

  let language = whisper_rs::get_lang_str(state.full_lang_id_from_state()).map(str::to_string);
  let segments: Vec<Segment> = state
    .as_iter()
    .filter_map(|seg| {
      let text = seg.to_str_lossy().ok()?.trim().to_string();
      (!text.is_empty() && !is_noise(&text)).then(|| Segment {
        start: seg.start_timestamp() as f64 / 100.0,
        text,
      })
    })
    .collect();
  Ok(Transcript {
    source: TranscriptSource::Local,
    language,
    segments,
  })
}

/// Whisper writes tags like "[MUSIC PLAYING]", "(applause)" or "♪" for
/// sounds that aren't speech.
fn is_noise(text: &str) -> bool {
  let t = text.trim();
  let bracketed = |open: char, close: char| {
    t.starts_with(open)
      && t.ends_with(close)
      && t[1..t.len() - close.len_utf8()]
        .find([open, close])
        .is_none()
  };
  bracketed('[', ']')
    || bracketed('(', ')')
    || bracketed('*', '*')
    || t.chars().all(|c| !c.is_alphanumeric())
}

/// Release check: `SOCIAL_DL_WHISPER_SELFTEST=<model>|<16 kHz mono 16-bit wav>|<out file>`
/// transcribes the file with the shipped whisper build, writes the text (or
/// the error) to the out file and exits. Lets a test machine run the real
/// installer's binary without the window.
pub fn self_test_from_env() -> bool {
  let Ok(spec) = std::env::var("SOCIAL_DL_WHISPER_SELFTEST") else {
    return false;
  };
  let parts: Vec<&str> = spec.split('|').collect();
  let [model, wav, out] = parts[..] else {
    return true;
  };
  let started = std::time::Instant::now();
  let result = std::fs::read(wav)
    .map_err(|e| e.to_string())
    .and_then(|bytes| {
      let data = bytes
        .windows(4)
        .position(|w| w == b"data")
        .ok_or("not a wav file")?;
      let pcm: Vec<f32> = bytes[data + 8..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
        .collect();
      transcribe(
        Path::new(model),
        &pcm,
        Arc::new(AtomicBool::new(false)),
        |_| {},
      )
    });
  let report = match result {
    Ok(t) => format!(
      "OK {:.1}s\n{}",
      started.elapsed().as_secs_f64(),
      t.segments
        .iter()
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
    ),
    Err(e) => format!("ERROR {e}"),
  };
  let _ = std::fs::write(out, report);
  true
}

#[cfg(test)]
mod tests {
  use super::is_noise;

  #[test]
  fn sound_tags_are_noise() {
    for t in [
      "[MUSIC PLAYING]",
      "(applause)",
      "♪",
      "[BLANK_AUDIO]",
      "*laughs*",
      " ♪♪ ",
    ] {
      assert!(is_noise(t), "{t}");
    }
    for t in ["Hello [laughs] there", "(Laughter) you get started", "Ok."] {
      assert!(!is_noise(t), "{t}");
    }
  }
}
