import assert from 'node:assert/strict';
import { sep } from 'node:path';
import test from 'node:test';

import { buildPages } from './build-pages.mjs';

const posts = [...buildPages()].filter(([path]) => /^blog\/[^/]+\/index\.html$/.test(path.split(sep).join('/')));

test('every blog post names and links its author on the page and in its data', () => {
  assert.ok(posts.length >= 2);

  for (const [path, html] of posts) {
    // Arrange
    const data = /<script[^>]*application\/ld\+json[^>]*>(.*?)<\/script>/s.exec(html)?.[1] ?? '{}';

    // Act
    const [, url, name] = /\d{4}\s*· By <a [^>]*href="?([^"\s>]+)[^>]*>([^<]+)<\/a>/.exec(html) ?? [];
    const entry = JSON.parse(data)['@graph']?.find((item) => item['@type'] === 'BlogPosting');

    // Assert
    assert.ok(name, path);
    assert.match(url, /^https:\/\//, path);
    assert.deepEqual(entry?.author, { '@type': 'Person', name, url }, path);
  }
});
