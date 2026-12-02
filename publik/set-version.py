#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Sets the app's version where Social Downloader keeps it.

    python3 -I publik/set-version.py <from> <to>

Used by release.sh (a publik-only version such as 1.0.2+publik.1 on
fjenn/social-downloader's 1.0.2) and by sync.sh (back to fjenn/social-downloader's
version before merging a new release of it). Run from the repository root.
"""
import re
import sys


def swap(path: str, pattern: str, before: str, after: str) -> None:
    with open(path, encoding="utf-8") as f:
        text = f.read()
    new, n = re.subn(pattern.format(re.escape(before)), lambda m: m.group(0).replace(before, after), text, count=1)
    if n != 1:
        sys.exit(f"set-version: {path} has no version {before!r}")
    with open(path, "w", encoding="utf-8") as f:
        f.write(new)


def main() -> None:
    old, new = sys.argv[1], sys.argv[2]
    swap("src-tauri/tauri.conf.json", r'"version": "{}"', old, new)
    swap("src-tauri/Cargo.toml", r'(?m)^version = "{}"', old, new)
    swap("src-tauri/Cargo.lock", r'name = "social-downloader"\nversion = "{}"', old, new)
    swap("package.json", r'"version": "{}"', old, new)
    swap("package-lock.json", r'"name": "social-downloader",\n  "version": "{}"', old, new)
    swap("package-lock.json", r'"": \{{\n      "name": "social-downloader",\n      "version": "{}"', old, new)


if __name__ == "__main__":
    main()
