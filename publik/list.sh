#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Lists Social Downloader on publik from this repository (once) and commits
# publik's app token to src-tauri/publik-app-token.txt, following publik's
# guides (publikhq.com/skills/setup.md, publish.md and api.md).
#
#   publik/list.sh               list it, then get the app token
#   publik/list.sh --token-only  only the app token (the listing exists)
#
# One browser approval (publik's device flow). publik's 429 "rate_limited" is
# a weekly limit: never run this again just to retry it.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
REPO="fjenn/social-downloader-publik"
API="https://publikhq.com"
SLUG="social-downloader"
TOKEN_FILE="src-tauri/publik-app-token.txt"
die() { echo "list.sh: $*" >&2; exit 1; }
say() { echo "== $*"; }
TMP="$(mktemp -d)"; chmod 700 "$TMP"; trap 'rm -rf "$TMP"' EXIT
field() { python3 -Ic 'import json,sys
try: j=json.load(open(sys.argv[1]))
except Exception: j={}
v=j
for k in sys.argv[2].split("."):
    v=v.get(k) if isinstance(v,dict) else None
print("" if v is None else (json.dumps(v) if isinstance(v,(dict,list)) else v))' "$1" "$2"; }
post() { # url out body-or-@file [header-file]
  local args=(-sS -o "$2" -w '%{http_code}' -X POST -H 'Content-Type: application/json' --data-binary "$3")
  [[ -n "${4:-}" ]] && args+=(-H "@$4")
  curl "${args[@]}" "$1" || echo 000
}

[[ -z "$(git status --porcelain --untracked-files=no)" ]] || die "uncommitted changes"
TOKEN_ONLY=0; [[ "${1:-}" == --token-only ]] && TOKEN_ONLY=1

if [[ $TOKEN_ONLY == 0 ]]; then
say "publik: derive the listing from ${REPO}"
code="$(post "${API}/api/submit/derive" "${TMP}/derive.json" "{\"repo\":\"${REPO}\"}")"
[[ "$(field "${TMP}/derive.json" error)" != repo_already_listed ]] || die "already listed as $(field "${TMP}/derive.json" slug)"
[[ "$code" == 200 && -n "$(field "${TMP}/derive.json" manifest)" ]] || { cat "${TMP}/derive.json" >&2; die "publik could not derive the listing (HTTP ${code})"; }
python3 -I - "${TMP}/derive.json" "${TMP}/manifest.json" "$SLUG" <<'PY'
import json, sys
derived, out, slug = sys.argv[1:]
m = json.load(open(derived))["manifest"]
m["slug"] = slug
m["name"] = "Social Downloader"
m["summary"] = "Save videos from YouTube, TikTok, Instagram, X and more. Free, no ads."
m["alternativeTo"] = "4K Video Downloader"
m["platforms"] = {"macos": True, "windows": True, "linux": True}
m["declaredMacSignature"] = "notarized"
if isinstance(m.get("publikApi"), dict):
    m["publikApi"]["enabled"] = False
m["about"] = (
    "Social Downloader saves videos from the web to your computer. Paste a link and you get the file, "
    "in the best quality the site offers, as MP4 whenever possible. It is free and has no ads.\n\n"
    "## What you can do\n"
    "- Save videos from YouTube (also Shorts), TikTok, Instagram, X, Facebook, LinkedIn, Vimeo and many more sites\n"
    "- Get the best quality automatically, or only the audio with one switch\n"
    "- Save whole playlists in one go\n"
    "- Keep a list of everything you downloaded, and open each file from it\n\n"
    "## How to set it up\n"
    "1. Press Download on this page and install the app for your computer (Mac, Windows or Linux).\n"
    "2. Open Social Downloader.\n"
    "3. Click Sign in with publik and sign in. The app opens.\n"
    "4. Paste a link and press Download."
)
json.dump(m, open(out, "w"), indent=2)
print(json.dumps({k: m.get(k) for k in ("slug", "name", "summary", "category", "alternativeTo", "license", "platforms", "artifacts", "publikApi")}, indent=2))
PY
fi

say "publik: sign in (approve in your browser)"
code="$(post "${API}/api/v1/device/code" "${TMP}/code.json" '{"client_name":"Social Downloader publik listing"}')"
[[ "$code" == 200 ]] || { cat "${TMP}/code.json" >&2; die "publik sign-in did not start (HTTP ${code})"; }
DEVICE_CODE="$(field "${TMP}/code.json" device_code)"; USER_CODE="$(field "${TMP}/code.json" user_code)"
VERIFY_URL="$(field "${TMP}/code.json" verification_uri_complete)"
[[ -n "$DEVICE_CODE" && "$VERIFY_URL" == https://publikhq.com/* ]] || die "unexpected sign-in answer"
echo "   Open ${VERIFY_URL}, check that it shows the code ${USER_CODE}, then click Approve."
[[ -n "${PUBLIK_NO_OPEN:-}" ]] || open "$VERIFY_URL" 2>/dev/null || true
ACCESS=""; interval=5
for _ in $(seq 1 180); do
  sleep "$interval"
  post "${API}/api/v1/device/token" "${TMP}/token.json" "{\"device_code\":\"${DEVICE_CODE}\"}" >/dev/null
  ACCESS="$(field "${TMP}/token.json" access_token)"; [[ -n "$ACCESS" ]] && break
  case "$(field "${TMP}/token.json" error)" in
    authorization_pending|temporarily_unavailable|'') ;;
    slow_down) interval=$((interval + 5)) ;;
    *) die "publik sign-in: $(field "${TMP}/token.json" error)" ;;
  esac
