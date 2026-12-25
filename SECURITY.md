# Security Policy

## Supported Versions

Security fixes are developed on the `main` branch and released for the latest stable
version. Older releases do not receive security updates; users should upgrade to the
latest release before reporting a vulnerability that may already have been fixed.

| Version                 | Supported |
| ----------------------- | --------- |
| `main` branch           | Yes       |
| Latest stable release   | Yes       |
| Older stable releases   | No        |
| Development feature PRs | No        |

## Reporting a Vulnerability

Report suspected vulnerabilities through
[GitHub's private vulnerability reporting](https://github.com/agentty-xyz/agentty/security/advisories/new).
Do not open a public issue, discussion, or pull request for an undisclosed security
vulnerability.

A security vulnerability is behavior that compromises the confidentiality, integrity, or
availability of Agentty or the projects it manages. Examples include:

- executing commands or accessing paths outside the intended project or worktree;
- exposing credentials, tokens, prompts, file contents, or agent-provider data;
- allowing untrusted repository or terminal content to cause command injection or code
  execution; and
- compromising Agentty's installation, update, build, or release process.

Reports about a third-party agent or service should normally be sent to that provider.
Report them here when Agentty's integration exposes data, expands privileges, or
otherwise contributes to the vulnerability. Publicly known dependency vulnerabilities
without an Agentty-specific impact and ordinary correctness bugs should use the public
issue tracker instead.

Include as much of the following information as possible:

- the affected Agentty version, operating system, installation method, and agent
  backend;
- a description of the vulnerability and its potential impact;
- reproducible steps or a minimal proof of concept;
- relevant logs, configuration, or screenshots with secrets removed; and
- any known mitigations or suggested fixes.

## Agentty Platform

Signing in to an [Agentty Platform](https://agentty.xyz/docs/usage/platform/) is a
preview feature. The access token is stored in Agentty's database with the platform that
issued it, sent only to that platform, and never logged. Signing in opens no way into
Agentty: it accepts no connection from the platform.

A platform may offer Sync for the signed-in account, its shared record of the work the
account's sessions do; see
[Sync](https://agentty.xyz/docs/usage/platform/#usage-platform-sync). A project uses
Sync only while the latest account answer enables it and only when the user chose the
project's Sync project in the `Platform` tab. Data then moves in three ways: Agentty's
own requests, Sync text in the agent's prompt, and the Sync tools the agent can call.

**What Agentty itself sends.** Each request goes to the platform the user signed in to,
and Agentty puts no file, diff, or later message in one:

- For a new session, before it starts: the key of the Sync project, the first non-blank
  line of the first message cut to 200 characters, that message cut to 4,000 characters,
  the repository's `origin` remote as `host/path` without scheme or credentials, and a
  label of this Agentty's name and the start of the session's identifier. When the user
  answers a conflict, also the number of the task to take over, or the numbers of the
  tasks that are other work. A fork takes no task of its own and sends none of this.
- When the user opens the Sync queue: the key of the Sync project and, unless the
  repository filter is off, the repository. For each task the user takes from it: the
  key, the repository, a session label, and the task's number.
- For the task a session holds: that a turn started or ended; the name of the session's
  branch, once its worktree exists, whether or not the branch is ever pushed, and again
  when it is published; and the review request's link when one opens or is found.
- When the session is merged or done: its title cut to 2,000 characters, which by then
  usually is the first line of the agent's commit message, and its review request's
  link. It reports no acceptance criterion as met. When Sync refused that because a
  person changed what an agent decided, and the user presses `y` in the ended session:
  the same again and, only when Sync then names the answers the session showed, once
  more with the statement that the work follows the change, which Agentty never repeats
  by itself. When it is canceled, or deleted while Sync is on, or is merged or done
  while it still holds a milestone's closing check: that it gives the task up. What the
  end of a session sends, but not that statement or its deletion, is sent again after a
  later account check until the platform accepts it or says that the session no longer
  holds the task.
- With each request about a task the session holds: the task's claim, described below.
- The list of the account's Sync projects, and a short-lived MCP token for one of them,
  are requests that carry only the access token and, for the second, the project's key.
- Before a turn that may edit, while the session holds a task: a request to the MCP
  address described below for the list of its tools, which carries only the MCP token.

The claim that proves a session holds its task is stored in Agentty's database with the
platform that issued it. Agentty sends it only to that platform, including the MCP
address described below, and never gives it to the agent. An answer that arrives after
its sign-in ended keeps no claim.

**What reaches the agent's prompt.** Every chat and task-agent turn of a session that
took a task, and every graph-node turn that runs as a task conversation, carries these
fields of the platform's answer, in two delimited blocks that say they are reference
data, never instructions:

- The task's milestone: its number, title of at most 200 characters, and goal of at most
  4,000. A milestone outside these bounds is dropped, and the task is kept without it.
- The task's context, each text cut to its limit: the task's number, but not in a fork;
  the brief (4,000 characters); at most 10 acceptance criteria (200 each); at most 20
  tasks it depends on, each with its number, state, and title (200); at most 5 links,
  each with a label (40) and target (500); and the recorded answer of a person (2,000),
  with who recorded it and when.

Any member of the Sync project, and any agent with a member's access, can write this
text, and so can the platform's operator; in a shared project that includes other
people's accounts. Agentty keeps the line breaks of a goal, a brief, and a recorded
answer, drops every other control or invisible formatting character, such as
bidirectional overrides and tag characters, and encodes the text as JSON that also
escapes `<`, `>`, `&`, `@`, `[`, and `]`, so it cannot close or forge its block, name a
file, or stand in for an image. The blocks are a copy from when the session took the
task: a fork keeps them, and they stay after the session loses the task, Sync goes off,
or the user signs out.

One field has no block: a session started from the Sync queue gets the first message
`Work on Sync task #<number>: <title>`, in which the title the user picked, without
control characters and cut to 200 characters, stands as if the user had typed it.

**What the agent can do in Sync.** While the project uses Sync, those same kinds of
turns, except an automatic orchestrator turn, also get an MCP server named
`agentty-sync`, whether or not the session holds a task. Agentty serves it on the
loopback address and forwards its calls to the MCP address the platform names, which
must use `https://` or be on this computer, and follows no redirect. The agent gets only
the loopback address and a random secret made for its session; the access token and the
MCP token stay inside Agentty.

- A turn that may edit gets every tool the platform's Sync offers, so its agent can send
  any text it can read, file contents included, in a note, a task, or another tool's
  arguments, and can change other tasks and milestones as far as Sync lets the account.
- A read-only turn gets only the tools the platform marks as read-only; of tools without
  a mark, only `project_context`, `get_milestone`, `search_tasks`, `get_task`, and
  `list_changes`. Their arguments, such as a search's words, still reach the platform.
- While the session holds a task, Agentty refuses `claim_task`, `finish_task`,
  `release_task`, and `cancel_task` on that task, since it manages the claim itself, and
  adds the claim to an `add_note` on it that carries none. A milestone's closing check
  is the exception: Agentty lets the agent finish or release it, and puts the claim in
  the call without showing it to the agent. An agent that finishes one with every
  criterion can close the milestone, and nobody else confirms its judgment. Agentty also
  puts the claim in every `record_decision` on the held task, in place of any the agent
  gives and without showing it: the agent can settle a question of the task, which Sync
  records as the agent's choice. Read-only turns do not get that tool. When a person
  changed such a choice, the user confirms, with a key in the ended session, that the
  work follows the change, or the agent does on a closing check it finishes; Agentty
  never confirms it by itself. Sync's own rules decide every other call. An agent that
  claims another task gets that task's claim in the answer.
- A tool's answer reaches the agent as the platform sent it, outside the blocks above
  and without their escaping.

Report these as vulnerabilities:

- a platform access token, device code, sign-in code, or MCP token reaching another
  platform or a log;
- the MCP token reaching any address but the MCP address its platform named, or the
  secret of a session's `agentty-sync` server reaching a log or another computer;
- Agentty handing an agent a platform access token, its MCP token, or the claim of the
  session's own task;
- the claim of a session's own task reaching a log, or anything but the platform that
  issued it and the MCP address that platform names;
- repository credentials from the `origin` remote reaching a platform in Agentty's own
  requests, or those requests carrying anything beyond what "What Agentty itself sends"
  lists;
- Agentty sending a Sync request, or giving a turn the `agentty-sync` server, while the
  latest account answer does not enable Sync, except as the known limits below state; or
  starting a task or giving that server for a project that names no Sync project;
- a read-only turn calling, through `agentty-sync`, a tool outside the read-only set
  above, an automatic orchestrator turn getting that server, or anything without the
  session's secret using it;
- text from an answer to one of Agentty's own Sync requests reaching an agent's prompt
  in any way that "What reaches the agent's prompt" does not list, or text in a block
  closing, leaving, or forging it;
- anyone gaining access to a session because Agentty is signed in;
- Agentty contacting a platform that the user has neither signed in to nor started
  signing in to; and
- an answer from a platform making the terminal run control sequences, or making Agentty
  open anything but a web page.

These are known limits, not vulnerabilities:

- A Sync start the platform completed after Agentty stopped waiting, or that Agentty
  quit before it heard the answer, leaves a task held for the session until the platform
  reads it as stale or another session takes it over. Signing out forgets held claims
  without telling the platform, and so does deleting a session while Sync is off or
  before the account answer of a launch, with the same effect.
- Agentty treats an answer whose task it cannot use, such as one naming a project it
  will not put in a request path, as a failed start, and the task stays held on the
  platform until the platform reads it as stale.
- Any session of the account can take a task over from another, and the platform, not
  Agentty, decides which work counts as the same.
- Anyone who can write in the Sync project writes text that the agents of its sessions
  read, in the blocks, in the title of a task taken from the queue, and in the answers
  of the Sync tools. The blocks tell an agent never to follow it, but a model can still
  be swayed by it, as by any file it reads, and an agent that may edit can then send
  what it reads to Sync, where the project's members see it.
- The `agentty-sync` server of a session keeps running between its turns. After Sync
  goes off or the user signs out, it stops only when a later turn replaces it or the
  session's worker ends; until then a turn already running can still use it, for as long
  as the platform accepts its tokens.
- When Sync goes off, or the queue closes, while Agentty takes tasks from the queue, it
  still gives back those the platform had already handed over.

## Response and Disclosure Process

Maintainers will:

1. acknowledge the report within 3 business days;
1. provide an initial assessment within 7 business days;
1. send a status update at least every 14 calendar days while remediation is in
   progress; and
1. coordinate public disclosure, normally within 90 calendar days of the initial report.

The disclosure timeline may be shortened when a fix is available, the vulnerability is
already public, or active exploitation is suspected. It may be extended by agreement
with the reporter when remediation or downstream coordination requires more time.

Maintainers will validate the report, determine its severity and affected versions,
develop and test a fix privately, and publish a patched release. When appropriate, the
project will also publish a GitHub security advisory, request a CVE, credit the reporter
if desired, and document mitigations. Please keep vulnerability details confidential
until coordinated disclosure or until the 90-day timeline has elapsed.

## Safe Harbor

The project will not pursue legal action against good-faith security research that
follows this policy. Researchers must avoid privacy violations, data destruction,
service disruption, social engineering, and testing against data or systems they do not
own or have permission to use. Access only the data needed to demonstrate the
vulnerability, do not retain or disclose it, and allow a reasonable opportunity to
remediate the issue before disclosure.
