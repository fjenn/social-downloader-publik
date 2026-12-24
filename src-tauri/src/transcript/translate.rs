//! Language files for translating transcripts on this computer: the models of
//! Firefox's built-in translator, downloaded from Mozilla once per language.
//! The translating itself happens in the window (bergamot, WebAssembly).

use super::{progress, Registration, CANCELLED};
use crate::paths::PathsManager;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{AppHandle, Manager};

const RECORDS_URL: &str =
  "https://firefox.settings.services.mozilla.com/v1/buckets/main/collections/translations-models/records";
const FILES_URL: &str = "https://firefox-settings-attachments.cdn.mozilla.net/";
/// Newest model format the bundled engine reads.
const MAX_FORMAT: u32 = 2;
/// Written last, so a half-downloaded language is never used.
const MANIFEST: &str = "manifest.json";

#[derive(Debug, Deserialize)]
struct Records {
  data: Vec<Record>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
  source_language: Option<String>,
  target_language: Option<String>,
  from_lang: Option<String>,
  to_lang: Option<String>,
  file_type: String,
  version: String,
  #[serde(default, rename = "filter_expression")]
  filter: Option<String>,
  attachment: Attachment,
}

#[derive(Debug, Clone, Deserialize)]
struct Attachment {
  location: String,
  hash: String,
  size: u64,
}

impl Record {
  fn pair(&self) -> Option<(String, String)> {
    let from = self.source_language.clone().or(self.from_lang.clone())?;
    let to = self.target_language.clone().or(self.to_lang.clone())?;
    Some((from, to))
  }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct LanguagePair {
  pub from: String,
  pub to: String,
}

/// "2.1" -> (2, 1, released); "2.0a1" -> (2, 0, preview).
fn version_key(version: &str) -> Option<(u32, u32, bool)> {
  let (major, rest) = version.split_once('.')?;
  let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
  Some((
    major.parse().ok()?,
    digits.parse().ok()?,
    rest.len() == digits.len(),
  ))
}

fn complete(files: &BTreeMap<&str, &Record>) -> bool {
  files.contains_key("model")
    && files.contains_key("lex")
    && (files.contains_key("vocab")
      || (files.contains_key("srcvocab") && files.contains_key("trgvocab")))
}

/// The files of the best version of one language pair: a released one if
/// there is any, the newest format the engine reads.
fn files_for<'a>(records: &'a [Record], from: &str, to: &str) -> Option<Vec<&'a Record>> {
  let mut versions: BTreeMap<(bool, u32, u32), BTreeMap<&str, &Record>> = BTreeMap::new();
  for record in records {
    if record.pair().is_none_or(|(f, t)| f != from || t != to) {
      continue;
    }
    let Some((major, minor, released)) = version_key(&record.version) else {
      continue;
    };
    if major > MAX_FORMAT {
      continue;
    }
    let everyone = released && record.filter.as_deref().is_none_or(str::is_empty);
    versions
      .entry((everyone, major, minor))
      .or_default()
      .insert(record.file_type.as_str(), record);
  }
  versions.into_values().rev().find(complete).map(|files| {
    files
      .into_iter()
      .filter(|(kind, _)| ["model", "lex", "vocab", "srcvocab", "trgvocab"].contains(kind))
      .map(|(_, record)| record)
      .collect()
  })
}

/// Every pair to or from English; other pairs are translated by way of English.
fn pairs_in(records: &[Record]) -> Vec<LanguagePair> {
  let candidates: BTreeSet<(String, String)> = records
    .iter()
    .filter_map(Record::pair)
    .filter(|(from, to)| from == "en" || to == "en")
    .collect();
  candidates
    .into_iter()
    .filter(|(from, to)| files_for(records, from, to).is_some())
    .map(|(from, to)| LanguagePair { from, to })
    .collect()
}

fn translate_dir(app: &AppHandle) -> PathBuf {
  app
    .state::<PathsManager>()
    .app_dir()
    .join("models")
    .join("translate")
}

