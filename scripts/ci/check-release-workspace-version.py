#!/usr/bin/env python3
"""Check source-version candidates independently of the installed public CLI."""
import re
import subprocess
import sys
import tomllib
from pathlib import Path


def parse_version(text: str) -> tuple[int, int, int]:
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)", text):
        raise ValueError(f"Invalid release version: {text!r}")
    return tuple(map(int, text.split(".")))


def check_workspace(root: Path, published_tag: str) -> str:
    if not published_tag.startswith("v"):
        raise ValueError("Published CLI must use a version tag")
    published = parse_version(published_tag[1:])
    with (root / "Cargo.toml").open("rb") as stream:
        version = tomllib.load(stream)["workspace"]["package"]["version"]
    if parse_version(version) < published:
        raise ValueError(f"Workspace v{version} is older than published {published_tag}")
    if version != published_tag[1:]:
        # A release candidate is not a published CLI. Keep public installs pinned
        # while validating the newer source and its tracked release notes.
        notes = Path("docs/releases") / f"v{version}.md"
        tracked = subprocess.run(
            ["git", "ls-files", "--error-unmatch", "--", str(notes)],
            cwd=root, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            check=False,
        )
        if tracked.returncode:
            raise ValueError(f"Candidate release notes are not tracked: {notes}")
        lines = (root / notes).read_text(encoding="utf-8").splitlines()
        prefix = f"# Release v{version}: "
        if not lines or not lines[0].startswith(prefix) or not lines[0][len(prefix):].strip():
            raise ValueError(f"{notes} must start with '{prefix}<summary>'")
    return version


def main() -> int:
    if len(sys.argv) != 2:
        print("Usage: check-release-workspace-version.py vMAJOR.MINOR.PATCH", file=sys.stderr)
        return 2
    try:
        version = check_workspace(Path.cwd(), sys.argv[1])
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(f"Release workspace version check failed: {error}", file=sys.stderr)
        return 1
    print(f"Workspace v{version} validated against published CLI {sys.argv[1]}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
