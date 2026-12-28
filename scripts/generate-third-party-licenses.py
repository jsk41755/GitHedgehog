#!/usr/bin/env python3
"""Generate THIRD-PARTY-LICENSES.txt from Cargo metadata for binary releases.

Collects SPDX metadata and all unique LICENSE / COPYING / NOTICE texts from
third-party crates resolved in Cargo.lock so release installers and archives
satisfy Apache-2.0, MIT, BSD, ISC, MPL-2.0, Unicode-3.0, and Zlib attribution
requirements without external build-time tooling.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import subprocess
import sys
from collections import OrderedDict

NOTICE_PREFIXES = (
    "license",
    "licence",
    "copying",
    "notice",
    "thirdpartynotice",
    "third_party_notice",
    "third-party-notice",
    "copyright",
)


def is_license_or_notice_file(path: pathlib.Path) -> bool:
    if not path.is_file():
        return False
    low = path.name.lower()
    if low.endswith((".rs", ".c", ".h", ".py", ".sh", ".json", ".toml", ".png", ".svg")):
        return False
    return any(low.startswith(prefix) for prefix in NOTICE_PREFIXES)


def collect_packages(filter_platform: str | None) -> list[dict]:
    cmd = ["cargo", "metadata", "--locked", "--format-version", "1"]
    if filter_platform:
        cmd.extend(["--filter-platform", filter_platform])
    # Always decode `cargo metadata` as UTF-8 regardless of OS default locale (e.g. cp949/cp1252 on Windows).
    proc = subprocess.run(
        cmd,
        check=True,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="strict",
    )
    meta = json.loads(proc.stdout)
    workspace_ids = set(meta.get("workspace_members", []))
    packages = [
        pkg
        for pkg in meta.get("packages", [])
        if pkg.get("id") not in workspace_ids and pkg.get("source")
    ]
    packages.sort(key=lambda p: (p["name"].lower(), p["version"]))
    return packages


def main() -> int:
    for stream in (sys.stdout, sys.stderr):
        if hasattr(stream, "reconfigure"):
            try:
                stream.reconfigure(encoding="utf-8", errors="replace")
            except OSError:
                pass
    parser = argparse.ArgumentParser(description="Generate THIRD-PARTY-LICENSES.txt")
    parser.add_argument(
        "-o",
        "--output",
        default="dist/THIRD-PARTY-LICENSES.txt",
        help="Output path for the generated license notice bundle",
    )
    parser.add_argument(
        "--filter-platform",
        default=None,
        help="Optional Rust target triple to filter resolved crates",
    )
    args = parser.parse_args()

    packages = collect_packages(args.filter_platform)
    if not packages:
        print("Error: no third-party packages found in cargo metadata", file=sys.stderr)
        return 1

    # Deduplicate byte-for-byte identical license/notice texts while keeping
    # every distinct copyright notice, NOTICE file, and crate attribution intact.
    texts_by_hash: OrderedDict[str, tuple[str, list[str]]] = OrderedDict()
    summary_lines: list[str] = []

    for pkg in packages:
        name = pkg["name"]
        version = pkg["version"]
        spdx = pkg.get("license") or pkg.get("license_file") or "UNKNOWN"
        repo = pkg.get("repository") or pkg.get("homepage") or ""
        entry = f"{name} {version} | {spdx}"
        if repo:
            entry = f"{entry} | {repo}"
        summary_lines.append(entry)

        pkg_dir = pathlib.Path(pkg["manifest_path"]).parent
        if not pkg_dir.is_dir():
            continue
        files = sorted(
            (p for p in pkg_dir.iterdir() if is_license_or_notice_file(p)),
            key=lambda p: p.name.lower(),
        )
        for path in files:
            try:
                raw = path.read_text(encoding="utf-8", errors="replace").strip()
            except OSError:
                continue
            if not raw:
                continue
            normalized = raw.replace("\r\n", "\n")
            digest = hashlib.sha256(normalized.encode("utf-8")).hexdigest()
            label = f"{name} {version} ({path.name})"
            if digest in texts_by_hash:
                texts_by_hash[digest][1].append(label)
            else:
                texts_by_hash[digest] = (normalized, [label])

    out_path = pathlib.Path(args.output)
    out_path.parent.mkdir(parents=True, exist_ok=True)

    parts: list[str] = [
        "GitHedgehog — Third-Party Open-Source Licenses & Notices",
        "========================================================",
        "",
        "GitHedgehog is licensed under the Apache License, Version 2.0.",
        "This binary distribution incorporates third-party open-source components.",
        "Source code for unmodified MPL-2.0 crates (`option-ext`, `dwrote`) used as",
        "part of this Larger Work (MPL-2.0 Section 3.3) is publicly available on",
        "https://crates.io/.",
        "",
        f"Total third-party crates included: {len(packages)}",
        "",
        "------------------------------------------------------------------------",
        "1. COMPONENT INVENTORY",
        "------------------------------------------------------------------------",
        *summary_lines,
        "",
        "------------------------------------------------------------------------",
        "2. FULL LICENSE & NOTICE TEXTS",
        "------------------------------------------------------------------------",
        "",
    ]

    for idx, (text, labels) in enumerate(texts_by_hash.values(), start=1):
        parts.append(f"=== [{idx}] {', '.join(labels)} ===")
        parts.append("")
        parts.append(text)
        parts.append("")
        parts.append("")

    content = "\n".join(parts)
    out_path.write_text(content, encoding="utf-8", newline="\n")
    print(
        f"Generated {out_path} ({len(packages)} crates, {len(texts_by_hash)} unique license/notice texts, {len(content)} bytes)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
