"""Resolve links out of docs/ against the public repository during site builds."""
import re
import subprocess
from pathlib import Path
from urllib.parse import quote

ROOT = Path(__file__).resolve().parents[2]
TRACKED = set(subprocess.check_output(
    ["git", "ls-files", "-z"], cwd=ROOT, text=True
).split("\0"))


def on_page_markdown(markdown, page, config, **kwargs):
    docs = Path(config.docs_dir).resolve()
    base = (docs / page.file.src_uri).parent

    def resolve(match):
        path = (base / match[1]).resolve()
        if not path.is_relative_to(ROOT):
            return match[0]
        relative = path.relative_to(ROOT).as_posix()
        if path.is_relative_to(docs) and (
            not path.is_dir() or (path / "index.md").exists() or (path / "README.md").exists()
        ):
            return match[0]
        if relative in TRACKED:
            kind = "blob"
        elif path.is_dir() and any(p.startswith(relative + "/") for p in TRACKED):
            kind = "tree"
        else:
            return match[0]
        return f"https://github.com/w1ne/labwired-core/{kind}/main/{quote(relative)}"

    return re.sub(r"(?:(?<=\]\()|(?<=\]: ))(\.\./[^#?\s)]+)", resolve, markdown)
