//! Live end-to-end checks against real public URLs, through the same code the
//! app runs: binaries install (signed manifest), metadata fetch
//! (`build_info_runner` / Snapchat and Tumblr modules), download (`build_download_runner`
//! + `YtdlpRunner::spawn` + the progress parser), then ffprobe on the result.
//!
//! Ignored by default (network, ~100 MB of tools). Run with:
//!   SOCIAL_DL_LIVE_DIR=/some/scratch cargo test live_ -- --ignored --test-threads=4
//! Run `live_00_install_binaries` first (or together; the others wait for it).
//! Downloaded media is deleted after each check; delete SOCIAL_DL_LIVE_DIR when done.

use crate::binaries::binaries_manager::BinariesManager;
use crate::models::download::{
  DownloadOverrides, DownloadSection, FormatOptions, OutputOverrides, PartialDownloadOverride,
};
use crate::models::{ParsedMedia, ParsedSingleVideo, ProgressEvent, TrackType};
use crate::parsers::ytdlp_info::parse_ytdlp_info;
use crate::parsers::ytdlp_progress::{progress_category_for_track_type, YtdlpProgressParser};
use crate::runners::postprocess::{self, FinishEvent};
use crate::runners::template_context::TemplateContext;
use crate::runners::youtube;
use crate::runners::ytdlp_download::build_download_runner;
use crate::runners::ytdlp_info::build_info_runner;
use crate::runners::ytdlp_runner::{YtdlpCommandEvent, YtdlpRunner};
use crate::scheduling::download_pipeline::DownloadEntry;
use crate::snapchat;
use crate::state::config_models::Config;
use crate::state::preferences_models::Preferences;
use crate::tumblr;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const TOOLS: [&str; 4] = ["yt-dlp", "ffmpeg", "ffprobe", "deno"];

fn live_dir() -> PathBuf {
  std::env::var_os("SOCIAL_DL_LIVE_DIR")
    .map(PathBuf::from)
    .unwrap_or_else(|| std::env::temp_dir().join("social-downloader-live"))
}

fn bin_dir() -> PathBuf {
  live_dir().join("bin")
}

fn exe(name: &str) -> PathBuf {
  bin_dir().join(if cfg!(windows) {
    format!("{name}.exe")
  } else {
    name.to_string()
  })
}

