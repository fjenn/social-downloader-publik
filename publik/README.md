# The publik edition of Social Downloader

This repository, **fjenn/social-downloader-publik**, is exactly
[fjenn/social-downloader](https://github.com/fjenn/social-downloader) plus a small layer that publik
([publikhq.com](https://publikhq.com)) needs to list the app at publikhq.com/social-downloader. It follows
publik's current guides: [setup.md](https://publikhq.com/skills/setup.md),
[api.md](https://publikhq.com/skills/api.md) and the Rust module
[publik.rs.md](https://publikhq.com/sdk/publik.rs.md).

- **Sign in with publik.** `src-tauri/src/publik.rs` is publik's reference module as published (this
  app's slug and version, `USES_AI = false`, no console windows on Windows). At start-up
  `src-tauri/src/publik_gate.rs` runs its gate on its own thread, and `src/publik/PublikGate.vue`
  covers the whole window with the gate's screen until the person is signed in; there is no way
  past it. The sign-in runs inside the app, in a child window that shows publik's `embed_url`; no
  browser opens.
- **Usage counting.** After sign-in, `app_opened`, then `active_session` every 30 minutes while the
  app runs (`POST /api/v1/telemetry`). `DO_NOT_TRACK=1`, `PUBLIK_TELEMETRY=0` or publik's
  `consent.json` turn it off.
- **publik's release self test.** `PUBLIK_SELF_TEST=1` on a built app prints
  `publik self-test: ok social-downloader <version>` (or why not) and exits. The release workflow
  runs it on the Mac app, the AppImage and the installed Windows app before it publishes.
- **Its own updates.** `src-tauri/tauri.conf.json` points the updater at this repository's releases
  and at this edition's own key (private key and password in `~/.config/social-downloader-publik/` on
  the maintainer's Mac and in the secrets `PUBLIK_UPDATE_KEY`, `PUBLIK_UPDATE_KEY_PASSWORD`), so a
  publik copy only ever updates to the publik edition. Losing that key means installed copies can
  never update.

The app uses no AI, so signed-in people never see a plan screen. `src-tauri/publik-app-token.txt`
is publik's app token, committed as publik's guide says: a `pat_` token only mints capped keys for
this app. Only the desktop apps (Mac, Windows, Linux) are in this edition.

## The layer

Every file that differs from fjenn/social-downloader is listed in `publik/layer-files.txt`. Outside
`publik/` there are only small hooks, each marked "publik edition": the self test at the top of
`run()`, `publik_gate::spawn` in `setup` and the gate's two commands in `src-tauri/src/lib.rs`; the
cover in `src/App.vue`; the update feed and key in `src-tauri/tauri.conf.json`; the self tests,
update feed and published release in `.github/workflows/release.yml`; the README banner and the
AGENTS.md block.

## Keeping the two in step

`publik/sync.sh` (hourly in `.github/workflows/publik-sync.yml`, or by hand) merges
fjenn/social-downloader's `main` into this `main`. It refuses to push when the result differs from
fjenn/social-downloader anywhere outside the layer (version lines excepted), and a conflict stops it
with an issue opened here. When fjenn/social-downloader changes a workflow file, GitHub does not let
the Actions token push it: run `publik/sync.sh` from a clone then. Every other change is made in
fjenn/social-downloader and arrives by the sync.

## Releasing

After fjenn/social-downloader releases vX (and the sync brought it in): `publik/release.sh vX`.
GitHub then builds, signs, notarizes, self-tests and publishes the three apps and `latest.json`.
publik reads each version once, so a fix only this edition needs ships as `vX+publik.N`
(`publik/release.sh v1.0.2+publik.1`): `publik/set-version.py` commits that version on `main`, and
`sync.sh` hands it back when fjenn/social-downloader releases its next version. publik picks up a new
release within a day (or at once: dashboard, "Check GitHub for a new release now").

Secrets (`scripts/set-ci-secrets.sh fjenn/social-downloader-publik` sets the Mac ones):
`MACOS_CERTIFICATE`, `MACOS_CERTIFICATE_PASSWORD`, `APPLE_API_KEY`, `APPLE_API_KEY_ID`,
`APPLE_API_ISSUER_ID`, plus `PUBLIK_UPDATE_KEY` and `PUBLIK_UPDATE_KEY_PASSWORD`.

`publik/list.sh` listed the app and got its token, once.
