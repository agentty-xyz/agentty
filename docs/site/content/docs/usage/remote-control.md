+++
title = "Agentty Remote"
description = "Follow and steer Agentty sessions from a phone or another computer's browser through an Agentty Platform."
weight = 4
+++

<a id="usage-remote-control"></a> Remote control lets another device follow your
sessions and reply to them while Agentty runs. A paired device can list sessions, read
transcripts, send messages, answer questions, and cancel a session. Canceling a session
stops its agent and deletes its worktree and branch, so changes that are not merged or
published are lost. Its
[standalone worktrees](@/docs/usage/graph-proposals.md#standalone-worktrees-and-pull-requests)
go only when they hold nothing: those with uncommitted changes or commits stay, and the
chat says how many, for you to discard with `d` in the session's graph view in the
terminal. While an execution graph waits for you, a message replies to it as a terminal
reply would; see [Graph Proposals](@/docs/usage/graph-proposals.md). A paired device can
also stop a running turn, sync a session branch with its base branch, change a session's
settings, create sessions, merge a session into its base branch or its ready GitHub pull
request, publish its branch, sync a project's branch with its remote, ask for a graph
proposal with `/graph`, and act on an execution graph as the terminal's graph inspector
does. A device reaches every project in `Projects`.

Remote control is a preview feature that runs through an
[Agentty Platform](@/docs/usage/platform.md) that offers a relay: Agentty connects out
to the platform's relay, and devices connect to the same relay from the page the
platform serves.

<!-- more -->

## Start Remote Control

<a id="usage-remote-control-start"></a>

1. Sign in to a platform in the `Platform` tab; see
   [Sign In](@/docs/usage/platform.md#usage-platform-sign-in). Once the platform
   registers this Agentty, the sign-in ends with remote control running. Later, press
   `Enter` in the tab to start or stop it.
1. The tab shows the relay state, a pairing link, and a QR code of the link. The code
   sits beside the details, or below the relay state in a narrow terminal; when it fits
   nowhere, the tab asks you to enlarge the terminal to show it.
1. Scan the code or open the link on the other device. The link opens the platform's
   pairing page with the code filled in: name the device and press `Pair`. On this
   computer, press `o` to open the link; press `c` to copy it for another device.
   Copying uses the terminal clipboard; if the terminal does not support it, select the
   link instead.
1. The device shows a four-character confirmation code, and the tab shows a pairing
   request with the same code. Press `y` to approve it only when the codes match, or `x`
   to deny it.

The link carries a one-time pairing code, so it works once; press `n` for a new one.
Opening the tab while remote control runs also replaces the code. Pairing requests
appear only in the tab, so keep it open while you pair a device. The device stays
paired, so later visits to the platform's page connect without a link.

The tab lists the paired devices. It names no project: a paired device reaches every
project in `Projects`, whichever one the terminal has open.

Remote control stops when you press `Enter` in the tab again or quit Agentty. It starts
again on the next launch only with
[keep on](@/docs/usage/platform.md#usage-platform-keep-on). See
[Keybindings](@/docs/usage/keybindings.md#platform) for the tab's keys.

## On the Device

<a id="usage-remote-control-page"></a> The platform serves the page a device runs, and
its layout and controls are the platform's; this page describes what Agentty enforces
whatever the page offers. A device can pair with several Agenttys signed in to the same
platform: open each one's pairing link. Each pairs only through its own link and your
approval in its terminal, and each connects on its own, so one that is offline leaves
the others working. The platform may list the Agenttys of your account that a browser
has not paired yet; being listed grants nothing.

- A message carries up to 8 PNG or JPEG images, 6 MB together, and goes with its text to
  the agent as a terminal paste does. A `/graph` request takes no images.
- A chat message answers only graph work the device was shown, an output awaiting
  approval in the summarized graph included. When only other graph work waits, Agentty
  refuses it and names what to answer in the terminal, or whose output to accept from
  the graph view.
- A device's merge into the base branch is refused for a session with a pull request,
  which merges on the forge.
- A device cannot confirm a project's remote: while a session's remote is unconfirmed,
  its publish and merge are refused with a message that asks you to confirm in the
  terminal, and so is a sync of the project's branch while `origin` is not the confirmed
  remote; see
  [Confirming the remote](@/docs/usage/forge-authentication.md#usage-forge-authentication-confirm-remote).
- A publish that arrives during a turn waits and runs after it, as `p` does in the
  terminal.
- A session's diff, its file list, a graph proposal's preview, a graph's outputs and
  node texts, and the shared notes document reach a device cut to their first 256 KB,
  marked as cut.
- A graph action applies to the graph as the device last read it: Agentty refuses it
  once the graph has changed or no longer offers the action.
- Applying a focused review's suggestions and regenerating it stay in the terminal.

## Security

<a id="usage-remote-control-security"></a> A paired device can send prompts that agents
run with the session's permissions, so treat a pairing like a login.

### Who you trust

<a id="usage-remote-control-trust"></a> Traffic between a device and Agentty is
encrypted end to end. The relay sees which Agentty a device asks for, the network
addresses of both, when they connect, and how much they send, but not what they send.

The platform also serves the page your devices run, and on the device's side the
encryption ends inside that page. Whoever operates the platform, or anyone who can
change what it serves, can change the page's code. A changed page can read and send
everything the device can, including the pairing code in the link, and can pass the
device's key to someone else, who can then act as that device until you remove it.
Encryption does not protect against the page itself, and Agentty has no page or relay of
its own to use instead, so sign in only to a platform you trust with your sessions.

### What a paired device can do

<a id="usage-remote-control-device-access"></a> A paired device reaches every project in
`Projects` and the project the terminal has open, whichever that is. Within those
projects and the sessions their lists show, it can:

- list sessions and read their transcripts, focused review results, questions, queued
  messages and actions, staged draft messages, agent and model settings, branches, and
  linked pull request;
- see each listed session's diff size, changed lines, model, active time, merge
  conflicts, pull request state, whether its branch is published, and how far its branch
  is ahead of and behind its base branch and its remote branch;
- read a session's diff against its base branch, which shows the repository content the
  session changed;
- read a session's graph proposals and execution graphs: the proposal preview with the
  captured request and each proposed node's captured instructions; each graph's label;
  and each node's status, objective, errors, questions, outputs, parent, whether it
  works in the session's worktree or one of its own, whether it was withdrawn, and its
  pull request with its state, whether it is a draft, its base branch, and its stack;
- see what a session's graphs spend and may do, the worktrees they use, the
  orchestrator's provider calls, and whether publishing is allowed, and the pull
  requests its nodes hold that are open, which its summary counts;
- read a session's shared notes document, the notes its graph nodes, its main chat, and
  its user wrote, which a device shows as untrusted Markdown;
- list the names of the files and directories in a session's worktree, as `@` lookup in
  the terminal does, without reading their contents;
- list the projects and how many active sessions each has;
- list the names of the files and directories in a project's checkout, for `@` lookup in
  the first message of a new session, without reading their contents;
- see a project's name and branch, how far the branch is ahead of and behind its remote,
  and the progress and result of its sync, including Git's message when it fails;
- send messages, with PNG or JPEG images that Agentty stores in its own temporary folder
  for the turn, which start, resume, or queue a turn that agents run with edit
  permissions;
- answer an agent's questions, and the questions of a session's graph proposal or graph
  nodes, which go to the graph work that asked them as a terminal answer would;
- ask for a graph proposal with `/graph`, which starts model work that reads the
  session's worktree and proposes an execution graph; nothing launches until a chat
  reply approves the proposal;
- stop a running turn, which returns the session to review with its worktree and changes
  kept but discards the messages queued behind the turn;
- sync a session branch, which rebases it onto its base branch and starts an agent turn
  to resolve any conflicts;
- change a session's agent, model, reasoning level, response style, and speed wherever
  the terminal's composer could, choosing among the agents and models `/model` offers,
  including the most expensive model and fast mode; reasoning and style apply at once,
  while a model or speed change waits for the running turn as it does in the terminal;
- cancel a session, which deletes its worktree and branch, and its standalone worktrees
  that hold nothing;
- merge a session, which lands its changes on the base branch;
- create a session in any of these projects, not only the one the terminal has open,
  which adds a worktree and branch in that project's checkout;
- publish a session, which pushes its branch and opens or refreshes its pull request
  with this computer's Git and forge credentials;
- merge a session's ready GitHub pull request on GitHub, or add it to its merge queue,
  with this computer's forge credentials, and, for a pull request ready with bypass,
  merge it past its branch protections with your administrator rights;
- sync any of these projects, which pulls its branch with a rebase and pushes it with
  this computer's Git credentials, and starts an agent to resolve any conflicts; and
- act on a session's execution graph wherever the terminal's graph inspector could:
  accept an output, which releases the nodes waiting for it; retry a node, or reply to
  it with guidance, which runs it again with the session's permissions; resume a paused
  graph; add provider calls to its spent budget, which lets it spend more; and cancel a
  graph, which is permanent. A device can also withdraw a node that never started,
  together with the nodes that wait for it; add provider calls to a session's call pool;
  and switch its orchestrator on or off, each only where the terminal's inspector offers
  it. Cancelling a single node, discarding a node's worktree, and the consent that
  publishes node branches stay in the terminal.

Anyone holding a paired device can do the same, so remove a device you no longer
control.

### Protections

- A pairing code works once, expires after 10 minutes, and stops working after five
  wrong attempts. Press `n` in the `Platform` tab for a new code.
- A device becomes paired only after you approve it in the terminal; an unanswered
  request expires after two minutes.
- Each device proves itself with its own key, and Agentty stores only a digest of the
  public key. Remove a device in the `Platform` tab with `d`; its open connection closes
  at once. Keys do not expire, so remove a device you no longer control. Agentty keeps
  its own instance key in its database; removing that key unpairs every device.
- Signing in to a platform grants no device any access, and Agentty never sends the
  platform's access token to the relay or to a device.
- A device reaches only the projects in `Projects` and the project the terminal has
  open, and only the sessions their lists show: active sessions and the archived ones
  the list shows. Agentty answers a request for any other project or session as if it
  did not exist, checking again as it serves the request, so a project that leaves
  `Projects` is out of reach at once. Which project the terminal has open does not
  change what a device reaches.
- A device that publishes a session pushes it to the branch it was published to before,
  or under the default name the first time, and opens or refreshes its pull request with
  this computer's Git and forge credentials; it cannot choose a branch name. See
  [Forge Authentication](@/docs/usage/forge-authentication.md) for what publishing
  needs.
- A device merges a pull request only while Agentty shows it ready or ready with bypass,
  and Agentty checks GitHub again first. It bypasses branch protections only when the
  device asks for a bypass and the pull request is ready with bypass; a request without
  one never bypasses.
- Agentty accepts no inbound connections: it reaches devices only through the relay of
  the platform it is signed in to.

## Limitations

<a id="usage-remote-control-limitations"></a>

- Remote control works only while Agentty is open in a terminal.
- Remote control needs a platform whose relay admits this Agentty; while your account
  [waits for access](@/docs/usage/platform.md#usage-platform-waitlist), devices cannot
  reach it.
- Pairing needs an up-to-date browser, from 2025 or later.
- Safari, including every browser on iPhone and iPad, cannot yet store a device key that
  page scripts cannot read, so there the platform's page keeps the key in a weaker form,
  which a script running in the page could read.
- A project without a current Git branch, such as a detached `HEAD`, cannot take new
  sessions; a device's request for the host details or a new session then fails.
- When a device first shows a project the terminal does not have open, ahead and behind
  counts and merge conflicts appear once Agentty has checked that project, shortly
  after.
- For a project the terminal does not have open, the archive shows its first page of
  archived sessions only.
- Pull request states, and the automatic follow-ups on review comments and failed
  checks, refresh only for the project the terminal has open. Another project's pull
  requests refresh when the terminal opens it or when that project syncs.
- Two saved projects that share one repository, such as a main checkout and a linked
  worktree, are not kept apart: a background fetch for one can collide with a fetch or
  sync of the other, and is retried.
- The transcript updates when a turn finishes; live streaming output is not shown.
