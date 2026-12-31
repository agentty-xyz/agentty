import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

/** Build the site into a temporary directory and return its pages by path. */
export function buildPages() {
  const directory = mkdtempSync(join(tmpdir(), 'docs-site-pages-'));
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