done
[[ -n "$ACCESS" ]] || die "no approval after 15 minutes"
( umask 077; printf 'Authorization: Bearer %s\n' "$ACCESS" > "${TMP}/auth.hdr" ); unset ACCESS
echo "approved"

if [[ $TOKEN_ONLY == 0 ]]; then
say "publik: submit the listing"
python3 -Ic 'import json,sys; print(json.dumps({"confirm": True, "manifest": json.load(open(sys.argv[1]))}))' "${TMP}/manifest.json" > "${TMP}/submit.json"
code="$(post "${API}/api/submit" "${TMP}/submitted.json" "@${TMP}/submit.json" "${TMP}/auth.hdr")"
case "$code" in
  200) echo "listed: $(field "${TMP}/submitted.json" slug), $(field "${TMP}/submitted.json" status), $(field "${TMP}/submitted.json" url)"
       [[ "$(field "${TMP}/submitted.json" slug)" == "$SLUG" ]] || die "publik listed it as $(field "${TMP}/submitted.json" slug)" ;;
  409) echo "already listed: $(field "${TMP}/submitted.json" slug)" ;;
  *) cat "${TMP}/submitted.json" >&2; echo >&2; die "publik did not accept the listing (HTTP ${code})" ;;
esac
fi

say "publik: the app token for ${SLUG} (one try: publik's limit is weekly)"
code="$(post "${API}/api/v1/apps/${SLUG}/token" "${TMP}/apptoken.json" '{}' "${TMP}/auth.hdr")"
TOKEN="$(sed -n 's/.*"token"[[:space:]]*:[[:space:]]*"\(pat_[^"]*\)".*/\1/p' "${TMP}/apptoken.json" | head -1)"
if [[ "$code" != 2?? || "$TOKEN" != pat_* ]]; then
  url="$(field "${TMP}/apptoken.json" claim_url)"
  [[ "$code" == 403 && "$url" == https://publikhq.com/* ]] && die "claim the listing at ${url} (Your app? Claim it with GitHub), then: publik/list.sh --token-only"
  sed -E 's/pat_[A-Za-z0-9_-]+/pat_…/g' "${TMP}/apptoken.json" >&2; echo >&2
  die "publik did not give an app token (HTTP ${code})"
fi
printf '%s\n' "$TOKEN" > "$TOKEN_FILE"; unset TOKEN
git add "$TOKEN_FILE"
git commit -q -m "publik: the app token for the ${SLUG} listing"
git push -q origin HEAD:main
echo "done: listed as ${SLUG}; app token committed. Next: publik/release.sh v<version>"