fn client() -> Result<reqwest::Client, String> {
  reqwest::Client::builder()
    .user_agent("SocialDownloader")
    .connect_timeout(std::time::Duration::from_secs(15))
    .read_timeout(std::time::Duration::from_secs(30))
    .build()
    .map_err(|e| e.to_string())
}

/// Mozilla's list of models, or the copy saved last time when offline.
async fn records(dir: &Path) -> Result<Vec<Record>, String> {
  let saved = dir.join("records.json");
  let fetched = async {
    client()?
      .get(RECORDS_URL)
      .send()
      .await
      .and_then(|r| r.error_for_status())
      .map_err(|e| e.to_string())?
      .bytes()
      .await
      .map_err(|e| e.to_string())
  }
  .await;
  match fetched {
    Ok(bytes) => {
      let parsed: Records = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
      std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
      let _ = std::fs::write(saved, &bytes);
      Ok(parsed.data)
    }
    Err(e) => {
      let bytes = std::fs::read(saved).map_err(|_| e)?;
      let parsed: Records = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
      Ok(parsed.data)
    }
  }
}

fn valid_code(code: &str) -> bool {
  (2..=8).contains(&code.len()) && code.chars().all(|c| c.is_ascii_alphabetic() || c == '-')
}

fn pair_dir(dir: &Path, from: &str, to: &str) -> Result<PathBuf, String> {
  if !valid_code(from) || !valid_code(to) {
    return Err("Unknown language".into());
  }
  Ok(dir.join(format!("{from}_{to}")))
}

fn saved_kinds(pair: &Path) -> Option<Vec<String>> {
  let kinds: Vec<String> =
    serde_json::from_slice(&std::fs::read(pair.join(MANIFEST)).ok()?).ok()?;
  kinds
    .iter()
    .all(|kind| pair.join(kind).is_file())
    .then_some(kinds)
}

/// Makes sure one language pair is in `dir`; returns which files it has.
async fn download(
  dir: &Path,
  from: &str,
  to: &str,
  cancel: &AtomicBool,
  on_progress: impl Fn(f64),
) -> Result<Vec<String>, String> {
  let pair = pair_dir(dir, from, to)?;
  if let Some(kinds) = saved_kinds(&pair) {
    return Ok(kinds);
  }
  let records = records(dir).await?;
  let files = files_for(&records, from, to).ok_or("That language isn't available")?;
  let total: u64 = files.iter().map(|f| f.attachment.size).sum();
  std::fs::create_dir_all(&pair).map_err(|e| e.to_string())?;
  let client = client()?;
  let mut done = 0_u64;
  let mut kinds = Vec::new();
  for record in files {
    let part = pair.join(format!("{}.part", record.file_type));
    let mut response = client
      .get(format!("{FILES_URL}{}", record.attachment.location))
      .send()
      .await
      .and_then(|r| r.error_for_status())
      .map_err(|e| e.to_string())?;
    let mut file = std::fs::File::create(&part).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
      if cancel.load(Ordering::Relaxed) {
        drop(file);
        let _ = std::fs::remove_file(&part);
        return Err(CANCELLED.into());
      }
      hasher.update(&chunk);
      file.write_all(&chunk).map_err(|e| e.to_string())?;
      done += chunk.len() as u64;
      on_progress((done * 100 / total.max(1)).min(100) as f64);
    }
    drop(file);
    if hex::encode(hasher.finalize()) != record.attachment.hash {
      let _ = std::fs::remove_file(&part);
      return Err("The download was damaged. Please try again.".into());
    }
    std::fs::rename(&part, pair.join(&record.file_type)).map_err(|e| e.to_string())?;
    kinds.push(record.file_type.clone());
  }
  let manifest = serde_json::to_vec(&kinds).map_err(|e| e.to_string())?;
  std::fs::write(pair.join(MANIFEST), manifest).map_err(|e| e.to_string())?;
  Ok(kinds)
}

