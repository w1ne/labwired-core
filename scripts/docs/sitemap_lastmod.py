"""Publish a search-focused docs sitemap without losing engineering evidence.

MkDocs assigns the build day to *every* page. That is not a content revision;
we replace it only with the most recent committed change to the source file.

The Renode attempt-history tree is public, linkable engineering provenance, not
1,000 separate user-facing guides. It remains served and indexable through
normal links, but is omitted from the discovery sitemap. The public Renode
scoreboard, supported boards, tutorials and all other docs stay in the sitemap.
"""

import os
from pathlib import Path
import subprocess
import tempfile
from urllib.parse import unquote, urlsplit
import xml.etree.ElementTree as ET

SITEMAP_NS = 'http://www.sitemaps.org/schemas/sitemap/0.9'
Q_URL = f'{{{SITEMAP_NS}}}url'
Q_LOC = f'{{{SITEMAP_NS}}}loc'
Q_LASTMOD = f'{{{SITEMAP_NS}}}lastmod'
ARCHIVED_ATTEMPTS = 'coverage/renode-onboarding/attempt-history/'
ET.register_namespace('', SITEMAP_NS)


def _git_source_dates(repo_root: Path, docs_prefix: str) -> dict[str, str]:
    """One git history query, newest commit wins; never use deployment time."""
    run = subprocess.run(
        ['git', '-C', str(repo_root), 'log', '--name-only',
         '--format=REVISION_DATE:%cs', '--', docs_prefix],
        text=True, capture_output=True, check=True,
    )
    dates: dict[str, str] = {}
    current_date = None
    for entry in run.stdout.splitlines():
        if entry.startswith('REVISION_DATE:'):
            current_date = entry.removeprefix('REVISION_DATE:')
        elif current_date and entry.startswith(docs_prefix + '/'):
            dates.setdefault(entry, current_date)
    return dates


def _source_for_url(url: str, site_url: str, docs_dir: Path, prefix: str) -> str | None:
    page = urlsplit(url)
    site = urlsplit(site_url)
    if page.scheme != site.scheme or page.netloc != site.netloc:
        return None
    root = site.path.rstrip('/')
    if root and not page.path.startswith(root + '/') and page.path != root:
        return None
    slug = unquote(page.path[len(root):]).strip('/')
    if not slug or slug.endswith('/'):
        candidates = [slug + '/index.md']
    elif slug.endswith('.html'):
        candidates = [slug[:-5] + '.md', slug[:-5] + '/index.md']
    else:
        candidates = [slug + '.md', slug + '/index.md']
    for name in candidates:
        file = (docs_dir / name.lstrip('/')).resolve()
        if file.is_relative_to(docs_dir.resolve()) and file.is_file():
            return f'{prefix}/{name.lstrip("/")}'
    return None


def _rewrite_sitemap(sitemap: Path, *, site_url: str,
                     docs_dir: Path | None, revision_dates: dict[str, str]) -> tuple[int, int, int]:
    root = ET.parse(sitemap).getroot()
    if root.tag != f'{{{SITEMAP_NS}}}urlset':
        raise ValueError(f'Unexpected sitemap root: {root.tag}')
    count_kept = count_archived = count_dated = 0
    docs_prefix = docs_dir.name if docs_dir else 'docs'
    for entry in list(root.findall(Q_URL)):
        location = entry.findtext(Q_LOC)
        if not location:
            raise ValueError('Sitemap URL is missing loc')
        parsed = urlsplit(location)
        site = urlsplit(site_url)
        relative = unquote(parsed.path[len(site.path.rstrip('/')):]).lstrip('/')
        if parsed.netloc == site.netloc and relative.startswith(ARCHIVED_ATTEMPTS):
            root.remove(entry)
            count_archived += 1
            continue
        count_kept += 1
        # Ignore MkDocs's fabricated build-time timestamp. Only use the date
        # of a committed source file that produced this exact URL.
        for lastmod in entry.findall(Q_LASTMOD):
            entry.remove(lastmod)
        if docs_dir:
            source = _source_for_url(location, site_url, docs_dir, docs_prefix)
            date = revision_dates.get(source) if source else None
            if date:
                ET.SubElement(entry, Q_LASTMOD).text = date
                count_dated += 1
    fd, temp_path = tempfile.mkstemp(prefix='.sitemap-', suffix='.xml', dir=sitemap.parent)
    try:
        with os.fdopen(fd, 'wb') as output:
            ET.ElementTree(root).write(output, encoding='utf-8', xml_declaration=True)
            output.flush()
            os.fsync(output.fileno())
        os.replace(temp_path, sitemap)
    finally:
        Path(temp_path).unlink(missing_ok=True)
    return count_kept, count_archived, count_dated


def on_post_build(config, **kwargs):
    """Preserve page availability and avoid indexing noisy historical runs."""
    sitemap = Path(config['site_dir']) / 'sitemap.xml'
    docs_dir_raw = config.get('docs_dir')
    config_path = config.get('config_file_path')
    docs_dir = Path(docs_dir_raw).resolve() if docs_dir_raw and config_path else None
    revision_dates: dict[str, str] = {}
    if docs_dir and config_path:
        repo_root = Path(config_path).resolve().parent
        try:
            prefix = docs_dir.relative_to(repo_root).as_posix()
            revision_dates = _git_source_dates(repo_root, prefix)
        except (ValueError, FileNotFoundError, subprocess.CalledProcessError) as error:
            # Missing history must never turn into fake build-day lastmod.
            print(f'Docs sitemap: no verified source revisions ({error})')
            docs_dir = None
    kept, archived, dated = _rewrite_sitemap(
        sitemap, site_url=config.get('site_url', 'https://docs.labwired.com/'),
        docs_dir=docs_dir, revision_dates=revision_dates,
    )
    print(f'Docs sitemap: {kept} user-facing URLs, {archived} historical attempts omitted, {dated} verified source dates')
