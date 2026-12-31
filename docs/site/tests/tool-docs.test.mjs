import assert from 'node:assert/strict';
import { join } from 'node:path';
import test from 'node:test';

import { buildPages } from './build-pages.mjs';

const pages = buildPages();

/** Return the built page at the site path `route`, such as `/docs/testty/`. */
function pageAt(route) {
  const html = pages.get(join(...route.split('/'), 'index.html'));
  assert.ok(html, `The site has no page at ${route}`);

  return html;
}

/** Return the links of the documentation sidebar in `html`. */
function sidebarLinks(html) {
  const sidebar = /<aside[^>]*docs-sidebar--global.*?<\/aside>/s.exec(html);
  assert.ok(sidebar, 'The page has no documentation sidebar.');

  return sidebar[0].match(/<a[^>]*docs-nav-link[^>]*>/g) ?? [];
}

const overviews = [
  '/docs/harness/',
  '/docs/sync/',
  '/docs/vision/',
  '/docs/testty/',
  '/docs/ag-usage/',
  '/docs/ag-release/',
  '/docs/project/',
];

for (const route of overviews) {
  test(`${route} is a documentation page that the sidebar links to and marks`, () => {
    // Arrange
    const html = pageAt(route);

    // Act
    const current = sidebarLinks(html).filter((link) => link.includes('aria-current'));

    // Assert
    assert.equal(current.length, 1);
    assert.ok(current[0].includes(`https://agentty.xyz${route}`), current[0]);
    assert.match(html, /docs-content/);
  });
}

const redirects = [
  ['/docs/contributing/', '/docs/project/contributing/'],
  ['/docs/contributing/managing-docs-with-zola/', '/docs/project/managing-docs-with-zola/'],
  ['/docs/contributing/rule-enforcement/', '/docs/project/rule-enforcement/'],
  ['/docs/architecture/module-map/', '/docs/project/packages/'],
  ['/docs/architecture/testability-boundaries/', '/docs/project/testability-boundaries/'],
];

for (const [route, target] of redirects) {
  test(`${route} redirects to ${target}`, () => {
    // Arrange
    const html = pageAt(route);

    // Act
    const refresh = /<meta[^>]*http-equiv="?refresh[^>]*>/i.exec(html);

    // Assert
    assert.ok(refresh, 'The page does not redirect.');
    assert.ok(refresh[0].includes(`url=https://agentty.xyz${target}`), refresh[0]);
    pageAt(target);
  });
}
