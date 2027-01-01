import * as fs from 'node:fs';

// Explicit boundary: tests answer the requests and collect the output in memory.
export const host = {
  fetch: (url, options) => fetch(url, options),
  append: (path, value) => fs.appendFileSync(path, value),
  log: message => console.log(message),
};

/**
 * Returns the address of the job that passed on this commit in the merge queue.
 * Throws, naming the reason, when there is no such proof.
 *
 * The merge queue's commit becomes the commit of `main`, so an equal commit means
 * an equal tree, equal workflow files, and an equal first parent. Only GitHub's own
 * record of a `merge_group` run counts: GitHub alone starts one, always in this
 * repository, and no artifact, cache, or commit status is read, because a pull
 * request's code can write those. A pull request's run never counts either: its
 * record names the head commit, not the merged commit that it tested. The record
 * also lists the commits of the workflows that the run called, but the pull
 * request's own workflow file chooses those, so they prove nothing about the tree.
 *
 * Running all jobs again reuses nothing, so a maintainer can force the checks.
 */
export async function findPass(env, io = host) {
  if (env.GITHUB_EVENT_NAME !== 'push' || env.GITHUB_REF !== 'refs/heads/main') {
    throw new Error('only a push to main may reuse a pass');
  }
  if (env.GITHUB_RUN_ATTEMPT !== '1') {
    throw new Error('a repeated run reuses no pass');
  }
  const get = async path => {
    const response = await io.fetch(`${env.GITHUB_API_URL}/repos/${env.GITHUB_REPOSITORY}/actions/${path}`, {
      headers: {
        accept: 'application/vnd.github+json',
        authorization: `Bearer ${env.INPUT_TOKEN}`,
      },
      signal: AbortSignal.timeout(20_000),
    });
    if (!response.ok) throw new Error(`GitHub answered ${response.status}`);
    return response.json();
  };

  const query = new URLSearchParams({ event: 'merge_group', head_sha: env.GITHUB_SHA, per_page: '100' });
  const { workflow_runs: runs } = await get(`workflows/${encodeURIComponent(env.INPUT_WORKFLOW)}/runs?${query}`);
  // The fields are compared here too, so an ignored filter finds no proof.
  const [queued, ...others] = runs.filter(({ event, head_sha: commit }) =>
    event === 'merge_group' && commit === env.GITHUB_SHA);
  if (!queued || others.length > 0) {
    throw new Error(`${others.length + (queued ? 1 : 0)} merge queue runs of this commit, not one`);
  }

  const { jobs } = await get(`runs/${queued.id}/jobs?filter=latest&per_page=100`);
  const [job, ...namesakes] = jobs.filter(({ name }) => name === env.INPUT_JOB);
  if (!job || namesakes.length > 0) {
    throw new Error(`${namesakes.length + (job ? 1 : 0)} jobs of that name in ${queued.html_url}, not one`);
  }
  if (job.conclusion !== 'success') {
    throw new Error(`${job.html_url} ended as ${job.conclusion ?? job.status}`);
  }
  return job.html_url;
}

/** Writes the `url` output, which is empty whenever `findPass` finds no proof. */
export async function run(env, io = host) {
  let url = '';
  try {
    url = await findPass(env, io);
    io.log(`"${env.INPUT_JOB}" passed on this commit: ${url}`);
  } catch (error) {
    io.log(`::notice::"${env.INPUT_JOB}" runs in full: ${error.message}`);
  }
  io.append(env.GITHUB_OUTPUT, `url=${url}\n`);
}
