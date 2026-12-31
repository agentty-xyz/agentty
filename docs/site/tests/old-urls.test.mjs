import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';

import { buildFiles } from './build-pages.mjs';

const origin = 'https://agentty.xyz';
const files = buildFiles();

/** Each listed URL with the page it leads to: itself while the page exists. */
const oldUrls = Object.entries(JSON.parse(readFileSync('docs/site/tests/old-urls.json', 'utf8')));

/** Return the built page at the site path `route`, or `undefined`. */
function pageAt(route) {
  return files.get(join(...route.split('/'), 'index.html'));
}

/** Return the site path that the redirect page `html` forwards to without a script, or `undefined`. */
function refreshTarget(html) {
  const refresh = /<meta[^>]*http-equiv="?refresh[^>]*>/i.exec(html);

  return refresh ? /url=([^\s">]+)/.exec(refresh[0])?.[1].replace(origin, '') : undefined;
}

/** Return where the site path `route` leads: itself when it is a page, or its redirect's target. */
function destination(route) {
  const html = pageAt(route);

  return html && (refreshTarget(html) ?? route);
}

test('every old documentation and feature URL leads to its page', () => {
  // Arrange
  const targets = new Set(oldUrls.map(([, target]) => target));

  // Act
  const reached = oldUrls.map(([route]) => [route, destination(route)]);
  const forwarding = [...targets].filter((target) => destination(target) !== target);

  // Assert
  assert.deepEqual(reached, oldUrls);
  assert.deepEqual(forwarding, []);
});

test('the list of old URLs holds every redirect of the site', () => {
  // Arrange
  const listed = new Set(oldUrls.map(([route]) => route));

  // Act
  const redirects = [...files]
    .filter(([path, html]) => path.endsWith('index.html') && refreshTarget(html))
    .map(([path]) => `/${path.split('\\').join('/').replace(/index\.html$/, '')}`);

  // Assert
  assert.ok(redirects.length > 0);
  assert.deepEqual(redirects.filter((route) => !listed.has(route)), []);
});

test('the sitemap lists only pages, never an old URL that redirects', () => {
  // Arrange
  const sitemap = files.get('sitemap.xml');

  // Act
  const routes = [...sitemap.matchAll(/<loc>([^<]+)<\/loc>/g)].map((match) => match[1].replace(origin, ''));

  // Assert
  assert.ok(routes.includes('/docs/sync/'));
  assert.deepEqual(routes.filter((route) => destination(route) !== route), []);
});
