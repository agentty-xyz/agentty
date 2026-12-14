// Fake GitHub REST API and fake model for the Agentty Vision action's smoke
// test. One loopback HTTPS server answers both:
//
// - GitHub: any `/repos/<owner>/<name>/pulls/<number>` is an open, non-draft
//   pull request of a person, from the same repository, at the head commit the
//   smoke test names, with a one-line diff and no reviews. The head is the
//   event's, which the action checks out; any other would end the review as a
//   moved head.
// - The model: `POST .../chat/completions` answers an OpenAI-compatible final
//   answer with one finding.
//
// Every request must carry the token or the key the smoke test passes.
// `GET /_smoke` answers how many model requests and review posts arrived, so
// the test can check that the review ran and that a dry run posted nothing.
import { readFileSync } from 'node:fs';
import { createServer } from 'node:https';

export const GITHUB_TOKEN = 'smoke-github-token';
export const MODEL_KEY = 'smoke-model-key';
const BASE_SHA = '0123456789abcdef0123456789abcdef01234567';
const PULL = /^\/repos\/([^/]+)\/([^/]+)\/pulls\/(\d+)(\/reviews)?$/;
const DIFF = [
  'diff --git a/README.md b/README.md',
  '--- a/README.md',
  '+++ b/README.md',
  '@@ -1 +1,2 @@',
  ' # Example',
  '+A line the smoke test adds.',
  '',
].join('\n');
const ANSWER = {
  impact: ['Adds a line to the README.'],
  findings: [
    { severity: 'medium', file: 'README.md', start_line: 2, end_line: null, text: "The smoke test's finding." },
  ],
};

const json = (status, value) => ({ status, type: 'application/json', body: JSON.stringify(value) });

/** What the fakes have received, for a pull request whose head is `head`. */
export function received(head) {
  return { head, model_requests: 0, review_posts: 0 };
}

/** Answers one request as `{ status, type, body }`, counting it in `state`. */
export function answer(state, { method, url, headers }) {
  const path = url.split('?', 1)[0];
  const bearer = secret => headers.authorization === `Bearer ${secret}`;
  if (method === 'GET' && path === '/_smoke') {
    return json(200, { model_requests: state.model_requests, review_posts: state.review_posts });
  }
  if (method === 'POST' && path.endsWith('/chat/completions')) {
    if (!bearer(MODEL_KEY)) return json(401, { error: { message: 'invalid key' } });
    state.model_requests += 1;
    return json(200, {
      choices: [{ finish_reason: 'stop', message: { role: 'assistant', content: JSON.stringify(ANSWER) } }],
      usage: { prompt_tokens: 1000, completion_tokens: 300, total_tokens: 1300 },
    });
  }
  const match = PULL.exec(path);
  const [, owner, name, , reviews] = match ?? [];
  if (!match || !(method === 'GET' || (method === 'POST' && reviews))) return json(404, { message: 'Not Found' });
  if (!bearer(GITHUB_TOKEN)) return json(401, { message: 'Bad credentials' });
  if (method === 'POST') {
    state.review_posts += 1;
    return json(200, { id: 1, html_url: 'https://example.invalid/review' });
  }
  if (reviews) return json(200, []);
  if ((headers.accept ?? '').includes('diff')) return { status: 200, type: 'text/plain', body: DIFF };
  const repository = { full_name: `${owner}/${name}` };
  return json(200, {
    base: { repo: repository, sha: BASE_SHA },
    body: 'Adds a line to the README.',
    draft: false,
    head: { repo: repository, sha: state.head },
    state: 'open',
    title: 'Add a line to the README',
    user: { login: 'octocat', type: 'User' },
  });
}

/**
 * Serves `answer` over HTTPS on `127.0.0.1:port`, with a certificate and key
 * in PEM files from an authority the job trusts, and returns the server.
 */
export function serve({ port, head, certificate, key }) {
  const state = received(head);
  const options = { cert: readFileSync(certificate), key: readFileSync(key), minVersion: 'TLSv1.2' };
  const server = createServer(options, (request, response) => {
    request.resume();
    request.on('end', () => {
      const { status, type, body } = answer(state, request);
      response.writeHead(status, { 'content-type': type });
      response.end(body);
    });
  });
  server.listen(port, '127.0.0.1');
  return server;
}

/** Starts the fakes from the arguments `<port> <head sha> <certificate> <key>`. */
export function main([port, head, certificate, key]) {
  if (!key) throw new Error('Usage: serve.mjs <port> <head sha> <certificate> <key>');
  return serve({ port: Number(port), head, certificate, key });
}
