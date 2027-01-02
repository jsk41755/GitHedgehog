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
import re
import subprocess
import sys
from collections import OrderedDict

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent

MIT_LICENSE_BODY = """\
Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE."""

ZLIB_LICENSE_BODY = """\
This software is provided 'as-is', without any express or implied
warranty. In no event will the authors be held liable for any damages
arising from the use of this software.

Permission is granted to anyone to use this software for any purpose,
including commercial applications, and to alter it and redistribute it
freely, subject to the following restrictions:

1. The origin of this software must not be misrepresented; you must not
   claim that you wrote the original software. If you use this software
   in a product, an acknowledgment in the product documentation would be
   appreciated but is not required.
2. Altered source versions must be plainly marked as such, and must not be
   misrepresented as being the original software.
3. This notice may not be removed or altered from any source distribution."""

COPYRIGHT_LINE_RE = re.compile(
    r"^(?:[/*#!\s]*)(Copyright\s+(?:\(c\)|©)?\s*[0-9]{4}.+)$",
    re.IGNORECASE,
)

NOTICE_PREFIXES = (
    "license",
    "licence",
    "unlicense",
    "copying",
    "notice",
    "patents",
    "thirdpartynotice",
    "third_party_notice",
    "third-party-notice",
    "third_party",
    "third-party",
    "thirdparty",
    "copyright",
    "authors",
    "contributors",
    "credits",
    "legal",
    "acknowledg",
    "disclaimer",
    "eula",
    "trademark",
)

NOTICE_SUFFIXES = (
    "-license",
    "_license",
    ".license",
    "-copying",
    "_copying",
)

NOTICE_EXACT_NAMES = {
    "ftl.txt",
    "gplv2.txt",
}

LICENSE_DIR_NAMES = {
    "licenses",
    "licences",
    ".licenses",
    ".licences",
}

SKIP_EXTENSIONS = (
    ".rs",
    ".c",
    ".cc",
    ".cpp",
    ".h",
    ".hpp",
    ".py",
    ".sh",
    ".bat",
    ".ps1",
    ".js",
    ".ts",
    ".json",
    ".toml",
    ".yaml",
    ".yml",
    ".xml",
    ".html",
    ".css",
    ".png",
    ".svg",
    ".ico",
    ".a",
    ".lib",
    ".dll",
    ".so",
    ".dylib",
    ".o",
    ".obj",
    ".wasm",
    ".ttf",
    ".otf",
    ".woff",
    ".woff2",
)

SKIP_DIR_NAMES = {
    "tests",
    "test",
    "examples",
    "example",
    "benches",
    "bench",
    "html5lib-tests",
    "xml5lib-tests",
    "tools",
}


def is_license_or_notice_file(pkg_dir: pathlib.Path, path: pathlib.Path) -> bool:
    if not path.is_file():
        return False
    rel_parts = [p.lower() for p in path.relative_to(pkg_dir).parts[:-1]]
    if any(part in SKIP_DIR_NAMES for part in rel_parts):
        return False
    low = path.name.lower()
    # Explicitly permit `COPYING.LIB` (LGPL) before applying the `.lib` binary-archive filter.
    if low == "copying.lib":
        return True
    if low.endswith(SKIP_EXTENSIONS):
        return False
    if any(part in LICENSE_DIR_NAMES for part in rel_parts):
        return True
    if low in NOTICE_EXACT_NAMES:
        return True
    stem = path.stem.lower()
    return any(low.startswith(prefix) for prefix in NOTICE_PREFIXES) or any(
        low.endswith(suffix) or stem.endswith(suffix) for suffix in NOTICE_SUFFIXES
    )


def find_crate_license_files(pkg: dict, pkg_dir: pathlib.Path) -> list[pathlib.Path]:
    found: dict[str, pathlib.Path] = {}
    explicit = pkg.get("license_file")
    if explicit:
        explicit_path = (pkg_dir / explicit).resolve()
        try:
            rel = explicit_path.relative_to(pkg_dir.resolve()).as_posix().lower()
        except ValueError:
            rel = explicit_path.as_posix().lower()
        if explicit_path.is_file():
            found[rel] = explicit_path
    for p in pkg_dir.rglob("*"):
        if is_license_or_notice_file(pkg_dir, p):
            rel = p.relative_to(pkg_dir).as_posix().lower()
            found.setdefault(rel, p)
    return [found[k] for k in sorted(found)]


def read_license_text(path: pathlib.Path) -> str:
    """Decode license/notice files cleanly without introducing UTF-8 replacement characters.

    Some upstream notice files (for example `rav1e`'s `PATENTS` file) contain Windows-1252
    smart punctuation (`0x93`/`0x94`) or ISO-8859-1 copyright symbols.
    """
    raw_bytes = path.read_bytes()
    for encoding in ("utf-8-sig", "cp1252", "latin-1"):
        try:
            return raw_bytes.decode(encoding)
        except UnicodeDecodeError:
            continue
    return raw_bytes.decode("utf-8", errors="replace")


def extract_crate_copyright_lines(pkg: dict, pkg_dir: pathlib.Path) -> list[str]:
    """Collect copyright attribution lines from crate headers/README or Cargo metadata."""
    found: list[str] = []
    seen: set[str] = set()
    candidates = [
        pkg_dir / "src" / "lib.rs",
        pkg_dir / "lib.rs",
        pkg_dir / "README.md",
        pkg_dir / "README.txt",
        pkg_dir / "README",
    ]
    for path in candidates:
        if not path.is_file():
            continue
        try:
            text = read_license_text(path)
        except OSError:
            continue
        for line in text.splitlines()[:60]:
            m = COPYRIGHT_LINE_RE.match(line.strip())
            if m:
                notice = m.group(1).strip().rstrip("*/").strip()
                key = notice.lower()
                if notice and key not in seen:
                    seen.add(key)
                    found.append(notice)
    if found:
        return found
    authors = [a.strip() for a in (pkg.get("authors") or []) if isinstance(a, str) and a.strip()]
    if authors:
        return [f"Copyright (c) {', '.join(authors)}"]
    repo = (pkg.get("repository") or pkg.get("homepage") or "").strip()
    if repo:
        return [f"Copyright (c) {pkg['name']} contributors ({repo})"]
    return [f"Copyright (c) {pkg['name']} contributors"]


