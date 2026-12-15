import assert from 'node:assert/strict';
import { test } from 'node:test';
import { spawnSync } from 'node:child_process';
import { once } from 'node:events';
import * as fs from 'node:fs';
import { request } from 'node:https';
import { tmpdir } from 'node:os';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { GITHUB_TOKEN, MODEL_KEY, answer, main, received } from './fakes.mjs';

const HEAD = 'abcdefabcdefabcdefabcdefabcdefabcdefabcd';
const PULL = '/repos/acme/app/pulls/7';
const github = { authorization: `Bearer ${GITHUB_TOKEN}` };
const model = { authorization: `Bearer ${MODEL_KEY}` };

/** Answers `method url` with `headers` against `state`, and parses a JSON body. */
function ask(state, method, url, headers = {}) {
  const { status, type, body } = answer(state, { method, url, headers });
  return { status, type, body: type === 'application/json' ? JSON.parse(body) : body };
}

test('the pull request is open, of a person, from its own repository, at the named head', () => {
  // Arrange
  const state = received(HEAD);
  // Act
  const pull = ask(state, 'GET', `${PULL}?per_page=1`, github);
  // Assert
  assert.equal(pull.status, 200);
  assert.equal(pull.body.head.sha, HEAD);
  assert.deepEqual(pull.body.head.repo, { full_name: 'acme/app' });
  assert.deepEqual(pull.body.base.repo, pull.body.head.repo);
  assert.equal(pull.body.state, 'open');
  assert.equal(pull.body.draft, false);
  assert.equal(pull.body.user.type, 'User');
});

test('the diff, the reviews, and a posted review are answered and posts are counted', () => {
  // Arrange
  const state = received(HEAD);
  // Act
  const diff = ask(state, 'GET', PULL, { ...github, accept: 'application/vnd.github.diff' });
  const reviews = ask(state, 'GET', `${PULL}/reviews?per_page=100&page=1`, github);
  const posted = ask(state, 'POST', `${PULL}/reviews`, github);
  // Assert
  assert.equal(diff.type, 'text/plain');
  assert.match(diff.body, /^\+A line the smoke test adds\.$/m);
  assert.deepEqual(reviews.body, []);
  assert.equal(posted.status, 200);
  assert.deepEqual(ask(state, 'GET', '/_smoke').body, { model_requests: 0, review_posts: 1 });
});

test('the model answers a final review and its requests are counted', () => {
  // Arrange
  const state = received(HEAD);
  // Act
  const completion = ask(state, 'POST', '/v1/chat/completions', model);
  // Assert
  assert.equal(completion.status, 200);
  const review = JSON.parse(completion.body.choices[0].message.content);
  assert.equal(review.findings[0].file, 'README.md');
  assert.deepEqual(ask(state, 'GET', '/_smoke').body, { model_requests: 1, review_posts: 0 });
});

test('a request without the token or the key, or to another route, is refused uncounted', () => {
  // Arrange
  const state = received(HEAD);
  // Act
  const statuses = [
    ask(state, 'GET', PULL, { authorization: 'Bearer other' }).status,
    ask(state, 'POST', `${PULL}/reviews`).status,
    ask(state, 'POST', '/v1/chat/completions', github).status,
    ask(state, 'GET', '/repos/acme/app/issues/7', github).status,
    ask(state, 'POST', PULL, github).status,
  ];
  // Assert
  assert.deepEqual(statuses, [401, 401, 401, 404, 404]);
  assert.deepEqual(ask(state, 'GET', '/_smoke').body, { model_requests: 0, review_posts: 0 });
});

test('the fakes serve HTTPS on the loopback address with the given certificate', async t => {
  // Arrange
  const directory = fs.mkdtempSync(resolve(tmpdir(), 'agentty-vision-smoke-'));
  t.after(() => fs.rmSync(directory, { force: true, recursive: true }));
  const certificate = resolve(directory, 'server.pem');
  const key = resolve(directory, 'server.key');
  const issued = spawnSync('openssl', [
    'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1', '-subj', '/CN=127.0.0.1',
    '-addext', 'subjectAltName=IP:127.0.0.1', '-keyout', key, '-out', certificate,
  ], { encoding: 'utf8' });
  assert.equal(issued.status, 0, issued.stderr);
  const server = main(['0', HEAD, certificate, key]);
  t.after(() => server.close());
  await once(server, 'listening');
  // Act
  const reply = await new Promise((resolveReply, reject) => {
    const sent = request({
      host: '127.0.0.1', port: server.address().port, path: PULL, method: 'GET',
      headers: github, ca: fs.readFileSync(certificate),
    }, response => {
      let body = '';
      response.setEncoding('utf8');
      response.on('data', chunk => { body += chunk; });
      response.on('end', () => resolveReply({ status: response.statusCode, type: response.headers['content-type'], body }));
    });
    sent.on('error', reject);
    sent.end();
  });
  // Assert
  assert.equal(reply.status, 200);
  assert.equal(reply.type, 'application/json');
  assert.equal(JSON.parse(reply.body).head.sha, HEAD);
});

test('the entry refuses to start without its four arguments', async t => {
  // Arrange
  const errors = t.mock.method(console, 'error', () => {});
  const argv = process.argv;
  process.argv = [argv[0], 'serve.mjs', '8787'];
  t.after(() => {
    process.argv = argv;
    process.exitCode = 0;
  });
  // Act
  await import(pathToFileURL(resolve(import.meta.dirname, 'serve.mjs')).href);
  // Assert
  assert.equal(process.exitCode, 1);
  assert.equal(errors.mock.callCount(), 1);
  assert.match(errors.mock.calls[0].arguments[0], /^Usage: serve\.mjs <port> <head sha> <certificate> <key>$/);
});
