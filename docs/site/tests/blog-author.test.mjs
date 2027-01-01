import assert from 'node:assert/strict';
import { join } from 'node:path';
import test from 'node:test';

import { buildPages } from './build-pages.mjs';

const pages = buildPages();

/** The built page of a post and the author its structured data names. */
function post(slug) {
  const html = pages.get(join('blog', slug, 'index.html')) ?? '';
  const data = /<script[^>]*application\/ld\+json[^>]*>(.*?)<\/script>/s.exec(html)?.[1] ?? '{}';
  const entry = JSON.parse(data)['@graph']?.find((item) => item['@type'] === 'BlogPosting');

  return { html, author: entry?.author };
}

test('a post with an author names and links them on the page and in its data', () => {
  // Arrange, Act
  const { html, author } = post('why-we-ended-the-terminal-app');

  // Assert
  assert.match(html, /December 31, 2026\s*· By <a [^>]*href="?https:\/\/github\.com\/minev-dev"?[^>]*>Vladimir Minev<\/a>/);
  assert.deepEqual(author, { '@type': 'Person', name: 'Vladimir Minev', url: 'https://github.com/minev-dev' });
});

test('a post without an author shows only its date and is by the project', () => {
  // Arrange, Act
  const { html, author } = post('hello-world');

  // Assert
  assert.doesNotMatch(html, /· By /);
  assert.equal(author?.['@type'], 'Organization');
  assert.equal(author?.name, 'Agentty');
});
