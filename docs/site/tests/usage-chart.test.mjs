import assert from 'node:assert/strict';
import { join } from 'node:path';
import test from 'node:test';

import { buildPages } from './build-pages.mjs';

/** The counts each plot shows, by the date its text names; every other day is 0. */
const measured = [
  { title: 'Unique users per day', counts: { 'November 30': 2, 'December 2': 5, 'December 4': 3 } },
  { title: 'Launches per day', counts: { 'November 30': 4, 'December 2': 5, 'December 4': 3 } },
];

/** The place of a date among the 31 days that start on November 30. */
function dayOf(date) {
  const start = Date.UTC(2026, 10, 30);

  return (Date.parse(`${date}, 2026 UTC`) - start) / 86_400_000 + 1;
}

const page = buildPages().get(join('blog', 'why-we-ended-the-terminal-app', 'index.html'));
const figure = /<figure[^>]*usage-chart.*?<\/figure>/s.exec(page ?? '')?.[0] ?? '';
const plots = figure.split(/(?=<div[^>]*\brole="?img)/).slice(1);

test('the usage chart draws the measured counts and says them in text', () => {
  assert.equal(plots.length, measured.length);

  for (const [index, { title, counts }] of measured.entries()) {
    // Arrange
    const plot = plots[index];
    const expected = Object.entries(counts).map(([date, count]) => [dayOf(date), count, count]);
    const label = /aria-label="([^"]*)"/.exec(plot)?.[1] ?? '';

    // Act
    const bars = [...plot.matchAll(/--day:\s*(\d+);\s*--count:\s*(\d+)[^>]*>(\d+)</g)]
      .map((match) => match.slice(1).map(Number));

    // Assert
    assert.ok(plot.includes(`>${title}<`), title);
    assert.deepEqual(bars, expected);
    for (const [date, count] of Object.entries(counts)) assert.ok(label.includes(`${count} on ${date}`), date);
    assert.match(label, /0 on every other day through December 30, 2026/);
  }
});

test('the usage chart needs no script, image, or other origin', () => {
  // Arrange, Act
  const caption = /<figcaption>(.*?)<\/figcaption>/s.exec(figure)?.[1] ?? '';

  // Assert
  assert.match(caption, /November 30 to December 30, 2026/);
  assert.doesNotMatch(figure, /<(script|img|iframe|canvas|object)\b|https?:|url\(/i);
});
