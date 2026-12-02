#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Releases the publik edition: puts the tag on main, and GitHub builds the Mac
# (signed, notarized, universal), Windows and Linux apps, runs publik's self
# test on each and publishes the release with its update feed
# (.github/workflows/release.yml).
#
#   publik/release.sh v1.0.3           after fjenn/social-downloader released it
#                                      (and the sync brought it in)
#   publik/release.sh v1.0.2+publik.1  a publik-only version of
#                                      fjenn/social-downloader's v1.0.2 (publik
#                                      reads each version once)
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
TAG="${1:-}"
die() { echo "release.sh: $*" >&2; exit 1; }
[[ "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?(\+publik\.[0-9]+)?$ ]] || die "usage: publik/release.sh v<version>[+publik.N]"
VERSION="${TAG#v}"
[[ "$(git rev-parse --abbrev-ref HEAD)" == main ]] || die "check out main first"
[[ -z "$(git status --porcelain --untracked-files=no)" ]] || die "uncommitted changes"
git fetch -q origin main --tags
[[ "$(git rev-parse HEAD)" == "$(git rev-parse origin/main)" ]] || die "main is not origin/main; pull or push first"
git rev-parse -q --verify "refs/tags/${TAG}" >/dev/null && die "${TAG} exists already"
grep -q '^src-tauri/publik-app-token.txt$' publik/layer-files.txt && [[ "$(head -c4 src-tauri/publik-app-token.txt)" == pat_ ]] \
  || die "no publik app token in src-tauri/publik-app-token.txt (publik/list.sh)"
secrets="$(gh secret list -R fjenn/social-downloader-publik)"
for s in MACOS_CERTIFICATE APPLE_API_KEY PUBLIK_UPDATE_KEY PUBLIK_UPDATE_KEY_PASSWORD; do
  grep -q "^${s}[[:space:]]" <<<"$secrets" || die "secret ${s} is not set (publik/README.md)"
done

HERE="$(python3 -Ic 'import json; print(json.load(open("src-tauri/tauri.conf.json"))["version"])')"
if [[ "$HERE" != "$VERSION" ]]; then
  # Only a publik-only version (+publik.N on the version main is on) is set here.
  BASE="${VERSION%%+*}"
  [[ "$VERSION" == *+publik.* && ( "$HERE" == "$BASE" || "$HERE" == "${BASE}+publik."* ) ]] \
    || die "main is at ${HERE}, not ${VERSION}"
  python3 -I publik/set-version.py "$HERE" "$VERSION"
  git commit -q -am "release: publik edition ${VERSION}"
  git push -q origin HEAD:main
fi
git tag -a "$TAG" -m "Social Downloader ${VERSION} (publik edition)"
git push -q origin "refs/tags/${TAG}"
echo "release.sh: ${TAG} pushed; GitHub builds and checks it: https://github.com/fjenn/social-downloader-publik/actions/workflows/release.yml"