#[tauri::command]
pub async fn translation_languages(app: AppHandle) -> Result<Vec<LanguagePair>, String> {
  Ok(pairs_in(&records(&translate_dir(&app)).await?))
}

#[tauri::command]
pub async fn translation_model(
  app: AppHandle,
  request_id: String,
  from: String,
  to: String,
) -> Result<Vec<String>, String> {
  let reg = Registration::new(&request_id);
  let last = std::sync::atomic::AtomicU64::new(u64::MAX);
  download(&translate_dir(&app), &from, &to, &reg.1, |percent| {
    if last.swap(percent as u64, Ordering::Relaxed) != percent as u64 {
      progress(&app, &request_id, "translator", Some(percent));
    }
  })
  .await
}

#[tauri::command]
pub async fn translation_file(
  app: AppHandle,
  from: String,
  to: String,
  kind: String,
) -> Result<tauri::ipc::Response, String> {
  let pair = pair_dir(&translate_dir(&app), &from, &to)?;
  if !saved_kinds(&pair).is_some_and(|kinds| kinds.contains(&kind)) {
    return Err("That language isn't downloaded".into());
  }
  std::fs::read(pair.join(kind))
    .map(tauri::ipc::Response::new)
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
  use super::*;

  fn record(to: &str, kind: &str, version: &str, filter: &str) -> Record {
    Record {
      source_language: Some("en".into()),
      target_language: Some(to.into()),
      from_lang: None,
      to_lang: None,
      file_type: kind.into(),
      version: version.into(),
      filter: Some(filter.into()),
      attachment: Attachment {
        location: format!("{to}-{kind}-{version}"),
        hash: String::new(),
        size: 1,
      },
    }
  }

  fn set(to: &str, version: &str, filter: &str) -> Vec<Record> {
    ["model", "lex", "vocab"]
      .iter()
      .map(|kind| record(to, kind, version, filter))
      .collect()
  }

  #[test]
  fn picks_the_newest_released_format_the_engine_reads() {
    let mut records = set("de", "1.0", "");
    records.extend(set("de", "2.1", ""));
    records.extend(set("de", "2.2a1", ""));
    records.extend(set("de", "3.0", ""));
    let files = files_for(&records, "en", "de").expect("files");
    assert_eq!(files.len(), 3);
    assert!(files.iter().all(|f| f.version == "2.1"));
  }

  #[test]
  fn falls_back_to_a_preview_and_skips_incomplete_sets() {
    let mut records = set("ko", "1.0a1", "env.channel == 'nightly'");
    records.push(record("ko", "model", "2.0", ""));
    records.extend(set("xx", "3.0", ""));
    let files = files_for(&records, "en", "ko").expect("files");
    assert!(files.iter().all(|f| f.version == "1.0a1"));
    assert_eq!(
      pairs_in(&records),
      vec![LanguagePair {
        from: "en".into(),
        to: "ko".into()
      }]
    );
  }

  #[test]
  fn language_codes_cannot_leave_the_folder() {
    let dir = Path::new("/tmp/x");
    assert!(pair_dir(dir, "en", "zh-Hans").is_ok());
    assert!(pair_dir(dir, "en", "../..").is_err());
  }

  /// Real download: `cargo test live_translation_download -- --ignored`.
  #[tokio::test]
  #[ignore]
  async fn live_translation_download() {
    let dir = std::env::temp_dir()
      .join("social-downloader-live")
      .join("translate");
    let cancel = AtomicBool::new(false);
    for (from, to) in [("en", "de"), ("de", "en")] {
      let kinds = download(&dir, from, to, &cancel, |_| {})
        .await
        .expect("download");
      assert!(kinds.contains(&"model".to_string()), "{kinds:?}");
    }
    assert!(pairs_in(&records(&dir).await.expect("records")).len() > 80);
  }
}
