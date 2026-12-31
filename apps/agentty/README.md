# Agentty (`agentty`)

> [!IMPORTANT]
>
> Development of the Agentty app has ended, and v0.26.0 is its last release: there will
> be no more updates or fixes. See the
> [Agentty repository](https://github.com/agentty-xyz/agentty) for the tools that go on.

Agentty is a terminal app that runs AI coding agents in sessions, each on its own Git
worktree branch, and shows every session's output and diff for review before you merge.

## Before you update to v0.26.0

- **Automatic updates.** Earlier versions install v0.26.0 by themselves. Start them with
  `--no-update` until you have done the steps below.
- **You cannot go back.** v0.26.0 upgrades the database in Agentty's data directory, and
  earlier versions cannot open it afterwards.
- **Deleted data cannot be restored.** The upgrade permanently deletes the saved
  platform sign-in, the paired devices, and the key that identified this installation to
  them. Older copies of the key and of the sign-in may stay in the free space of the
  database file.
- **Platform sign-in.** v0.26.0 does not revoke the platform token. Sign out before you
  update, or revoke the token from the platform's account page.
- **Sync tasks.** v0.26.0 no longer reports on Sync tasks. Finish or release the tasks
  your sessions hold before you update.

The [changelog](https://github.com/agentty-xyz/agentty/blob/main/CHANGELOG.md) names
every breaking change.
