import assert from 'node:assert/strict';
import { test } from 'node:test';
import * as fs from 'node:fs';
import { createServer } from 'node:http';
import { once } from 'node:events';
import { tmpdir } from 'node:os';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { findPass, run } from './pass.mjs';

const COMMIT = 'abcdefabcdefabcdefabcdefabcdefabcdefabcd';
const JOB = 'Workspace checks / Workspace validation';
const JOB_URL = 'https://github.com/acme/app/actions/runs/7/job/70';
const env = {
  GITHUB_API_URL: 'https://api.test', GITHUB_EVENT_NAME: 'push', GITHUB_OUTPUT: '/output',
  GITHUB_REF: 'refs/heads/main', GITHUB_REPOSITORY: 'acme/app', GITHUB_RUN_ATTEMPT: '1',
  GITHUB_SHA: COMMIT,
  INPUT_JOB: JOB, INPUT_TOKEN: 'fixture-token', INPUT_WORKFLOW: 'presubmit.yml',
};
const queued = { id: 7, event: 'merge_group', head_sha: COMMIT, html_url: 'https://github.com/acme/app/actions/runs/7' };
const passed = { name: JOB, status: 'completed', conclusion: 'success', html_url: JOB_URL };

/** Answers the two lookups with `runs` and `jobs` and records the traffic. */
function github({ runs = [queued], jobs = [passed], status = 200 } = {}) {
  const requests = [];
  const logs = [];
  let output = '';
  return {
    requests, logs,
    get output() { return output; },
    io: {
      fetch: async (url, options) => {
        requests.push({ url, authorization: options.headers.authorization });
        return Response.json(url.includes('/jobs?') ? { jobs } : { workflow_runs: runs }, { status });
      },
      append: (path, value) => {
        assert.equal(path, env.GITHUB_OUTPUT);
        output += value;
      },
      log: message => logs.push(message),
    },
  };
}

test('a job that passed on the same commit in the merge queue is linked', async () => {
  // Arrange
  const fake = github({ jobs: [{ ...passed, name: 'SonarQube', conclusion: 'failure' }, passed] });
  // Act
  await run(env, fake.io);
  // Assert
  assert.equal(fake.output, `url=${JOB_URL}\n`);
  assert.deepEqual(fake.requests, [
    `https://api.test/repos/acme/app/actions/workflows/presubmit.yml/runs?event=merge_group&head_sha=${COMMIT}&per_page=100`,
    'https://api.test/repos/acme/app/actions/runs/7/jobs?filter=latest&per_page=100',
  ].map(url => ({ url, authorization: 'Bearer fixture-token' })));
  assert.match(fake.logs[0], /passed on this commit/);
});

for (const [name, answers, reason] of [
  ['a commit the queue never tested', { runs: [] }, /0 merge queue runs/],
  ['a run of another commit', { runs: [{ ...queued, head_sha: 'f'.repeat(40) }] }, /0 merge queue runs/],
  ['a pull request run', { runs: [{ ...queued, event: 'pull_request' }] }, /0 merge queue runs/],
  ['two runs of the commit', { runs: [queued, { ...queued, id: 8 }] }, /2 merge queue runs/],
  ['a run without the job', { jobs: [{ ...passed, name: 'validate' }] }, /0 jobs of that name/],
  ['two jobs of the name', { jobs: [passed, passed] }, /2 jobs of that name/],
  ['a failed job', { jobs: [{ ...passed, conclusion: 'failure' }] }, /ended as failure/],
  ['a canceled job', { jobs: [{ ...passed, conclusion: 'cancelled' }] }, /ended as cancelled/],
  ['a skipped job', { jobs: [{ ...passed, conclusion: 'skipped' }] }, /ended as skipped/],
  ['an unfinished job', { jobs: [{ ...passed, status: 'in_progress', conclusion: null }] }, /ended as in_progress/],
  ['a refused lookup', { status: 403 }, /GitHub answered 403/],
  ['an answer of another shape', { runs: null }, /runs in full/],
]) {
  test(`${name} runs the checks in full`, async () => {
    // Arrange
    const fake = github(answers);
    // Act
    await run(env, fake.io);
    // Assert
    assert.equal(fake.output, 'url=\n');
    assert.match(fake.logs[0], reason);
  });
}

test('a lookup that gets no answer runs the checks in full', async () => {
  // Arrange
  const fake = github();
  fake.io.fetch = async () => { throw new Error('connection reset'); };
  // Act
  await run(env, fake.io);
  // Assert
  assert.equal(fake.output, 'url=\n');
  assert.match(fake.logs[0], /connection reset/);
});

test('only a push to main asks for a pass', async () => {
  for (const change of [
    { GITHUB_EVENT_NAME: 'merge_group' },
    { GITHUB_EVENT_NAME: 'pull_request' },
    { GITHUB_REF: 'refs/tags/v1.0.0' },
  ]) {
    // Arrange
    const fake = github();
    // Act and Assert
    await assert.rejects(findPass({ ...env, ...change }, fake.io), /only a push to main/);
    assert.deepEqual(fake.requests, []);
  }
});

test('a repeated run asks for no pass and runs the checks in full', async () => {
  // Arrange
  const fake = github();
  // Act
  await run({ ...env, GITHUB_RUN_ATTEMPT: '2' }, fake.io);
  // Assert
  assert.equal(fake.output, 'url=\n');
  assert.deepEqual(fake.requests, []);
  assert.match(fake.logs[0], /a repeated run reuses no pass/);
});

test('the entry asks the configured server and writes the runner output file', async t => {
  // Arrange
  const directory = fs.mkdtempSync(resolve(tmpdir(), 'agentty-merge-queue-pass-'));
  const server = createServer((request, response) => {
    response.setHeader('content-type', 'application/json');
    response.end(JSON.stringify(request.url.includes('/jobs?') ? { jobs: [passed] } : { workflow_runs: [queued] }));
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const logs = t.mock.method(console, 'log', () => {});
  const output = resolve(directory, 'output');
  const settings = { ...env, GITHUB_OUTPUT: output, GITHUB_API_URL: `http://127.0.0.1:${server.address().port}` };
  const previous = Object.fromEntries(Object.keys(settings).map(name => [name, process.env[name]]));
  Object.assign(process.env, settings);
  t.after(() => {
    for (const [name, value] of Object.entries(previous)) {
      if (value === undefined) delete process.env[name];
      else process.env[name] = value;
    }
    server.close();
    fs.rmSync(directory, { force: true, recursive: true });
  });
  // Act
  await import(pathToFileURL(resolve(import.meta.dirname, 'index.mjs')).href);
  // Assert
  assert.equal(fs.readFileSync(output, 'utf8'), `url=${JOB_URL}\n`);
  assert.equal(logs.mock.callCount(), 1);
});