async fn wait_for_binaries() {
  for _ in 0..600 {
    if TOOLS.iter().all(|tool| exe(tool).is_file()) && bin_dir().join("metadata.json").is_file() {
      return;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
  }
  panic!("binaries not installed; run live_00_install_binaries");
}

fn runner(out_dir: &Path) -> YtdlpRunner {
  YtdlpRunner::from_parts(
    Arc::new(Config::default()),
    Arc::new(Preferences::default()),
    bin_dir(),
    out_dir.to_path_buf(),
  )
}

fn format(track_type: TrackType) -> FormatOptions {
  FormatOptions {
    track_type,
    abr: None,
    height: None,
    fps: None,
    audio_encoding: None,
    video_encoding: None,
    audio_track: None,
    video_track: None,
  }
}

struct Fetched {
  media: ParsedSingleVideo,
  /// yt-dlp's chosen format id(s) for the default (best) selection.
  chosen_format: Option<String>,
}

async fn fetch(url: &str, out_dir: &Path) -> Fetched {
  if snapchat::is_snapchat_url(url) {
    let parsed = snapchat::fetch_parsed(url, "live".into())
      .await
      .expect("snapchat fetch");
    let ParsedMedia::Single(media) = parsed else {
      panic!("expected a single Snapchat video");
    };
    return Fetched {
      media,
      chosen_format: None,
    };
  }

  if tumblr::post_ref(url).is_some() {
    let tumblr::Resolved::Native(post) = tumblr::resolve(url).await.expect("tumblr fetch") else {
      panic!("expected a Tumblr-hosted video");
    };
    let ParsedMedia::Single(media) = tumblr::parsed_media(&post, "live".into()).expect("parse")
    else {
      panic!("expected a single Tumblr video");
    };
    return Fetched {
      media,
      chosen_format: None,
    };
  }

  let _permit = youtube::permit_for(url).await;
  let output = build_info_runner(runner(out_dir), url, None, None)
    .output()
    .await
    .expect("spawn yt-dlp");
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert!(
    output.status.success(),
    "info fetch failed: {}",
    String::from_utf8_lossy(&output.stderr)
  );
  let raw: Value = serde_json::from_str(&stdout).expect("json");
  let ParsedMedia::Single(media) = parse_ytdlp_info(&stdout, "live".into()).expect("parse") else {
    panic!("expected a single video");
  };
  Fetched {
    media,
    chosen_format: raw
      .get("format_id")
      .and_then(Value::as_str)
      .map(str::to_string),
  }
}

struct Downloaded {
  file: PathBuf,
  progress_events: usize,
  last_percent: f64,
}

async fn download(
  url: &str,
  track_type: TrackType,
  section_secs: Option<u32>,
  out_dir: &Path,
) -> Downloaded {
  let overrides = section_secs.map(|secs| DownloadOverrides {
    output: Some(OutputOverrides {
      partial_download: Some(PartialDownloadOverride {
        section: Some(DownloadSection {
          id: "live".into(),
          start: "00:00:00".into(),
          end: format!("00:00:{secs:02}"),
        }),
      }),
      ..Default::default()
    }),
    ..Default::default()
  });
  let entry = DownloadEntry {
    group_id: "live".into(),
    id: "live".into(),
    url: url.into(),
    format: format(track_type.clone()),
    subtitle_inventory: None,
    overrides,
    template_context: TemplateContext {
      values: HashMap::new(),
    },
  };
  let _permit = youtube::permit_for(url).await;
  let (mut rx, _child) = build_download_runner(runner(out_dir), &entry)
    .await
    .expect("download args")
    .spawn()
    .expect("spawn yt-dlp");

  let mut parser = YtdlpProgressParser::new(
    "live",
    "live",
    progress_category_for_track_type(&track_type),
    None,
  );
  let mut progress_events = 0;
  let mut last_percent = 0.0;
  let mut log = Vec::new();
  let code = loop {
    match tokio::time::timeout(Duration::from_secs(300), rx.recv())
      .await
      .expect("download timed out")
    {
      Some(YtdlpCommandEvent::Stdout(line) | YtdlpCommandEvent::Stderr(line)) => {
        let line = String::from_utf8_lossy(&line).to_string();
        for event in parser.parse_line(&line) {
          match event {
            ProgressEvent::Progress(progress) => {
              progress_events += 1;
              if let Some(percent) = progress.percentage {
                last_percent = percent;
              }
            }
            ProgressEvent::Destination(_) | ProgressEvent::StageChange(_) => {}
          }
        }
        log.push(line);
      }
      Some(YtdlpCommandEvent::Terminated(term)) => break term.code,
      Some(YtdlpCommandEvent::Error(err)) => panic!("runner error: {err}"),
      None => panic!("event stream ended"),
    }
  };
  assert_eq!(code, Some(0), "download failed:\n{}", log.join("\n"));

  let file = std::fs::read_dir(out_dir)
    .expect("out dir")
    .filter_map(Result::ok)
    .map(|e| e.path())
    .filter(|p| {
      p.extension().is_some_and(|ext| {
        ["mp4", "mkv", "webm", "m4a", "mp3", "opus"].contains(&ext.to_str().unwrap_or(""))
      })
    })
    .max_by_key(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
    .unwrap_or_else(|| panic!("no output file:\n{}", log.join("\n")));
  Downloaded {
    file,
    progress_events,
    last_percent,
  }
}

/// The app's post-download step: m4a for audio-only, HEVC for VP9/AV1 on Mac.
async fn finish(file: &Path) -> PathBuf {
  let (_cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(true);
  let mut result = file.to_path_buf();
  let mut converted = false;
  let mut last_percent = 0.0;
  let finished = postprocess::finish(
    &bin_dir(),
    file,
    cfg!(target_os = "macos"),
    &mut cancel_rx,
    |event| match event {
      FinishEvent::Converting => converted = true,
      FinishEvent::Progress(percent) => last_percent = percent,
      FinishEvent::Moved(path) => result = path,
    },
  )
  .await;
  assert!(finished);
  if converted {
    println!(
      "LIVE converted {} ({last_percent:.0}%)",
      result.file_name().unwrap().to_string_lossy()
    );
  }
  result
}

#[derive(Debug, Default)]
struct Probe {
  width: u64,
  height: u64,
  vcodec: Option<String>,
  acodec: Option<String>,
}

fn probe(file: &Path) -> Probe {
  let output = std::process::Command::new(exe("ffprobe"))
    .args(["-v", "error", "-show_streams", "-of", "json"])
    .arg(file)
    .output()
    .expect("ffprobe");
  let json: Value = serde_json::from_slice(&output.stdout).expect("ffprobe json");
  let mut out = Probe::default();
  for stream in json["streams"].as_array().into_iter().flatten() {
    let codec = stream["codec_name"].as_str().map(str::to_string);
    match stream["codec_type"].as_str() {
      Some("video") if stream["disposition"]["attached_pic"].as_i64() != Some(1) => {
        out.width = stream["width"].as_u64().unwrap_or(0);
        out.height = stream["height"].as_u64().unwrap_or(0);
        out.vcodec = codec;
      }
      Some("audio") => out.acodec = codec,
      _ => {}
    }
  }
  out
}

/// Fetch → download → probe one URL; returns the probe for extra asserts.
async fn check(
  name: &str,
  url: &str,
  track_type: TrackType,
  section_secs: Option<u32>,
  min_height: u64,
) -> (Fetched, Probe) {
  wait_for_binaries().await;
  let out_dir = live_dir().join("out").join(name);
  let _ = std::fs::remove_dir_all(&out_dir);
  std::fs::create_dir_all(&out_dir).unwrap();

  let fetched = fetch(url, &out_dir).await;
  assert!(fetched.media.title.is_some(), "{name}: no title");
  let download_url = fetched.media.url.clone().unwrap_or_else(|| url.to_string());
  let mut downloaded = download(&download_url, track_type.clone(), section_secs, &out_dir).await;
  downloaded.file = finish(&downloaded.file).await;
  let probe = probe(&downloaded.file);
  let size = std::fs::metadata(&downloaded.file)
    .map(|m| m.len())
    .unwrap_or(0);

  println!(
    "LIVE {name}: OK title={:?} thumb={} duration={:?} format={:?} file={} {}x{} v={:?} a={:?} size={}KB progress_events={} last={:.0}%",
    fetched.media.title.as_deref().unwrap_or_default().chars().take(40).collect::<String>(),
    fetched.media.thumbnail.is_some(),
    fetched.media.duration,
    fetched.chosen_format,
    downloaded.file.file_name().unwrap().to_string_lossy(),
    probe.width,
    probe.height,
    probe.vcodec,
    probe.acodec,
    size / 1024,
    downloaded.progress_events,
    downloaded.last_percent,
  );

  if std::env::var_os("SOCIAL_DL_LIVE_KEEP").is_none() {
    let _ = std::fs::remove_dir_all(&out_dir);
  }

  assert!(downloaded.progress_events > 0, "{name}: no progress events");
  assert!(probe.acodec.is_some(), "{name}: no audio stream");
  if cfg!(target_os = "macos") {
    assert!(
      !matches!(probe.vcodec.as_deref(), Some("vp9" | "av1")),
      "{name}: {:?} left unconverted for Apple players",
      probe.vcodec
    );
  }
  if matches!(track_type, TrackType::Audio) || min_height == 0 {
    assert!(probe.vcodec.is_none(), "{name}: audio file has video");
    if matches!(track_type, TrackType::Both) {
      assert!(
        downloaded.file.extension().is_some_and(|ext| ext == "m4a"),
        "{name}: audio-only video download not saved as m4a"
      );
    }
  } else {
    assert!(probe.vcodec.is_some(), "{name}: no video stream");
    assert!(
      probe.width.max(probe.height) >= min_height,
      "{name}: {}x{} below {min_height}",
      probe.width,
      probe.height
    );
  }
  (fetched, probe)
}

#[tokio::test]
#[ignore]
async fn live_00_install_binaries() {
  let app = tauri::test::mock_app();
  let manager = BinariesManager::with_bin_dir(app.handle(), bin_dir());
  let installed = manager.sync_on_startup(true).await.expect("startup sync");
  println!("LIVE binaries installed on startup: {installed:?}");
  for tool in TOOLS {
    assert!(exe(tool).is_file(), "{tool} missing after install");
  }
  // yt-dlp must be the newest GitHub release, not whatever the manifest lags at.
  let tag = crate::binaries::binaries_manager::latest_ytdlp_tag()
    .await
    .expect("latest yt-dlp tag");
  let out = std::process::Command::new(exe("yt-dlp"))
    .arg("--version")
    .output()
    .expect("run yt-dlp");
  let version = String::from_utf8_lossy(&out.stdout).trim().to_string();
  println!("LIVE yt-dlp installed {version}, latest release {tag}");
  assert_eq!(version, tag, "installed yt-dlp is not the latest release");
}

#[tokio::test]
#[ignore]
async fn live_01_refresh_after_failure_installs_newer_ytdlp() {
  wait_for_binaries().await;
  // Pretend the installed yt-dlp is old, as after a site broke it.
  let meta_path = bin_dir().join("metadata.json");
  let mut meta: serde_json::Value =
    serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
  meta["versions"]["yt-dlp"] = "2000.01.01".into();
  std::fs::write(&meta_path, meta.to_string()).unwrap();

  let app = tauri::test::mock_app();
  let manager = BinariesManager::with_bin_dir(app.handle(), bin_dir());
  assert!(
    manager.refresh_ytdlp_now().await,
    "refresh did not install yt-dlp"
  );
  assert!(
    !manager.refresh_ytdlp_now().await,
    "second refresh within 10 min must be skipped"
  );
  let meta: serde_json::Value =
    serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
  println!(
    "LIVE refresh reinstalled yt-dlp {}",
    meta["versions"]["yt-dlp"]
  );
  assert_ne!(meta["versions"]["yt-dlp"], "2000.01.01");
}

#[tokio::test]
#[ignore]
async fn live_youtube_uses_bundled_deno() {
  wait_for_binaries().await;
  let out_dir = live_dir().join("out").join("deno");
  std::fs::create_dir_all(&out_dir).unwrap();
  let output = build_info_runner(
    runner(&out_dir),
    "https://www.youtube.com/shorts/BGQWPY4IigY",
    None,
    None,
  )
  .with_args(["-v"])
  .output()
  .await
  .unwrap();
  let stderr = String::from_utf8_lossy(&output.stderr);
  let line = stderr
    .lines()
    .find(|l| l.contains("JS runtimes"))
    .unwrap_or_default()
    .to_string();
  println!("LIVE deno: {line}");
  assert!(output.status.success());
  assert!(line.contains("deno"), "deno not used: {line}");
}

#[tokio::test]
#[ignore]
async fn live_youtube_4k() {
  let (fetched, probe) = check(
    "youtube_4k",
    "https://www.youtube.com/watch?v=aqz-KE-bpKQ",
    TrackType::Both,
    Some(4),
    3840,
  )
  .await;
  assert!(fetched.chosen_format.is_some());
  assert!(probe.height >= 2160);
}

#[tokio::test]
#[ignore]
async fn live_youtube_short() {
  check(
    "youtube_short",
    "https://www.youtube.com/shorts/BGQWPY4IigY",
    TrackType::Both,
    None,
    1280,
  )
  .await;
}

#[tokio::test]
#[ignore]
async fn live_youtube_audio_only() {
  let (_, probe) = check(
    "youtube_audio",
    "https://www.youtube.com/shorts/BGQWPY4IigY",
    TrackType::Audio,
    None,
    0,
  )
  .await;
  assert_eq!(probe.acodec.as_deref(), Some("aac"));
}

#[tokio::test]
#[ignore]
async fn live_tiktok() {
  let (fetched, _) = check(
    "tiktok",
    "https://www.tiktok.com/@hankgreen1/video/7047596209028074758",
    TrackType::Both,
    None,
    1024,
  )
  .await;
  let chosen = fetched.chosen_format.unwrap_or_default();
  assert!(
    !chosen.contains("download"),
    "picked the watermarked format: {chosen}"
  );
}

#[tokio::test]
#[ignore]
async fn live_instagram_reel() {
  check(
    "instagram",
    "https://www.instagram.com/reel/DgOj4LSicQX/",
    TrackType::Both,
    None,
    1920,
  )
  .await;
}

#[tokio::test]
#[ignore]
async fn live_x() {
  check(
    "x",
    "https://twitter.com/oshtru/status/1577855540407197696",
    TrackType::Both,
    None,
    900,
  )
  .await;
}

#[tokio::test]
#[ignore]
async fn live_facebook() {
  check(
    "facebook",
    "https://www.facebook.com/cnn/videos/10155529876156509/",
    TrackType::Both,
    None,
    1080,
  )
  .await;
}

#[tokio::test]
#[ignore]
async fn live_linkedin() {
  check(
    "linkedin",
    "https://www.linkedin.com/posts/the-mathworks_2_what-is-mathworks-cloud-center-activity-7151241570371948544-4Gu7",
    TrackType::Both,
    None,
    360,
  )
  .await;
}

#[tokio::test]
#[ignore]
async fn live_snapchat_spotlight() {
  let url = "https://www.snapchat.com/spotlight/W7_EDlXWTBiXAEEniNoMPwAAYenB4bXRtdnZlAaIWdLWBAaIWdFffAAAAAA";
  let media = snapchat::resolve_media(url).await.expect("resolve");
  assert!(
    media.media_url.contains(".1034.IRZXSOY"),
    "not the no-watermark variant: {}",
    media.media_url
  );
  check("snapchat", url, TrackType::Both, None, 640).await;
}

#[tokio::test]
#[ignore]
async fn live_snapchat_story() {
  let page = snapchat::resolve("https://www.snapchat.com/@bluecollarpuggy")
    .await
    .expect("resolve story");
  let snapchat::SnapPage::Story { items, .. } = page else {
    panic!("expected a story");
  };
  println!("LIVE snapchat_story: {} videos", items.len());
  check(
    "snapchat_story",
    &items[0].page_url,
    TrackType::Both,
    None,
    480,
  )
  .await;
}

#[tokio::test]
#[ignore]
async fn live_pinterest() {
  check(
    "pinterest",
    "https://www.pinterest.com/pin/1084663891475263837/",
    TrackType::Both,
    None,
    1136,
  )
  .await;
}

#[tokio::test]
#[ignore]
async fn live_bluesky() {
  check(
    "bluesky",
    "https://bsky.app/profile/bsky.app/post/3l3vgf77uco2g",
    TrackType::Both,
    None,
    1080,
  )
  .await;
}

#[tokio::test]
#[ignore]
async fn live_vimeo() {
  check(
    "vimeo",
    "https://vimeo.com/22439234",
    TrackType::Both,
    Some(5),
    1080,
  )
  .await;
}

#[tokio::test]
#[ignore]
async fn live_twitch_clip() {
  check(
    "twitch",
    "https://clips.twitch.tv/InquisitiveBreakableYogurtJebaited",
    TrackType::Both,
    None,
    1080,
  )
  .await;
}

#[tokio::test]
#[ignore]
async fn live_soundcloud() {
  check(
    "soundcloud",
    "https://soundcloud.com/ethmusic/lostin-powers-she-so-heavy",
    TrackType::Audio,
    Some(8),
    0,
  )
  .await;
}

#[tokio::test]
#[ignore]
async fn live_soundcloud_video_mode() {
  let (_, probe) = check(
    "soundcloud_video",
    "https://soundcloud.com/ethmusic/lostin-powers-she-so-heavy",
    TrackType::Both,
    Some(8),
    0,
  )
  .await;
  assert_eq!(probe.acodec.as_deref(), Some("aac"));
}

// Sites outside the 12 home-screen chips (src/data/sites.json).

#[tokio::test]
#[ignore]
async fn live_site_dailymotion() {
  check(
    "dailymotion",
    "https://www.dailymotion.com/video/x5kesuj",
    TrackType::Both,
    Some(10),
    720,
  )
  .await;
}

#[tokio::test]
#[ignore]
async fn live_site_streamable() {
  check(
    "streamable",
    "https://streamable.com/dnd1",
    TrackType::Both,
    Some(10),
    720,
  )
  .await;
}

#[tokio::test]
#[ignore]
async fn live_site_tumblr() {
  let (fetched, _) = check(
    "tumblr",
    "https://www.tumblr.com/maskofthedragon/626907179849564160/mona-talking-in-english",
    TrackType::Both,
    None,
    1080,
  )
  .await;
  assert!(fetched.media.thumbnail.is_some(), "tumblr: no thumbnail");
  assert!(fetched.media.duration.is_some(), "tumblr: no duration");
}

#[tokio::test]
#[ignore]
async fn live_site_tumblr_subdomain() {
  let (fetched, _) = check(
    "tumblr_subdomain",
    "https://tatianamaslanydaily.tumblr.com/post/54196191430/orphan-black-dvd-extra-behind-the-scenes",
    TrackType::Both,
    None,
    720,
  )
  .await;
  assert_eq!(fetched.media.duration, Some(127.0));
}

#[tokio::test]
#[ignore]
async fn live_site_ccc() {
  check(
    "ccc",
    "https://media.ccc.de/v/39c3-schlechte-karten-it-sicherheit-im-jahr-null-der-epa-fur-alle",
    TrackType::Both,
    Some(10),
    720,
  )
  .await;
}
