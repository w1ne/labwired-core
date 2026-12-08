"""Descriptor file closure and sha256 for one onboarding system (stdlib only).

The smoke runner records the fingerprint at measurement time and the
scoreboard compares it with the current tree, so both import this module.
"""

from __future__ import annotations

import hashlib
import re
from pathlib import Path

_INCLUDE = re.compile(r'^[ \t]*include:[ \t]*(.*?)[ \t]*(?:#.*)?$', re.M)
_INCLUDE_ITEM = re.compile(r'^\s*-\s*["\']?([^"\'#\n]+?)["\']?\s*(?:#.*)?$')
_CHIP = re.compile(r'^[ \t]*chip:[ \t]*["\']?([^"\'#\n]+)', re.M)
# Declarative peripherals load their register map through `path:`.
_PATH = re.compile(r'^[ \t]*path:[ \t]*["\']?([^"\'#\n]+\.ya?ml)\b', re.M)


def _unquote(value: str) -> str:
    return value.strip().strip("\"'").strip()


def _includes(text: str) -> list[str]:
    """`include:` as a scalar, a flow list or a block list (ChipInclude)."""
    found = []
    lines = text.splitlines()
    for match in _INCLUDE.finditer(text):
        value = match.group(1)
        if value.startswith("["):
            found += [_unquote(v) for v in value.strip("[]").split(",") if _unquote(v)]
        elif value:
            found.append(_unquote(value))
        else:
            line_no = text.count("\n", 0, match.start()) + 1
            for line in lines[line_no:]:
                item = _INCLUDE_ITEM.match(line)
                if not item:
                    break
                found.append(item.group(1).strip())
    return found


def _chip_path(system_path: Path, spec: str, repo_root: Path) -> Path:
    # Mirrors is_builtin_chip_spec (crates/config/src/chip.rs): a bare id is
    # a registry name generated from configs/chips/.
    if not any(c in spec for c in "/\\") and not spec.endswith((".yaml", ".yml", ".json")):
        return repo_root / "configs" / "chips" / f"{spec}.yaml"
    return system_path.parent / spec


def descriptor_files(system: Path, repo_root: Path) -> list[Path]:
    """The system YAML plus every chip, include and peripheral file it loads.

    An unresolvable closure returns [], so no fingerprint is recorded and the
    scoreboard reports `unknown`. A digest that silently skips a referenced
    file would call a descriptor with a deleted or out-of-tree include
    `unchanged`, which is a false coverage claim.
    """
    repo_root = repo_root.resolve()
    seen: list[Path] = []
    missing = False

    def add(path: Path) -> None:
        nonlocal missing
        path = path.resolve()
        if path in seen:
            return
        if not path.is_file() or not path.is_relative_to(repo_root):
            missing = True
            return
        seen.append(path)
        text = path.read_text(encoding="utf-8")
        for rel in _includes(text) + _PATH.findall(text):
            add(path.parent / rel.strip())

    if not system.is_file():
        return []
    add(system)
    chip = _CHIP.search(system.read_text(encoding="utf-8"))
    if not chip:
        return []
    add(_chip_path(system, chip.group(1).strip(), repo_root))
    return [] if missing else sorted(seen, key=str)


def descriptor_fingerprint(system: str | Path | None, repo_root: Path) -> dict | None:
    """sha256 over `descriptor_files`, keyed by repo-relative path."""
    if not system:
        return None
    repo_root = repo_root.resolve()
    system_path = Path(system)
    if not system_path.is_absolute():
        system_path = repo_root / system_path
    try:
        paths = descriptor_files(system_path, repo_root)
        if not paths:
            return None
        digest = hashlib.sha256()
        files = []
        for path in paths:
            key = str(path.relative_to(repo_root)) if path.is_relative_to(repo_root) else str(path)
            digest.update(key.encode("utf-8"))
            digest.update(b"\0")
            digest.update(path.read_bytes())
            digest.update(b"\0")
            files.append(key)
    except (OSError, UnicodeDecodeError):
        return None
    return {"sha256": digest.hexdigest(), "files": files}
