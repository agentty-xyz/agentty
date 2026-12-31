+++
title = "Agentty Platform"
description = "Sign in to an Agentty Platform and connect this Agentty to your account."
weight = 5
+++

<a id="usage-platform"></a> Signing in connects this Agentty to your account on an
Agentty Platform. Agentty sends the platform nothing about your sessions.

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

The sign-in page names this Agentty `Agentty on` and the computer's name. Once signed
in, the tab shows your account. Agentty checks the account at sign-in and when it
starts; press `Enter` to check it again, for example after the platform admitted your
account. If a check fails, the tab says why.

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
  replaces, as far as the platform answers.
- **Waitlist.** The sign-in succeeds, and the command says the account is on the
  [waitlist](#usage-platform-waitlist).
- **One owner.** Like the terminal UI, the command needs the Agentty root to itself, so
  close the terminal UI first. The next launch checks the account, as it does for any
  saved sign-in.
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

## Use Another Platform

<a id="usage-platform-url"></a> Use `--platform-url <URL>` to sign in to another
platform; it defaults to `https://platform.agentty.xyz`. Plain `http://` is accepted
only for this computer. A sign-in saved for another platform is ignored.

A platform at a plain `http://` address on this computer is reached directly when a
proxy is configured, such as with `HTTP_PROXY`; every other request follows the proxy
settings of the environment.

## Accounts Without Access

<a id="usage-platform-waitlist"></a> A platform may admit only some accounts. While
yours is on the waitlist, the tab says so and keeps you signed in. Press `Enter` to
check again.

## Sign Out

<a id="usage-platform-sign-out"></a> Press `l` in the `Platform` tab to sign out.
Agentty forgets the token at once, then asks the platform to revoke it; you can sign in
again once it answers. If the platform does not confirm, or the saved sign-in cannot be
removed from this computer, the tab says so. When the platform revokes the token itself,
the tab returns to signed out.

Agentty keeps the token in its database, together with the platform that issued it, and
never sends it to another platform.

## Sign Out From the Command Line

<a id="usage-platform-logout"></a> `agentty auth logout` runs the same sign-out without
the terminal UI: it forgets the saved sign-in, then asks the platform to revoke the
token. It never prints the token.

```bash
agentty auth logout           # sign out of the platform
```

- **Not signed in.** The command says so and exits `0`, without contacting the platform.
  A sign-in saved for another platform is left alone.
- **Offline or refused.** The sign-in is removed from this computer first, so a platform
  that cannot be reached, or refuses, leaves it signed out all the same. The command
  then says the platform did not confirm the sign-out and exits `3`: the token may stay
  valid on the platform until you revoke it from your account page there. A token the
  platform no longer accepts counts as revoked. If the saved sign-in cannot be removed
  from this computer, the command still asks the platform to revoke the token, then
  fails with exit `1`.
- **One owner.** Like the terminal UI, the command needs the Agentty root to itself, so
  close the terminal UI first.
- **Another platform.** `--platform-url <URL>` works as in
  [Use Another Platform](#usage-platform-url).

| Code | Meaning                                                                                                        |
| ---- | -------------------------------------------------------------------------------------------------------------- |
| `0`  | This computer is signed out, including when it was not signed in.                                              |
| `1`  | The sign-in could not be removed, the root is in use, or the platform address or database could not be opened. |
| `2`  | The arguments are invalid.                                                                                     |
| `3`  | Signed out here, but the platform did not confirm revoking the token.                                          |
