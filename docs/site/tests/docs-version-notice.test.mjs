import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

/** Build the site into a temporary directory and return its pages by path. */
function buildPages() {
  const directory = mkdtempSync(join(tmpdir(), 'docs-version-notice-'));
  try {
    const output = join(directory, 'public');
    const build = spawnSync(
      'zola',
      ['--root', 'docs/site', 'build', '--output-dir', output],
      { encoding: 'utf8' },
    );
    assert.equal(build.status, 0, build.error?.message ?? build.stderr);

    return new Map(
      readdirSync(output, { recursive: true })
        .filter((path) => path.endsWith('index.html'))
        .map((path) => [path, readFileSync(join(output, path), 'utf8')]),
    );
  } finally {
    rmSync(directory, { force: true, recursive: true });
  }
}

/** Return the text a reader sees in `html`, with its whitespace collapsed. */
function visibleText(html) {
  // Splitting at every `<` leaves none in the result, unlike removing whole tags once.
  const [text, ...tagged] = html.split('<');

  return [text, ...tagged.map((part) => part.slice(part.indexOf('>') + 1))]
    .join('')
    .replace(/\s+/g, ' ');
}

test('every documentation page, and no other, says which version it describes', () => {
  // Arrange
  const config = readFileSync('docs/site/config.toml', 'utf8');
  const tag = `v${/^agentty_version = "([^"]+)"$/m.exec(config)[1]}`;
  const source = `https://github.com/agentty-xyz/agentty/tree/${tag}/docs/site/content/docs`;

  // Act
  const pages = buildPages();

  // Assert
  // An alias or a redirecting section only forwards the reader.
  const read = [...pages].filter(([, html]) => !/http-equiv="?refresh/i.test(html));
  const documentation = read.filter(([path]) => path.startsWith('docs/'));
  assert.ok(documentation.length > 1, 'The build wrote no documentation page.');
  assert.ok(documentation.some(([path]) => path === join('docs', 'sync', 'index.html')));
  for (const [path, html] of read) {
    const notices = html.match(/<aside[^>]*docs-version-notice.*?<\/aside>/gs) ?? [];
    assert.equal(notices.length, path.startsWith('docs/') ? 1 : 0, path);
    for (const notice of notices) {
      assert.ok(visibleText(notice).includes('These docs describe the unreleased main branch'), path);
      assert.ok(visibleText(notice).includes(`the latest release, ${tag}.`), path);
      assert.ok(notice.includes(source), path);
    }
  }
});
