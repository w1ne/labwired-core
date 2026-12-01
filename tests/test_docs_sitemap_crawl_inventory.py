"""Sitemap should prefer user-facing docs over one-off CI run archives."""

import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest
import xml.etree.ElementTree as ET

from scripts.docs.sitemap_lastmod import _git_source_dates, _rewrite_sitemap


SITEMAP = '''<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
  <url><loc>https://docs.labwired.com/agent/mcp/</loc><lastmod>2026-12-01</lastmod></url>
  <url><loc>https://docs.labwired.com/coverage/renode-onboarding-scoreboard/</loc><lastmod>2026-12-01</lastmod></url>
  <url><loc>https://docs.labwired.com/coverage/renode-onboarding/attempt-history/chip/failed-run/</loc><lastmod>2026-12-01</lastmod></url>
</urlset>'''


class SitemapCrawlInventoryTests(unittest.TestCase):
    def test_sitemap_preserves_guides_and_real_dates_but_omits_attempt_archive(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / 'sitemap.xml'
            docs = Path(tmp) / 'docs'
            (docs / 'agent').mkdir(parents=True)
            (docs / 'agent/mcp.md').write_text('# Connect MCP', encoding='utf-8')
            (docs / 'coverage').mkdir()
            (docs / 'coverage/renode-onboarding-scoreboard.md').write_text('# Scoreboard', encoding='utf-8')
            path.write_text(SITEMAP, encoding='utf-8')
            dates = {'docs/agent/mcp.md': '2026-11-16',
                     'docs/coverage/renode-onboarding-scoreboard.md': '2026-11-28'}
            self.assertEqual(_rewrite_sitemap(path, site_url='https://docs.labwired.com/',
                                              docs_dir=docs, revision_dates=dates), (2, 1, 2))
            root = ET.parse(path).getroot()
            ns = {'sm': 'http://www.sitemaps.org/schemas/sitemap/0.9'}
            urls = root.findall('sm:url', ns)
            self.assertEqual([x.findtext('sm:loc',namespaces=ns) for x in urls], [
                'https://docs.labwired.com/agent/mcp/',
                'https://docs.labwired.com/coverage/renode-onboarding-scoreboard/',
            ])
            self.assertEqual([x.findtext('sm:lastmod',namespaces=ns) for x in urls],
                             ['2026-11-16', '2026-11-28'])
            first = path.read_bytes()
            self.assertEqual(_rewrite_sitemap(path, site_url='https://docs.labwired.com/',
                                              docs_dir=docs, revision_dates=dates), (2, 0, 2))
            self.assertEqual(path.read_bytes(), first)

    def test_git_source_revisions_track_last_content_commit_not_build_day(self):
        with TemporaryDirectory() as tmp:
            repo = Path(tmp)
            doc = repo / 'docs' / 'agent' / 'mcp.md'
            doc.parent.mkdir(parents=True)
            subprocess.run(['git', 'init', '-q', str(repo)], check=True)
            subprocess.run(['git', '-C', str(repo), 'config', 'user.name', 'Test'], check=True)
            subprocess.run(['git', '-C', str(repo), 'config', 'user.email', 'test@example.com'], check=True)
            for day, contents in [('2026-10-02', '# Old'), ('2026-11-22', '# Updated')]:
                doc.write_text(contents, encoding='utf-8')
                subprocess.run(['git', '-C', str(repo), 'add', 'docs/agent/mcp.md'], check=True)
                env = os.environ | {'GIT_AUTHOR_DATE': f'{day}T12:00:00+00:00',
                                    'GIT_COMMITTER_DATE': f'{day}T12:00:00+00:00'}
                subprocess.run(['git', '-C', str(repo), 'commit', '-q', '-m', day], env=env, check=True)
            dates = _git_source_dates(repo, 'docs')
            self.assertEqual(dates['docs/agent/mcp.md'], '2026-11-22')


if __name__ == '__main__':
    unittest.main()
