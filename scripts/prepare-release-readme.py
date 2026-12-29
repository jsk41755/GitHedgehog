#!/usr/bin/env python3
"""Prepare a self-contained README.md for binary installers and portable archives.

Relative links pointing to files bundled alongside README.md (LICENSE, NOTICE,
PRIVACY.md, THIRD-PARTY-LICENSES.txt) are kept local; all other repository-relative
links and image paths are rewritten to tag-pinned GitHub URLs so distributed
packages never contain broken relative links.
"""

from __future__ import annotations

import argparse
import pathlib
import re
import sys

IMAGE_EXTS = {".png", ".jpg", ".jpeg", ".gif", ".svg", ".webp", ".ico"}
DEFAULT_BUNDLED = {"LICENSE", "NOTICE", "PRIVACY.md", "THIRD-PARTY-LICENSES.txt"}

# Matches Markdown `[text](target)` and HTML `src="target"` / `href="target"`.
LINK_RE = re.compile(
    r'(\[[^\]]*\]\()([^)\s]+)(\))|((?:src|href)=")([^"]+)(")'
)


def is_external_or_anchor(url: str) -> bool:
    return url.startswith(("http://", "https://", "mailto:", "#"))


def normalize_rel(url: str) -> str:
    clean = url.split("#", 1)[0].split("?", 1)[0]
    while clean.startswith("./"):
        clean = clean[2:]
    return clean


def rewrite_readme(
    text: str,
    repo: str,
    tag: str,
    bundled: set[str],
) -> str:
    def replace(match: re.Match[str]) -> str:
        if match.group(1) is not None:
            prefix, target, suffix = match.group(1), match.group(2), match.group(3)
        else:
            prefix, target, suffix = match.group(4), match.group(5), match.group(6)

        if is_external_or_anchor(target):
            return match.group(0)

        rel = normalize_rel(target)
        if rel in bundled:
            return match.group(0)

        suffix_frag = ""
        if "#" in target:
            suffix_frag = "#" + target.split("#", 1)[1]

        ext = pathlib.Path(rel).suffix.lower()
        if ext in IMAGE_EXTS:
            rewritten = f"https://raw.githubusercontent.com/{repo}/{tag}/{rel}{suffix_frag}"
        else:
            rewritten = f"https://github.com/{repo}/blob/{tag}/{rel}{suffix_frag}"
        return f"{prefix}{rewritten}{suffix}"

    return LINK_RE.sub(replace, text)


def verify_packaged_readme(readme_path: pathlib.Path, package_dir: pathlib.Path) -> list[str]:
    text = readme_path.read_text(encoding="utf-8")
    broken: list[str] = []
    for match in LINK_RE.finditer(text):
        target = match.group(2) if match.group(1) is not None else match.group(5)
        if is_external_or_anchor(target):
            continue
        rel = normalize_rel(target)
        if not (package_dir / rel).is_file():
            broken.append(target)
    return broken


def main() -> int:
    parser = argparse.ArgumentParser(description="Prepare or verify packaged README.md links")
    parser.add_argument("--input", default="README.md", help="Source README.md path")
    parser.add_argument("--output", default="dist/README.md", help="Output packaged README.md path")
    parser.add_argument("--repo", default="jsk41755/GitHedgehog", help="GitHub owner/repo")
    parser.add_argument("--tag", default="main", help="Git tag or ref for rewritten GitHub URLs")
    parser.add_argument(
        "--bundled-file",
        action="append",
        default=[],
        help="Additional relative filename kept local in the package",
    )
    parser.add_argument(
        "--verify-dir",
        default=None,
        help="If set, verify that every relative link in <verify-dir>/README.md exists in <verify-dir>",
    )
    args = parser.parse_args()

    if args.verify_dir:
        pkg_dir = pathlib.Path(args.verify_dir)
        readme = pkg_dir / "README.md"
        if not readme.is_file():
            print(f"Error: missing packaged README at {readme}", file=sys.stderr)
            return 1
        broken = verify_packaged_readme(readme, pkg_dir)
        if broken:
            print(
                f"Error: packaged {readme} contains broken relative link(s): {', '.join(broken)}",
                file=sys.stderr,
            )
            return 1
        print(f"Verified {readme}: 0 broken relative links")
        return 0

    bundled = set(DEFAULT_BUNDLED)
    bundled.update(args.bundled_file)
    src = pathlib.Path(args.input).read_text(encoding="utf-8")
    rewritten = rewrite_readme(src, args.repo, args.tag, bundled)
    out = pathlib.Path(args.output)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(rewritten, encoding="utf-8", newline="\n")
    print(f"Prepared packaged README at {out} (tag={args.tag})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
