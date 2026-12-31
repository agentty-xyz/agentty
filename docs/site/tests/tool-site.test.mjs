import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';

import { buildFiles } from './build-pages.mjs';

const origin = 'https://agentty.xyz';
const files = buildFiles();

/** The section of each maintained tool on the home page, with its docs and install commands. */
const tools = [
  {
    id: 'harness',
    docs: ['/docs/harness/', '/docs/harness/router/'],
    commands: ['brew install agentty-xyz/tap/ag-harness-cli', 'cargo add ag-router'],
  },
  { id: 'sync', docs: ['/docs/sync/'], commands: [] },
  { id: 'vision', docs: ['/docs/vision/'], commands: [] },
  {
    id: 'testty',
    docs: ['/docs/testty/'],
    commands: ['npm install --global @agentty-xyz/testty'],
  },
  { id: 'usage', docs: ['/docs/ag-usage/'], commands: [] },
  { id: 'release', docs: ['/docs/ag-release/'], commands: [] },
];

/** The documentation sections the site presents, in the order it lists them. */
const listedSections = [
  '/docs/harness/',
  '/docs/sync/',
  '/docs/vision/',
  '/docs/testty/',
  '/docs/ag-usage/',
  '/docs/ag-release/',
  '/docs/project/',
];

/** Return the built file at `path`, such as `docs/index.html`. */
function fileAt(path) {
  const content = files.get(join(...path.split('/')));
  assert.ok(content, `The site has no file at ${path}`);

  return content;
}

