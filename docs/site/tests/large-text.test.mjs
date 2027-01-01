import assert from 'node:assert/strict';
import test from 'node:test';

import { buildFiles } from './build-pages.mjs';

// No browser runs here, so these tests check the two rules that keep a page
// inside the screen when the browser's text is enlarged, not its layout.
const files = buildFiles();

/** The at-rules of `css` that start with `@media`, as their condition and their body. */
function mediaBlocks(css) {
  return [...css.matchAll(/@media([^{]*)\{/g)].map((match) => {
    const start = match.index + match[0].length;
    let end = start;
    for (let depth = 1; depth > 0; end += 1) {
      assert.ok(end < css.length, `unclosed @media${match[1]}`);
      if (css[end] === '{') depth += 1;
      if (css[end] === '}') depth -= 1;
    }
    return { body: css.slice(start, end - 1), condition: match[1].trim() };
  });
}

test('the widths where the header changes its layout grow with the browser font size', () => {
  // Arrange
  const css = files.get('site.css') ?? '';
  const headerGroup = /\.(?:site-nav-(?:actions|left|links|row|search)|github-repo)\b/;

  // Act
  const conditions = mediaBlocks(css)
    .filter(({ body, condition }) => condition.includes('width') && headerGroup.test(body))
    .map(({ condition }) => condition);

  // Assert
  assert.ok(conditions.length >= 2, 'the header has no width queries');
  assert.deepEqual(conditions.filter((condition) => !/\dem\b/.test(condition) || /\dpx\b/.test(condition)), []);
});

test('every table in a document scrolls inside its own container', () => {
  // Arrange
  const pages = [...files].filter(([path]) => path.endsWith('.html'));
  const contained = /<section(?=[^>]*\bclass="?table-scroll\b)(?=[^>]*\baria-label=)[^>]*>\s*<table\b/g;

  // Act
  const counts = pages.map(([path, html]) => ({
    contained: html.match(contained)?.length ?? 0,
    path,
    tables: html.match(/<table\b/g)?.length ?? 0,
  }));

  // Assert
  assert.ok(counts.some(({ tables }) => tables > 0), 'no page has a table');
  assert.deepEqual(counts.filter((count) => count.contained !== count.tables), []);
});
