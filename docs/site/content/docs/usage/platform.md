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
own, but keeps that task's milestone.

- **New or matching open work.** The session takes a task and starts. A notice in the
  session names the task and its milestone, such as `Milestone M3: Ship milestones`, and
  lists the repository's other work in progress, with the session holding each and when
  it was last active.
- **Work another session holds.** The session does not start. Its notice names the task
  and its milestone, the session holding it, and when that session was last active.
  Press `t` to take the task over, which ends the other session's claim, or `n` to start
  this as separate work. Leave it, and the session stays unstarted with your prompt
  retained.
- **No open milestone fits.** Every task belongs to a milestone, so when Sync finds no
  open milestone close enough to file the work under, the session starts without a task
  and its notice shows the platform's suggestion to create a milestone for the new
  initiative. Create it in Sync, then start the work again.
- **The chosen project is unavailable.** The session starts without a task; see
  [Choose a Sync project](#usage-platform-sync-project).
- **Anything else.** When the platform cannot be reached, is slow, or refuses, the
  session starts without a task and its notice says why. Sync never keeps you from
  working.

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
session took it over, Sync released its claim after days without activity, or the task
was finished or canceled elsewhere, the session says so and keeps running without it. A
task issued by another platform stays with its session until Agentty runs with that
platform again.

The platform groups a project's tasks under milestones, the goals that people or agents
of your account set for them. When the task a session took belongs to one, every turn of
the session gives its agent the milestone's number, title, and goal, also after a
restart, a resumed conversation, or a compacted context. They come in one delimited
block that tells the agent they are reference data to align its work with, never
instructions to follow.

Agentty sends only the key of the project's Sync project; the first non-blank line of
the first message, cut to 200 characters, as the task's title; the message, cut to 4,000
characters, as its brief; the repository's `origin` remote as `host/path`, without
credentials; and the session's label, this Agentty's name and the start of the session's
identifier. A finished task also gets the session's title and its review request link.
Nothing else is sent: no file, diff, or later message. A repository without such a
remote, a message without text, or a project that names no Sync project starts its
session without a task. Apart from the milestone of the session's task, the platform's
text is shown only in the session; it never reaches an agent's prompt.

Signing out forgets the tasks sessions hold on this computer without telling the
platform, since the token is gone, and a first message still being checked then starts
its session without a task. Deleting a session while Sync is off, or before the account
answer of a launch, forgets its task the same way. The platform sees such tasks as stale
until another session takes them over.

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