def parse_spdx_tokens(spdx: str) -> list[str]:
    """Extract unique SPDX license identifiers from a Cargo `license` expression."""
    raw_tokens = re.split(r"\s+(?:OR|AND|WITH)\s+|/|[()]", spdx)
    out: list[str] = []
    for tok in raw_tokens:
        clean = tok.strip()
        if clean and clean not in out:
            out.append(clean)
    return out


def fallback_spdx_texts(
    pkg: dict, pkg_dir: pathlib.Path, apache_canonical_text: str
) -> list[tuple[str, str]]:
    """Build canonical license text + attribution entries when an upstream `.crate` tarball
    omits its LICENSE file (common for Cargo workspace sub-crates).

    Splits conjunctive `AND` clauses separately so a crate declaring e.g. `MIT AND Proprietary`
    never silently passes with only the `MIT` clause covered.
    """
    spdx = (pkg.get("license") or "").strip()
    if not spdx:
        return []
    copyright_lines = extract_crate_copyright_lines(pkg, pkg_dir)
    copyright_block = "\n".join(copyright_lines)
    supported = {
        "Apache-2.0": ("SPDX Apache-2.0", apache_canonical_text),
        "MIT": ("SPDX MIT", f"MIT License\n\n{copyright_block}\n\n{MIT_LICENSE_BODY}"),
        "Zlib": ("SPDX Zlib", f"zlib License\n\n{copyright_block}\n\n{ZLIB_LICENSE_BODY}"),
    }
    conjunctive_clauses = re.split(r"\s+AND\s+", spdx)
    entries: list[tuple[str, str]] = []
    seen_labels: set[str] = set()
    for clause in conjunctive_clauses:
        clause_tokens = parse_spdx_tokens(clause)
        clause_matches = [tok for tok in clause_tokens if tok in supported]
        if not clause_matches:
            return []
        for tok in clause_matches:
            label, text = supported[tok]
            if label not in seen_labels:
                seen_labels.add(label)
                entries.append((label, text))
    return entries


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

    # Load the canonical Apache License 2.0 text from the repository root so crates whose
    # `.crate` tarballs omitted `LICENSE-APACHE` link to the exact full text.
    root_license_path = REPO_ROOT / "LICENSE"
    if not root_license_path.is_file():
        print(f"Error: canonical Apache-2.0 LICENSE not found at {root_license_path}", file=sys.stderr)
        return 1
    apache_canonical_text = read_license_text(root_license_path).strip().replace("\r\n", "\n")

    # Deduplicate byte-for-byte identical license/notice texts while keeping
    # every distinct copyright notice, NOTICE file, and crate attribution intact.
    texts_by_hash: OrderedDict[str, tuple[str, list[str]]] = OrderedDict()
    summary_lines: list[str] = []
    unlinked_crates: list[str] = []

    def add_license_entry(label: str, text: str) -> None:
        normalized = text.strip().replace("\r\n", "\n")
        if not normalized or normalized.startswith("#!"):
            return
        digest = hashlib.sha256(normalized.encode("utf-8")).hexdigest()
        if digest in texts_by_hash:
            if label not in texts_by_hash[digest][1]:
                texts_by_hash[digest][1].append(label)
        else:
            texts_by_hash[digest] = (normalized, [label])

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
            print(
                f"Error: crate source directory missing for {name} {version}: {pkg_dir}",
                file=sys.stderr,
            )
            return 1
        files = find_crate_license_files(pkg, pkg_dir)
        linked_for_crate = 0
        for path in files:
            try:
                raw = read_license_text(path).strip()
            except OSError:
                continue
            if not raw or raw.startswith("#!"):
                continue
            try:
                rel_label = path.relative_to(pkg_dir).as_posix()
            except ValueError:
                rel_label = path.name
            add_license_entry(f"{name} {version} ({rel_label})", raw)
            linked_for_crate += 1

        if linked_for_crate == 0:
            for rel_label, text in fallback_spdx_texts(pkg, pkg_dir, apache_canonical_text):
                add_license_entry(f"{name} {version} ({rel_label})", text)
                linked_for_crate += 1

        if linked_for_crate == 0:
            unlinked_crates.append(f"{name} {version} ({spdx})")

    if unlinked_crates:
        print(
            "Error: the following crates have no packaged license files and no canonical SPDX fallback:\n  - "
            + "\n  - ".join(unlinked_crates),
            file=sys.stderr,
        )
        return 1

    out_path = pathlib.Path(args.output)
    out_path.parent.mkdir(parents=True, exist_ok=True)

    mpl_crates = sorted({pkg["name"] for pkg in packages if "MPL-2.0" in (pkg.get("license") or "")})
    mpl_line = (
        f"Source code for unmodified MPL-2.0 crates ({', '.join(f'`{n}`' for n in mpl_crates)}) used as"
        if mpl_crates
        else "Source code for any unmodified MPL-2.0 crates used as"
    )
    parts: list[str] = [
        "GitHedgehog — Third-Party Open-Source Licenses & Notices",
        "========================================================",
        "",
        "GitHedgehog is licensed under the Apache License, Version 2.0.",
        "This binary distribution incorporates third-party open-source components.",
        mpl_line,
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