/** Return the site paths that `html` links to, without fragments. */
function sitePaths(html) {
  return [...html.matchAll(/<a\b[^>]*?\bhref=(?:"([^"]*)"|([^\s>]+))/g)]
    .map((match) => (match[1] ?? match[2]).replace(origin, '').split('#')[0])
    .filter((href) => href.startsWith('/'));
}

/** Return the part of `html` that `pattern` matches, or fail naming `label`. */
function part(html, pattern, label) {
  const match = pattern.exec(html);
  assert.ok(match, `Could not find ${label}`);

  return match[0];
}

/** Return the home page section whose id is `id`. */
function homeSection(id) {
  return part(
    fileAt('index.html'),
    new RegExp(`<section[^>]*\\bid="?${id}"?[\\s>].*?</section>`, 's'),
    `the ${id} section`,
  );
}

/** Whether the site path `path` belongs to a section the site presents. */
function isPresented(path) {
  return ['/', '/docs/', '/website-analytics/'].includes(path)
    || path.startsWith('/blog/')
    || listedSections.some((section) => path.startsWith(section));
}

for (const { id, docs, commands } of tools) {
  test(`the home page has a section for ${id} with its docs, release state, and commands`, () => {
    // Arrange
    const installation = readFileSync('docs/site/content/docs/project/installation.md', 'utf8');

    // Act
    const section = homeSection(id);
    const shown = [...section.matchAll(/<pre[^>]*tool-command[^>]*><code>([^<]*)</g)];

    // Assert
    const links = sitePaths(section);
    for (const path of docs) assert.ok(links.includes(path), path);
    assert.deepEqual(shown.map((match) => match[1]), commands);
    for (const command of commands) assert.ok(installation.includes(`\`${command}\``), command);
    assert.match(section, commands.length > 0 ? />released</ : />no release yet</);
  });
}

for (const { id } of tools) {
  test(`the ${id} section shows one still scene that a screen reader reads as one description`, () => {
    // Arrange
    const section = homeSection(id);

    // Act
    const [scene, ...others] = section.match(/<figure\b.*?<\/figure>/gs) ?? [];

    // Assert
    assert.ok(scene, `${id} has no scene`);
    assert.deepEqual(others, []);
    const [caption] = scene.match(/<figcaption class="?sr-only"?>[^<]{20,200}<\/figcaption>/) ?? [];
    assert.ok(caption, `${id} has no description`);
    const drawing = scene.slice(scene.indexOf(caption) + caption.length).trimStart();
    assert.match(drawing, new RegExp(`^<div(?=[^>]*\\bscene-${id}\\b)[^>]*\\baria-hidden="?true\\b`));
    assert.doesNotMatch(drawing, /<(?:a|button|canvas|h[1-6]|iframe|img|input|link|script|video)\b|\bhref=|\bsrc=|url\(/i);
  });
}

test('the home page loads nothing from another origin except its display face', () => {
  // Arrange
  const home = fileAt('index.html');
  const loading = /<(?:audio|embed|iframe|image|img|link|object|script|source|use|video)\b[^>]*>/gi;
  const inert = /\brel="?(?:canonical|alternate|me|license)\b/i;

  // Act
  const origins = (home.match(loading) ?? [])
    .filter((tag) => !inert.test(tag))
    .flatMap((tag) => [...tag.matchAll(/\b(?:data|href|poster|src|srcset)=["']?(?:https?:)?\/\/([^/"'\s>]+)/gi)])
    .map((match) => match[1]);

  // Assert
  assert.deepEqual([...new Set(origins)].sort(), ['agentty.xyz', 'fonts.googleapis.com', 'fonts.gstatic.com']);
});

test('the hero links to every tool section on the home page', () => {
  // Arrange
  const home = fileAt('index.html');

  // Act
  const index = part(home, /<nav[^>]*tool-index.*?<\/nav>/s, 'the tool index');

  // Assert
  const targets = [...index.matchAll(/href="?#([\w-]+)/g)].map((match) => match[1]);
  assert.deepEqual(targets, tools.map(({ id }) => id));
});

test('the home page ends with the project and the waitlist for hosted Sync and Vision', () => {
  // Arrange
  const waitlist = /href="?https:\/\/platform\.agentty\.xyz"?[^>]*>Join the waitlist</;

  // Act
  const project = sitePaths(homeSection('project'));
  const platform = homeSection('platform');

  // Assert
  assert.ok(project.includes('/docs/project/'));
  assert.match(platform, /Hosted Sync and Vision/);
  assert.match(platform, waitlist);
});

test('the documentation index is a page that lists the tool and project sections', () => {
  // Arrange
  const html = fileAt('docs/index.html');

  // Act
  const cards = [...html.matchAll(/<h2[^>]*docs-card-title.*?<\/h2>/gs)].flatMap(([card]) => sitePaths(card));

  // Assert
  assert.doesNotMatch(html, /http-equiv="?refresh/i);
  assert.deepEqual(cards, listedSections);
});

test('every page belongs to a presented section, links only to such pages, and never to the archive', () => {
  // Arrange
  const pages = [...files].filter(([path, html]) => path.endsWith('.html')
    && !/http-equiv="?refresh/i.test(html));

  // Act
  const routes = pages.map(([path]) => `/${path.split('\\').join('/').replace(/index\.html$/, '')}`);
  const stray = pages.flatMap(([path, html]) => sitePaths(html)
    .filter((href) => !isPresented(href))
    .map((href) => `${path} links to ${href}`));
  const archive = [...files].filter(([, content]) => content.includes('agentty-ade'));

  // Assert
  assert.ok(pages.length > listedSections.length);
  assert.deepEqual(routes.filter((route) => route !== '/404.html' && !isPresented(route)), []);
  assert.deepEqual(stray, []);
  assert.deepEqual(archive.map(([path]) => path), []);
});

test('search finds only pages the site presents', () => {
  // Arrange
  const index = JSON.parse(fileAt('search_index.en.json'));

  // Act
  const paths = index.map((entry) => (entry.path ?? entry.url).replace(origin, ''));

  // Assert
  for (const section of listedSections) assert.ok(paths.includes(section), section);
  assert.deepEqual(paths.filter((path) => !isPresented(path)), []);
});
