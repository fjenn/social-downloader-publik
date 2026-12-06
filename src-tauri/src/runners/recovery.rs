//! Second chances for a failed yt-dlp run: a newer yt-dlp (sites break, yt-dlp
//! fixes them within hours) and the user's browser sign-in for posts a site
//! only shows to logged-in viewers (age-restricted Instagram reels, ...).
use crate::binaries::binaries_manager::BinariesManager;
use crate::scheduling::dispatcher::active_jobs;
use crate::state::config_models::Config;
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};
use tauri::{AppHandle, Manager};

/// URLs that needed the browser sign-in once; their later runs (the download
/// after the info fetch) use it straight away.
static SIGN_IN_URLS: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

/// Browsers yt-dlp can read a sign-in from.
const BROWSERS: [&str; 9] = [
  "chrome", "safari", "firefox", "edge", "brave", "opera", "vivaldi", "chromium", "whale",
];

/// The configured sign-in browser, if any.
pub fn sign_in_browser(cfg: &Config) -> Option<&str> {
  let browser = cfg.auth.cookie_browser.trim();
  BROWSERS.contains(&browser).then_some(browser)
}

pub fn uses_sign_in(url: &str) -> bool {
  SIGN_IN_URLS.lock().unwrap().contains(url)
}

/// yt-dlp output that means "log in and it works".
pub fn needs_sign_in(output: &str) -> bool {
  const MARKERS: [&str; 9] = [
    "isn't available to everyone",
    "age-restricted",
    "Sign in to confirm your age",
    "login required",
    "Login required",
    "--cookies-from-browser",
    "only available for registered users",
    "redirected to the login page",
    "empty media response",
  ];
  MARKERS.iter().any(|m| output.contains(m))
}

/// What to do after a failed run.
pub enum Recovery {
  /// Retry: a newer yt-dlp was just installed.
  NewEngine,
  /// Retry with the browser sign-in (already recorded for this URL).
  SignIn,
  /// Nothing more to try.
  GiveUp,
}

/// Per-run state, so each remedy is tried once.
#[derive(Default)]
pub struct Attempts {
  engine: bool,
  sign_in: bool,
}

impl Attempts {
  pub async fn next(&mut self, app: &AppHandle, url: &str, output: &str) -> Recovery {
    if !self.sign_in && needs_sign_in(output) && !uses_sign_in(url) {
      self.sign_in = true;
      let cfg = app.state::<crate::SharedConfig>().load();
      if sign_in_browser(&cfg).is_some() {
        SIGN_IN_URLS.lock().unwrap().insert(url.to_string());
        tracing::info!("retrying with browser sign-in");
        return Recovery::SignIn;
      }
    }
    // Only swap yt-dlp when this run is the only job, so no other yt-dlp is
    // using the files being replaced.
    if !self.engine && active_jobs() <= 1 {
      self.engine = true;
      let allowed = app
        .state::<crate::SharedConfig>()
        .load()
        .update
        .update_binaries;
      if allowed && app.state::<BinariesManager>().refresh_ytdlp_now().await {
        return Recovery::NewEngine;
      }
    }
    Recovery::GiveUp
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn instagram_age_gate_needs_sign_in() {
    assert!(needs_sign_in(
      "ERROR: [Instagram] Df8sZenjah-: This content isn't available to everyone: It can't be seen by certain audiences."
    ));
    assert!(!needs_sign_in(
      "ERROR: Unable to download webpage: HTTP Error 404"
    ));
  }

  #[test]
  fn only_known_browsers() {
    let mut cfg = Config::default();
    assert_eq!(sign_in_browser(&cfg), None);
    cfg.auth.cookie_browser = "chrome".into();
    assert_eq!(sign_in_browser(&cfg), Some("chrome"));
    cfg.auth.cookie_browser = "--exec rm".into();
    assert_eq!(sign_in_browser(&cfg), None);
  }
}
