// SPDX-License-Identifier: AGPL-3.0-or-later
//! publik edition (publik/README.md): the window side of publik's gate.
//!
//! [`spawn`] runs `publik::ensure_signed_in` on its own thread at start-up. While it runs, the
//! app's own screens stay covered: `src/publik/PublikGate.vue` asks [`publik_gate_screen`] for the
//! gate's current screen and sends each button press to [`publik_gate_press`]. The sign-in itself
//! runs in a child window of the main window that shows publik's `embed_url` (publik's
//! `sign_in_window`, https://publikhq.com/sdk/publik.rs.md); no browser opens.

use crate::publik::{self, GateUi, Screen};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use tauri::webview::{NewWindowResponse, PageLoadEvent};
use tauri::{
  AppHandle, Emitter, Manager, State, Url, WebviewUrl, WebviewWindowBuilder, WindowEvent,
};

/// What the cover shows. `screen: None` and `open: true`: the gate is still working (a spinner).
#[derive(Clone, Serialize)]
pub struct GateView {
  open: bool,
  screen: Option<ScreenView>,
}

#[derive(Clone, Serialize)]
pub struct ScreenView {
  id: &'static str,
  title: &'static str,
  body: String,
  note: Option<&'static str>,
  buttons: Vec<(&'static str, &'static str)>,
}

#[derive(Default)]
pub struct GateState {
  view: Mutex<Option<ScreenView>>,
  passed: AtomicBool,
  press: Mutex<Option<mpsc::Sender<String>>>,
}

/// The gate's current screen; `open: false` once the person is signed in.
#[tauri::command]
pub fn publik_gate_screen(state: State<'_, Arc<GateState>>) -> GateView {
  GateView {
    open: !state.passed.load(Ordering::SeqCst),
    screen: state.view.lock().unwrap().clone(),
  }
}

/// A button of the current screen was pressed.
#[tauri::command]
pub fn publik_gate_press(state: State<'_, Arc<GateState>>, id: String) {
  if let Some(tx) = state.press.lock().unwrap().as_ref() {
    let _ = tx.send(id);
  }
}

/// Starts the gate on its own thread (call it in `setup`, after the main window exists).
pub fn spawn(app: &AppHandle) {
  let state = Arc::new(GateState::default());
  app.manage(state.clone());
  let app = app.clone();
  std::thread::spawn(move || {
    let mut ui = TauriGate {
      app: app.clone(),
      state: state.clone(),
    };
    let _ = publik::ensure_signed_in(&mut ui);
    *state.view.lock().unwrap() = None;
    state.passed.store(true, Ordering::SeqCst);
    let _ = app.emit("publik-signed-in", ());
  });
}

struct TauriGate {
  app: AppHandle,
  state: Arc<GateState>,
}

impl GateUi for TauriGate {
  fn show(&mut self, s: &Screen, done: Arc<AtomicBool>) -> Option<&'static str> {
    let (tx, rx) = mpsc::channel();
    *self.state.press.lock().unwrap() = Some(tx);
    *self.state.view.lock().unwrap() = Some(ScreenView {
      id: s.id,
      title: s.title,
      body: s.body.clone(),
      note: s.note,
      buttons: s.buttons.clone(),
    });
    let _ = self.app.emit("publik-gate", ());
    loop {
      if done.load(Ordering::SeqCst) {
        return None;
      }
      if let Ok(id) = rx.recv_timeout(Duration::from_millis(200)) {
        if let Some((action, _)) = s.buttons.iter().find(|(a, _)| *a == id) {
          return Some(action);
        }
      }
    }
  }

  fn open_url(&mut self, _url: &str) {} // the gate uses sign_in; USES_AI is false, so no plan page

  fn sign_in(&mut self) -> Option<Box<dyn FnOnce(&str) -> &'static str + '_>> {
    let app = self.app.clone();
    Some(Box::new(move |embed_url: &str| {
      sign_in_window(&app, embed_url)
    }))
  }
}

/// publik's `sign_in_window`: Sign in with publik in a child window of "main". Blocks until it
/// ends: "done" once /embed/done has loaded, "closed" when the person closes the window.
fn sign_in_window(app: &AppHandle, embed_url: &str) -> &'static str {
  let (Some(main), Ok(url)) = (app.get_webview_window("main"), embed_url.parse::<Url>()) else {
    return "closed";
  };
  let (tx, rx) = mpsc::channel();
  let done = tx.clone();
  let window = WebviewWindowBuilder::new(app, "publik-sign-in", WebviewUrl::External(url))
    .title("Sign in with publik")
    .inner_size(480.0, 720.0)
    .incognito(true) // a data store that keeps nothing
    .on_new_window(|_, _| NewWindowResponse::Deny) // no new window, and never the system browser
    .on_navigation(|url| matches!(url.scheme(), "https" | "http" | "about" | "blob" | "data"))
    .on_page_load(move |window, page| {
      if matches!(page.event(), PageLoadEvent::Finished)
        && page.url().path().starts_with("/embed/done")
      {
        let _ = done.send("done");
        let _ = window.close();
      }
    })
    .parent(&main)
    .and_then(|builder| builder.build());
  let Ok(window) = window else { return "closed" };
  window.on_window_event(move |event| {
    if let WindowEvent::Destroyed = event {
      let _ = tx.send("closed");
    }
  });
  rx.recv().unwrap_or("closed")
}
