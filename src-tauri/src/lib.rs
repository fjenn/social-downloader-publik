mod binaries;
mod commands;
mod i18n;
#[cfg(test)]
mod live_tests;
mod logging;
mod menu;
mod models;
mod parsers;
mod paths;
mod runners;
mod scheduling;
mod snapchat;
mod state;
mod transcript;
mod tray;
mod tumblr;
mod updater;
// publik edition: Sign in with publik and usage counting (publik/README.md)
#[rustfmt::skip]
mod publik;
mod publik_gate;
mod window;

use crate::binaries::binaries_manager::BinariesManager;
use crate::commands::*;
use crate::i18n::I18nManager;
use crate::logging::LogStoreState;
use crate::menu::setup_menu;
use crate::paths::PathsManager;
use crate::scheduling::concurrency::DynamicSemaphore;
use crate::scheduling::download_pipeline::{setup_download_dispatcher, DownloadSender};
use crate::scheduling::fetch_pipeline::{setup_fetch_dispatcher, FetchSender};
use crate::state::config::ConfigHandle;
use crate::state::preferences::PreferencesHandle;
use crate::tray::{create_tray, TrayState};
use crate::window::{restore_main_window, setup_close_behaviour, track_main_window};
use std::sync::{Arc, Mutex as StdMutex};
use tauri::{AppHandle, Manager};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::{fmt, prelude::*};

pub(crate) type SharedConfig = Arc<ConfigHandle>;
type SharedPreferences = Arc<PreferencesHandle>;

#[derive(Clone)]
pub struct DownloadLimiter(pub Arc<DynamicSemaphore>);

#[derive(Clone)]
pub struct FetchLimiter(pub Arc<DynamicSemaphore>);

/// # Panics
///
/// Will panic if an error occurs during tauri setup.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
  // publik edition: publik's release self test (PUBLIK_SELF_TEST=1) prints one line and exits
  if std::env::var_os("PUBLIK_SELF_TEST").is_some() {
    println!("{}", publik::self_test());
    std::process::exit(0);
  }
  if transcript::local::self_test_from_env() {
    return;
  }
  updater::wait_for_previous_instance();

  let app = tauri::Builder::default()
    .plugin(tauri_plugin_updater::Builder::new().build())
    .plugin(tauri_plugin_notification::init())
    .plugin(tauri_plugin_autostart::Builder::new().build())
    .plugin(tauri_plugin_store::Builder::new().build())
    .plugin(tauri_plugin_dialog::init())
    .plugin(tauri_plugin_clipboard_manager::init())
    .plugin(tauri_plugin_shell::init())
    .plugin(tauri_plugin_opener::init())
    .plugin(tauri_plugin_global_shortcut::Builder::new().build())
    .plugin(tauri_plugin_autostart::init(
      MacosLauncher::LaunchAgent,
      Some(vec!["--auto-start"]),
    ))
    .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
      reopen_window(app)
    }))
    .setup(|app| {
      let handle = app.handle();

      init_tracing();

      // setup runtime mode detection / path management
      let path_handle = PathsManager::new(handle);
      handle.manage(path_handle.clone());

      // setup config management
      let config_handle = ConfigHandle::init(handle)?;
      let shared_config = Arc::new(config_handle);
      handle.manage::<SharedConfig>(shared_config);

      let preferences_handle = PreferencesHandle::init(handle)?;
      let shared_preferences = Arc::new(preferences_handle);
      handle.manage::<SharedPreferences>(shared_preferences);

      create_main_window(handle, &path_handle)?;
      publik_gate::spawn(handle); // publik edition: Sign in with publik before the app

      // setup i18n management
      handle.manage(I18nManager::new(handle));

      // setup window management
      restore_main_window(handle);
      track_main_window(handle);
      setup_close_behaviour(handle);

      // setup tray
      handle.manage(TrayState {
        tray: StdMutex::new(None),
      });
      create_tray(handle);

      // setup autostart
      init_autostart(handle);

      // manage log store
      handle.manage(LogStoreState::new());

      // setup dispatchers
      let cfg_snapshot = handle.state::<SharedConfig>().load();
      let max_concurrency = cfg_snapshot.performance.max_concurrency;
      let download_limiter = Arc::new(DynamicSemaphore::new(max_concurrency));
      let fetch_limiter = Arc::new(DynamicSemaphore::new(max_concurrency));
      handle.manage(DownloadLimiter(download_limiter.clone()));
      handle.manage(FetchLimiter(fetch_limiter.clone()));

      let fetch_dispatcher = setup_fetch_dispatcher(handle, fetch_limiter);
      handle.manage(FetchSender(fetch_dispatcher.sender()));
      let download_dispatcher = setup_download_dispatcher(handle, download_limiter);
      handle.manage(DownloadSender(download_dispatcher.sender()));

      // setup binaries
      handle.manage(BinariesManager::new(handle));
      sync_binaries_on_startup(handle);

      // configure app menu
      setup_menu(handle);

      // register shortcuts
      register_shortcuts(handle);

      // silent self-updater (release builds only)
      updater::start(handle);

      Ok(())
    })
    .invoke_handler(tauri::generate_handler![
      app_ready,
      media_size,
      media_info,
      media_playlist_expand,
      media_download,
      group_cancel,
      logging_subscribe,
      logging_unsubscribe,
      config_get,
      config_reset,
      config_set,
      preferences_get,
      preferences_reset,
      preferences_set,
      binaries_check,
      binaries_ensure,
      updater::updater_take_notice,
      stronghold_init,
      stronghold_status,
      stronghold_keys,
      stronghold_get,
      stronghold_set,
      get_platform,
      path_exists,
      notify,
      transcript::transcript_captions,
      transcript::transcript_local,
      transcript::transcript_cancel,
      transcript::transcript_save,
      transcript::translate::translation_languages,
      transcript::translate::translation_model,
      transcript::translate::translation_file,
      publik_gate::publik_gate_screen, // publik edition
      publik_gate::publik_gate_press,  // publik edition
    ])
    .build(tauri::generate_context!())
    .expect("error while running tauri application");

  app.run(|_app_handle, _event| {
    if let tauri::RunEvent::Exit = _event {
      updater::install_on_exit(_app_handle);
    }
    #[cfg(target_os = "macos")]
    {
      if let tauri::RunEvent::Reopen {
        has_visible_windows,
        ..
      } = _event
      {
        if !has_visible_windows {
          reopen_window(_app_handle);
        }
      }
    }
  });
}

