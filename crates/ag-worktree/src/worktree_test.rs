//! Worktree record unit tests.

use std::path::PathBuf;

use crate::worktree::Worktree;

/// Returns a record at `/repo` with the lock `reason`.
fn locked(reason: &str) -> Worktree {
    Worktree {
        branch: None,
        lock: Some(reason.to_owned()),
        path: PathBuf::from("/repo"),
    }
}

#[test]
fn parses_the_porcelain_listing() {
    // Arrange
    let listing = "worktree /repo\nHEAD abc\nbranch refs/heads/main\n\nworktree \
                   /repo/.claude/worktrees/a\nHEAD def\ndetached\nlocked agent a (pid \
                   7)\n\nworktree /repo/.claude/worktrees/b\nHEAD def\nbranch \
                   refs/heads/b\nlocked\n\n";

    // Act
    let worktrees = Worktree::parse(listing);

    // Assert
    assert_eq!(
        worktrees,
        vec![
            Worktree {
                branch: Some("main".to_owned()),
                lock: None,
                path: PathBuf::from("/repo"),
            },
            Worktree {
                branch: None,
                lock: Some("agent a (pid 7)".to_owned()),
                path: PathBuf::from("/repo/.claude/worktrees/a"),
            },
            Worktree {
                branch: Some("b".to_owned()),
                lock: Some(String::new()),
                path: PathBuf::from("/repo/.claude/worktrees/b"),
            },
        ]
    );
}

#[test]
fn reads_the_pid_a_lock_names() {
    // Arrange
    let unlocked = Worktree {
        lock: None,
        ..locked("")
    };
    let locks = [
        locked("claude agent agent-a1 (pid 56934 start 1765000000)"),
        locked("pid 12"),
        locked("stupid idea, then pid 34"),
        locked("stupid 7 hand"),
        locked("kept by hand"),
        locked("pid unknown"),
        locked(""),
    ];

    // Act
    let pids = locks.map(|lock| lock.locking_pid());

    // Assert
    assert_eq!(
        pids,
        [Some(56934), Some(12), Some(34), None, None, None, None]
    );
    assert_eq!(unlocked.locking_pid(), None);
}
