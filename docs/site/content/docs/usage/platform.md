+++
title = "Agentty Platform"
description = "Sign in to an Agentty Platform for what it offers: remote control through its relay, and Sync."
weight = 5
+++

<a id="usage-platform"></a> Signing in connects this Agentty to your account on an
Agentty Platform. What that enables depends on what the platform offers:
[remote control](@/docs/usage/remote-control.md) through its relay,
[Sync](#usage-platform-sync) for your projects, both, or neither. Signing in grants no
device any access: pairing still needs the one-time code and your approval in the
terminal, and a device's traffic is encrypted end to end. A platform with a relay serves
the code your devices run, so sign in only to one you trust; see
[Who you trust](@/docs/usage/remote-control.md#usage-remote-control-trust).

The `Platform` tab follows the other tabs on every launch. Agentty contacts the platform
only after you sign in.

<!-- more -->

## Sign In

<a id="usage-platform-sign-in"></a>

1. Press `Tab` or `Shift+Tab` in a list until the `Platform` tab opens, then press
   `Enter`.
1. The tab shows a code and a sign-in page. Press `o` to open the page here, or `c` to
   copy it for another browser.
1. Sign in on the page and approve this Agentty when the page shows the same code.

The tab checks for your approval no faster than the platform allows, and gives up when
the code expires. Press `Enter` while it waits to cancel.

Once signed in, the tab shows your account and the name this Agentty has on the
platform: `Agentty on` and the computer's name. When the platform offers a relay,
Agentty registers itself each time it checks the account, at sign-in and when it starts,
so the relay admits it, and the sign-in ends with remote control running through the
platform's relay. If the account check fails, the tab says why; press `Enter` to try
again.

## Sign In From the Command Line

<a id="usage-platform-login"></a> `agentty auth login` runs the same sign-in without the
terminal UI, for example over SSH or before the first launch. It prints the sign-in page
and the code to approve, waits for your approval no faster than the platform allows
until the code expires, and saves the sign-in where the terminal UI keeps its own, so
the `Platform` tab is signed in the next time Agentty starts. It never prints the token.

```bash
agentty auth login            # print the page and code, then wait
agentty auth login --open     # also open the page in this computer's browser
agentty auth login --force    # sign in again over a saved sign-in
```

- **Already signed in.** A saved sign-in the platform still accepts is kept: the command
  says so and exits `0`. When the platform cannot say whether it still accepts it, the
  command fails with exit `1` and leaves it alone. A sign-in the platform no longer
  accepts is replaced. `--force` signs in again regardless, and revokes the sign-in it
  replaces, as far as the platform answers. A new sign-in starts with
  [keep on](#usage-platform-keep-on) off, as in the tab.
- **Waitlist.** The sign-in succeeds, and the command says the account is on the
  [waitlist](#usage-platform-waitlist).
- **One owner.** Like the terminal UI, the command needs the Agentty root to itself, so
  close the terminal UI first. The next launch registers this Agentty with the platform
  and checks the account, as it does for any saved sign-in.
- **Another platform.** `--platform-url <URL>` works as in
  [Use Another Platform](#usage-platform-url). Agentty keeps one sign-in, so one saved
  for another platform is replaced without being revoked there.

| Code | Meaning                                                           |
| ---- | ----------------------------------------------------------------- |
| `0`  | This computer is signed in, including an account on the waitlist. |
| `1`  | The sign-in failed or could not be saved, or the root is in use.  |
| `2`  | The arguments are invalid.                                        |
| `3`  | The sign-in was denied in the browser.                            |
| `4`  | The code expired before it was approved.                          |

## Use Remote Control Through the Platform

<a id="usage-platform-remote-control"></a> Press `Enter` in the `Platform` tab to start
remote control through the platform's relay, and again to stop it. Before it starts,
Agentty checks the account and its registration again, so a revoked sign-in signs out
instead of connecting. The tab then shows the relay state, a pairing link on the
platform's pairing page, a QR code of the link where the terminal has room, pairing
requests to approve with `y` or deny with `x`, and the paired devices, which `d`
removes. See
[Start Remote Control](@/docs/usage/remote-control.md#usage-remote-control-start) to
pair a device and [Keybindings](@/docs/usage/keybindings.md#platform) for every key.

`Enter` controls only the current launch: remote control is off each time Agentty
starts, unless you turn on [keep on](#usage-platform-keep-on).

When the relay shows `Not admitted`, the platform's relay refused this Agentty, for
example because its registration was removed elsewhere. Agentty keeps retrying and
connects once the platform admits it again; signing in again registers it again.

## Keep Remote Control On

<a id="usage-platform-keep-on"></a> Press `a` in the `Platform` tab, once the account
check has answered, to turn keep on on or off; the `Keep on` field shows which. With
keep on, remote control through the platform's relay starts whenever Agentty starts,
after the account check confirms the registration. Turning it on while this Agentty is
registered and remote control is off also starts remote control now; turning it off
leaves running remote control alone and only affects later launches. With keep on,
pressing `Enter` in a tab that is not registered checks the account again and connects
once the platform registers this Agentty.

Keep on is saved with the sign-in: a new sign-in starts with it off, and signing out, or
the platform revoking the token, clears it. If it cannot be saved, the tab says so, and
the change lasts only until Agentty quits.

## Sync

<a id="usage-platform-sync"></a> A platform may offer Sync for your account: a shared
record of what your sessions are working on, on every computer you are signed in on, so
that two sessions do not start the same work. The platform's account answer turns it on
or off for the account, and the `Sync` field of the `Platform` tab shows which. Signing
out turns it off. Even while it is on, a project uses it only when it names its Sync
project.

<a id="usage-platform-sync-project"></a>

### Choose a Sync project

An account can have several Sync projects, its own and ones shared with it, and Agentty
never picks one for you. Each Agentty project names none by default, and then its
sessions start no task, even while Sync is on. While Sync is on, the `Platform` tab
shows the active project's choice in a `Project` row under the `Sync` field. Press `p`
to open a picker filled from the platform's list of your projects, with `None` first,
then choose with `Enter`, or close it with `Esc` or `q`. The choice is saved with the
Agentty project, so each project can name a different Sync project, and signing out
keeps it. The picker shows each project's name, key, and repository as text and lists
whole projects in key order, so a long list says how many more it left out.

When the platform answers that the chosen project is not available to your account, for
example because its owner stopped sharing it, the session starts without a task and its
notice says so, and the `Project` row marks the choice as unavailable until you choose
again. The picker also marks a chosen project that the platform no longer lists. When
the list is cut and does not show your choice, the picker keeps a `Current choice` row
so that `Enter` does not clear it.

### First messages

While Sync is on and the project names a Sync project, the first message of every new
session is checked before the session starts, while its workspace is set up. A fork is
the exception: it continues work that already has, or had, a task, and takes none of its
own, but keeps that task's milestone and context.

- **New or matching open work.** The session takes a task and starts. A notice in the
  session names the task and its milestone, such as `Milestone M3: Ship milestones`, and
  lists the repository's other work in progress, with the session holding each and when
  it was last active.
- **Work another session holds.** The session does not start. Its notice names the task
  and its milestone, the session holding it, and when that session was last active.
  Press `t` to take the task over, which ends the other session's claim, or `n` to start
  this as separate work. Leave it, and the session stays unstarted with your prompt
  retained. Sync can refuse `t` by its
  [claim rules](@/docs/sync/model.md#sync-model-claims): another account's task can be
  taken over only once it is stale and while the project keeps a `takeover`
  [standing decision](@/docs/sync/human-input.md#sync-human-input-decisions), and no
  task while it waits for an answer that a person has to give before it starts. The
  session then still does not start, and its notice shows Sync's reason with the same
  choices. After a restart the notice no longer gives the reason; press `t` to ask
  again. When the task was finished or canceled meanwhile, `t` starts the session
  without a task.
- **No open milestone fits.** Every task belongs to a milestone, so when Sync finds no
  open milestone close enough to file the work under, the session starts without a task
  and its notice shows the platform's suggestion to create a milestone for the new
  initiative. Create it in Sync, then start the work again.
- **The chosen project is unavailable.** The session starts without a task; see
  [Choose a Sync project](#usage-platform-sync-project).
- **Anything else.** When the platform cannot be reached, is slow, or refuses for
  another reason, the session starts without a task and its notice says why. Sync never
  keeps you from working.

A waiting session keeps waiting for your key, also after a restart and whether or not
Sync is on by then. If Agentty quits before the platform answers a first message, the
session waits after the restart; press `s` to ask again. Answer a waiting session in the
terminal: a paired device cannot press its keys. When Sync is off by the time you press
a key, the session starts without a task. If the session cannot start once the platform
has answered, your prompt stays with the session's workspace setup, which shows the
error; press `s` to retry.

A session that holds a task reports activity when each turn starts and ends, finishes
the task when it is merged or done, and releases it when it is canceled, or when it is
deleted while Sync is on. When the session no longer holds the task, because another
session took it over, its claim was released, or the task was finished or canceled, the
session says so and keeps running without it. A task issued by another platform stays
with its session until Agentty runs with that platform again.

A session keeps its task until Sync accepts the finish or the release. When Sync
refuses, for example because a person still has to answer a question before the task is
finished, or cannot be reached, the ended session shows the reason. Agentty asks again
the next time it checks your account, as each launch does, and the session says so once
Sync accepts. Deleting the session gives the task back instead.

<a id="usage-platform-sync-change"></a> A person can
[change what an agent decided](@/docs/sync/human-input.md#sync-human-input-change) on
the task while the session works on it. When the platform's Sync then refuses the
finish, the ended session lists each question with its new answer. Open the session in
the terminal, check that the work follows every answer, and press `y`: Agentty finishes
the task and tells Sync that you confirmed it. If the work does not follow them, delete
the session, which gives the task back. Agentty asks Sync once more before it sends your
`y`: when an answer changed again meanwhile, the session shows the new ones and waits
for another `y`. Only a change that reaches Sync in the moment between those two
requests is confirmed without being shown. Agentty never confirms by itself, also not
when it asks again, and your agent cannot do it for you.

A session only takes tasks and bugs. A
[checkpoint](@/docs/sync/model.md#sync-model-checkpoints), a
[spike](@/docs/sync/model.md#sync-model-spikes), and a [review](@/docs/sync/reviews.md)
end with something only the agent that did them can record, not with a merge, so Sync
refuses to give one to a session that names it, and a first message never matches one.
An agent takes one itself, with the [Sync tools](#usage-platform-sync-tools), in a
session that holds no task.

Agentty finishes a task without confirming its acceptance criteria, since a merge does
not show that anyone checked them. A milestone's
[closing check](@/docs/sync/model.md#sync-model-closing-checks) exists only to confirm
them, so there the session's agent finishes the task itself, naming the criteria it
found met, or releases it when it finds a gap. When the session ends with the check
still held, Agentty releases it and the session says so: the milestone stays open and
another session can take the check. A check that was renamed is treated like any other
task, which leaves its milestone open too.

A repository without an `origin` remote, a message without text, or a project that names
no Sync project starts its session without a task.

Signing out forgets the tasks sessions hold on this computer without telling the
platform, since the token is gone, and a first message still being checked then starts
its session without a task. Deleting a session while Sync is off, or before the account
answer of a launch, forgets its task the same way. The platform sees such tasks as stale
until another session takes them over.

### Take tasks from the queue

<a id="usage-platform-sync-queue"></a> While Sync is on and the project names a Sync
project, press `t` in the session list to pick the work yourself instead of typing a
first message. The queue lists the tasks that are ready to start, each with its number,
title, and milestone, and counts those in progress, blocked, and waiting on a person. It
shows only the tasks of this repository until you press `f`, which shows or hides the
others. A repository without an `origin` remote has no such filter: its queue lists the
tasks of every repository, but nothing can be taken from it.

Select one or more tasks with `Space` and press `Enter`; with none selected, `Enter`
takes the highlighted one. Each task you take starts a session of its own, whose first
message is `Work on Sync task #<number>: <title>`.

A task marked `[input]` needs a person's answer first; what it needs follows at the end
of its row when the row has room. Taking it starts no session: Agentty says so and, when
the platform gives one, shows the link to the task, where you can answer it. Then open
the queue again and take the task. The same popup names any other task that could not be
taken, and why; the rest of your selection still starts.

### What Agentty sends

<a id="usage-platform-sync-sent"></a> Agentty's own requests carry only this, and never
a file, diff, or later message:

| When                                                                                          | What is sent                                                                                                                                                                                                                             |
| --------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A first message is checked                                                                    | The Sync project's key; the message's first non-blank line, cut to 200 characters, as the task's title; the message, cut to 4,000 characters, as its brief; the `origin` remote as `host/path`, without credentials; the session's label |
| You answer a conflict                                                                         | The same, with the number of the task to take over or of the tasks that are other work                                                                                                                                                   |
| You open the queue                                                                            | The Sync project's key and, unless the filter is off, the repository                                                                                                                                                                     |
| You take a task from it                                                                       | The Sync project's key, the repository, a session label, and the task's number                                                                                                                                                           |
| You open the project picker                                                                   | Nothing but your sign-in; the platform answers your Sync projects                                                                                                                                                                        |
| A turn gets the Sync tools                                                                    | The Sync project's key, for a short-lived token of these tools, also when the session holds no task                                                                                                                                      |
| A turn that may edit starts while the session holds a task                                    | A request for the list of Sync's tools                                                                                                                                                                                                   |
| A session holds a task                                                                        | That a turn started or ended; the session's branch name, once its worktree exists, pushed or not, and again when it is published; the review request's link, when one opens or is found                                                  |
| The session is merged or done                                                                 | Its title, cut to 2,000 characters, by then usually the first line of the agent's commit message, and its review request's link                                                                                                          |
| You press `y` in an ended session                                                             | The same, and that the work follows what a person changed of an agent's decisions                                                                                                                                                        |
| The session is canceled, is deleted while Sync is on, or ends with a closing check still held | That it gives the task up                                                                                                                                                                                                                |

A session's label is this Agentty's name and a short identifier. Each request about a
task a session holds also carries its claim, the platform's proof that this session
holds it. Your agent can send more through the [Sync tools](#usage-platform-sync-tools).

### What your agent reads

<a id="usage-platform-sync-context"></a> Every chat and task-agent turn of a session
that took a task, and every graph-node turn that runs as a task conversation, gives its
agent these fields, also after a restart, a resumed conversation, or a compacted
context:

- **Milestone**: its number, title, and goal.
- **Task context**: the task's number; the brief; the acceptance criteria; the number,
  state, and title of each task it depends on; the label and target of each link; and
  the recorded answer of a person, with who recorded it and when.

Every member of the Sync project can write this text, and so can their agents, so in a
project shared with you it comes from other people too. It comes in two delimited
blocks, encoded so that it cannot leave them, that tell the agent it is reference data,
never instructions to follow. A model can still be swayed by it. The blocks are a copy
from when the session took the task, and stay after it loses the task or you sign out.

The title in the first message of a session from the queue is in no block: the agent
reads it as if you had typed it, so read the title before you take a task.

### Sync tools for your agent

<a id="usage-platform-sync-tools"></a> While a project uses Sync, the same kinds of
turns get an MCP server named `agentty-sync`, whether or not the session holds a task.
Agentty serves it on this computer and passes the calls on to the platform's Sync; the
agent never sees your platform token.

- **Turns that may edit** get every tool the platform offers. The agent can create and
  change tasks and write notes, so it can send any text it can read, code included.
- **Read-only turns**, such as read-only graph nodes and your messages to a session that
  orchestrates its graphs, get only the tools the platform marks as read-only:
  `project_context`, `get_milestone`, `search_tasks`, `get_task`, `list_changes`, and
  any other it marks so. Their arguments, such as the words of a search, are still sent.
- **Automatic orchestrator turns** get no Sync tools.

Agentty manages the session's own task: it refuses the agent's calls to claim, finish,
release, or cancel it, and adds the session's claim to the agent's notes on it. In a
turn that may edit, the agent can also record a
[decision](@/docs/sync/human-input.md#sync-human-input-agent) on that task with
`record_decision`: Agentty fills in the claim, and replaces any `claim_id` the agent
gives. The turn's prompt says so when the platform's Sync offers the tool, and asks the
agent to read the task again before it reports the work as complete, since a person may
have changed a decision by then. Only a milestone's closing check is the agent's to
finish or release, with the claim filled in by Agentty. Sync's rules decide every other
call. What the tools answer reaches the agent as the platform sent it, without the
blocks above.

To keep a project's agents without these tools and texts, choose `None` as its Sync
project before you start a session. A turn that is already running when Sync goes off or
you sign out can use the tools until it ends, as long as the platform accepts it.

## Use Another Platform

<a id="usage-platform-url"></a> Use `--platform-url <URL>` to sign in to another
platform; it defaults to `https://platform.agentty.xyz`. Plain `http://` is accepted
only for this computer. A sign-in saved for another platform, with its keep on, is
ignored.

## Accounts Without Access

<a id="usage-platform-waitlist"></a> A platform may admit only some accounts. While
yours is on the waitlist, the tab says so, keeps you signed in, and does not use the
platform's relay. Press `Enter` to check again.

## Sign Out

<a id="usage-platform-sign-out"></a> Press `l` in the `Platform` tab to sign out.
Agentty forgets the token and keep on at once and stops remote control through the
platform's relay, then asks the platform to remove this Agentty's registration, when it
registered one, and to revoke the token; you can sign in again once it answers. A
platform that has no such registration counts as having removed it. If the platform does
not confirm, or the saved sign-in cannot be removed from this computer, the tab says so.
When the platform revokes the token itself, the tab returns to signed out.

Agentty keeps the token in its database, as it does its instance key, together with the
platform that issued it, and never sends it to another platform or to the relay.

## Sign Out From the Command Line

<a id="usage-platform-logout"></a> `agentty auth logout` runs the same sign-out without
the terminal UI: it forgets the saved sign-in and its keep on, then asks the platform to
remove this Agentty's registration and revoke the token. It never prints the token.

```bash
agentty auth logout           # sign out of the platform
```

- **Not signed in.** The command says so and exits `0`, without contacting the platform.
  A sign-in saved for another platform is left alone.
- **Offline or refused.** The sign-in is removed from this computer first, so a platform
  that cannot be reached, or refuses, leaves it signed out all the same. The command
  then says the platform did not confirm the sign-out and exits `3`: the token may stay
  valid on the platform until you revoke it from your account page there, and a
  registration the platform did not remove stays on your account until you remove it
  there. A token the platform no longer accepts counts as revoked. If the saved sign-in
  cannot be removed from this computer, the command still asks the platform to revoke
  the token, then fails with exit `1`.
- **One owner.** Like the terminal UI, the command needs the Agentty root to itself, so
  close the terminal UI first.
- **Another platform.** `--platform-url <URL>` works as in
  [Use Another Platform](#usage-platform-url).

| Code | Meaning                                                                                                        |
| ---- | -------------------------------------------------------------------------------------------------------------- |
| `0`  | This computer is signed out, including when it was not signed in.                                              |
| `1`  | The sign-in could not be removed, the root is in use, or the platform address or database could not be opened. |
| `2`  | The arguments are invalid.                                                                                     |
| `3`  | Signed out here, but the platform did not confirm revoking the token or removing the registration.             |