fn create_main_window(app: &AppHandle, paths: &PathsManager) -> tauri::Result<()> {
  let window_config = app
    .config()
    .app
    .windows
    .first()
    .expect("missing main window config");

  #[cfg(not(windows))]
  let _ = paths;

  let builder = tauri::WebviewWindowBuilder::from_config(app, window_config)?;

  #[cfg(windows)]
  let builder = if paths.is_portable_app() {
    builder.data_directory(paths.app_dir().join("webview"))
  } else {
    builder
  };

  builder.build()?;

  Ok(())
}

pub fn init_tracing() {
  let fmt_layer = fmt::layer().with_filter(
    Targets::new()
      .with_target(
        "tao::platform_impl::platform::event_loop::runner",
        LevelFilter::OFF,
      )
      .with_target("h2", LevelFilter::OFF)
      .with_target("hyper_util", LevelFilter::OFF)
      .with_default(tracing_levels()),
  );

  tracing_subscriber::registry().with(fmt_layer).init();
}

/// Installs yt-dlp, ffmpeg, ffprobe and deno on first run (and updates them
/// when "update binaries" is on) without waiting for the frontend to ask.
fn sync_binaries_on_startup(app: &AppHandle) {
  let allow_updates = app.state::<SharedConfig>().load().update.update_binaries;
  let app = app.clone();
  tauri::async_runtime::spawn(async move {
    let manager = app.state::<BinariesManager>();
    match manager.sync_on_startup(allow_updates).await {
      Ok(tools) if tools.is_empty() => tracing::info!("binaries up to date"),
      Ok(tools) => tracing::info!("installed binaries on startup: {tools:?}"),
      Err(err) => tracing::warn!("startup binaries sync failed: {err}"),
    }
    // Keep checking while the app stays open, so a long-running app picks up
    // a new yt-dlp too. Only swaps binaries when no fetch or download runs.
    loop {
      tokio::time::sleep(BINARIES_RECHECK).await;
      while crate::scheduling::dispatcher::active_jobs() > 0 || manager.is_installing() {
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
      }
      let allow_updates = app.state::<SharedConfig>().load().update.update_binaries;
      if !allow_updates {
        continue;
      }
      match manager.sync_on_startup(true).await {
        Ok(tools) if !tools.is_empty() => tracing::info!("updated binaries: {tools:?}"),
        Ok(_) => {}
        Err(err) => tracing::warn!("periodic binaries sync failed: {err}"),
      }
    }
  });
}

/// How often a running app re-checks for newer yt-dlp and friends.
const BINARIES_RECHECK: std::time::Duration = std::time::Duration::from_secs(60 * 60);

pub fn init_autostart(app: &AppHandle) {
  let cfg_handle = app.state::<SharedConfig>();
  let cfg = cfg_handle.load();
  let autostart_manager = app.autolaunch();
  let is_enabled = autostart_manager.is_enabled().unwrap_or(false);

  if cfg.system.auto_start_enabled && !is_enabled {
    let _ = autostart_manager.enable();
  } else if !cfg.system.auto_start_enabled && is_enabled {
    let _ = autostart_manager.disable();
  }
}

pub fn reopen_window(app: &AppHandle) {
  let Some(window) = app.get_webview_window("main") else {
    return;
  };
  let _ = window.show();
  let _ = window.set_focus();
}

#[cfg(debug_assertions)]
const fn tracing_levels() -> LevelFilter {
  LevelFilter::DEBUG
}

#[cfg(not(debug_assertions))]
fn tracing_levels() -> LevelFilter {
  LevelFilter::INFO
}
