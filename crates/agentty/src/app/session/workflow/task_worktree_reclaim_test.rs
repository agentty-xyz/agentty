//! Freeing worktree space against real throwaway repositories: what the
//! confirmation lists, and that confirming removes only listed directories
//! that still match, of this session's parked worktrees.

use std::path::Path;

use super::super::task_worktree::tests::{Fixture, SESSION, git_in};
use super::super::task_worktree_removal::tests::{claim, ready, standalone_graph};
use super::RECLAIM_MIN_BYTES;
use crate::app::SessionManager;
use crate::domain::graph_resource::ReclaimOffer;

#[tokio::test]
async fn only_large_tracked_rule_directories_of_parked_clean_worktrees_are_offered() {
    // Arrange: `api` holds build output its tracked `.gitignore` names, a
    // small cache, and a directory only per-clone excludes ignore; `ui`
    // ignores only through per-clone excludes; `docs` holds an untracked
    // note; `web` still runs.
    let fixture = Fixture::new(None).await;
    let api = ready(&fixture, "api").await;
    ignore_build_output(&fixture.folder(&api));
    write_bytes(
        &fixture.folder(&api).join("target/app"),
        2 * RECLAIM_MIN_BYTES,
    );
    write_bytes(&fixture.folder(&api).join("node_modules/small"), 1024);
    std::fs::write(
        fixture.repository.join(".git/info/exclude"),
        "local/\n.env/\n",
    )
    .expect("per-clone rules");
    write_bytes(
        &fixture.folder(&api).join(".env/secret"),
        2 * RECLAIM_MIN_BYTES,
    );
    let ui = ready(&fixture, "ui").await;
    write_bytes(
        &fixture.folder(&ui).join("local/data.db"),
        2 * RECLAIM_MIN_BYTES,
    );
    let docs = ready(&fixture, "docs").await;
    ignore_build_output(&fixture.folder(&docs));
    write_bytes(
        &fixture.folder(&docs).join("target/app"),
        2 * RECLAIM_MIN_BYTES,
    );
    std::fs::write(fixture.folder(&docs).join("note.md"), "note").expect("untracked note");
    let graph = standalone_graph(&["web"]);
    fixture
        .services
        .db()
        .graphs()
        .save_graph(&graph, None)
        .await
        .expect("graph");
    claim(&fixture, &graph, "web").await;
    let web = super::super::task_worktree::tests::worktree("web");
    ignore_build_output(&fixture.folder(&web));
    write_bytes(
        &fixture.folder(&web).join("target/app"),
        2 * RECLAIM_MIN_BYTES,
    );

    // Act
    let offer = SessionManager::reclaim_offer(&fixture.services, SESSION).await;

    // Assert
    assert_eq!(
        offer.targets.len(),
        1,
        "only one worktree is parked and clean"
    );
    assert_eq!(offer.targets[0].worktree, api);
    let paths = offer.targets[0]
        .directories
        .iter()
        .map(|directory| directory.path.as_str())
        .collect::<Vec<_>>();
    assert_eq!(paths, ["target/"]);
    assert!(offer.total().bytes >= 2 * RECLAIM_MIN_BYTES);
    assert!(offer.listing().contains("  target/ 2 MiB"));
    assert!(fixture.folder(&api).join(".env/secret").exists());
}

#[tokio::test]
async fn confirming_removes_only_listed_directories_that_still_match() {
    // Arrange: `api` holds `target/`, `.build/` with a repository deep
    // inside, and `node_modules/` with a bare one; `ui` holds `target/`.
    // After the listing, `dist/` appears in `api` and `ui` gains an
    // untracked note.
    let fixture = Fixture::new(None).await;
    let api = ready(&fixture, "api").await;
    let folder = fixture.folder(&api);
    ignore_build_output(&folder);
    write_bytes(&folder.join("target/app"), 2 * RECLAIM_MIN_BYTES);
    write_bytes(
        &folder.join(".build/checkouts/dep/lib.bin"),
        2 * RECLAIM_MIN_BYTES,
    );
    git_in(&folder.join(".build/checkouts/dep"), &["init", "-q"]);
    write_bytes(
        &folder.join("node_modules/pkg/index.js"),
        2 * RECLAIM_MIN_BYTES,
    );
    git_in(
        &folder.join("node_modules"),
        &["init", "-q", "--bare", "mirror.git"],
    );
    let ui = ready(&fixture, "ui").await;
    ignore_build_output(&fixture.folder(&ui));
    write_bytes(
        &fixture.folder(&ui).join("target/app"),
        2 * RECLAIM_MIN_BYTES,
    );
    let offer = SessionManager::reclaim_offer(&fixture.services, SESSION).await;
    write_bytes(&folder.join("dist/bundle.js"), 2 * RECLAIM_MIN_BYTES);
    std::fs::write(fixture.folder(&ui).join("note.md"), "note").expect("ui changed");
    let wake = fixture.services.graph_wake.subscribe();

    // Act
    SessionManager::spawn_reclaim(&fixture.services, SESSION, offer.clone(), None);
    fixture.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert_eq!(offer.targets.len(), 2);
    let offered = offer.targets[0]
        .directories
        .iter()
        .map(|directory| directory.path.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        offered,
        ["target/"],
        "directories holding repositories are not offered"
    );
    assert!(
        folder.join("node_modules/mirror.git/HEAD").exists(),
        "a bare repository stays"
    );
    assert!(!folder.join("target").exists(), "a listed directory goes");
    assert!(
        folder.join("dist/bundle.js").exists(),
        "an unlisted one stays"
    );
    assert!(
        folder.join(".build/checkouts/dep/lib.bin").exists(),
        "a nested repository stays"
    );
    assert!(
        fixture.folder(&ui).join("target/app").exists(),
        "a changed worktree stays"
    );
    let notices = fixture.notices();
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains("Freed 2 MiB in")
                && notice.trim_end().ends_with(": target/")),
        "the chat names what went"
    );
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains("it changed since you looked")),
        "the chat names what stayed"
    );
    assert!(
        wake.has_changed().expect("wake channel"),
        "graphs wake once space is freed"
    );
}

#[tokio::test]
async fn freeing_stops_once_there_is_room_and_never_leaves_its_session() {
    // Arrange: an offer of `api`, with another session's worktree slipped
    // in; the volume already has the room a node needs.
    let fixture = Fixture::new(None).await;
    let api = ready(&fixture, "api").await;
    ignore_build_output(&fixture.folder(&api));
    write_bytes(
        &fixture.folder(&api).join("target/app"),
        2 * RECLAIM_MIN_BYTES,
    );
    let mut offer = SessionManager::reclaim_offer(&fixture.services, SESSION).await;
    let mut foreign = offer.targets[0].clone();
    foreign.worktree.session_id = "other-session".into();
    offer.targets.insert(0, foreign);
    let wake = fixture.services.graph_wake.subscribe();

    // Act: first with room already, then with a node holding the Env.
    SessionManager::spawn_reclaim(&fixture.services, SESSION, offer.clone(), Some(0));
    fixture.services.wait_for_cleanup_tasks(None).await;
    let held = fixture
        .services
        .graph_resources
        .environment(&ag_session::EnvId::TaskWorktree(api.clone()))
        .write_owned()
        .await;
    SessionManager::spawn_reclaim(&fixture.services, SESSION, offer, Some(u64::MAX));
    fixture.services.wait_for_cleanup_tasks(None).await;
    drop(held);

    // Assert
    assert!(fixture.folder(&api).join("target/app").exists());
    assert!(!wake.has_changed().expect("wake channel"), "nothing went");
    let notices = fixture.notices();
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains("Deleted nothing: the volume already has the room")),
        "the chat says there was room"
    );
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains("a node works in it")),
        "a worktree in use stays"
    );
    assert!(ReclaimOffer::default().is_empty());
}

/// Commits a `.gitignore` in `folder` that ignores `target/`, `.build/`,
/// `dist/` and `node_modules/`.
fn ignore_build_output(folder: &Path) {
    std::fs::write(
        folder.join(".gitignore"),
        "target/\n.build/\ndist/\nnode_modules/\n",
    )
    .expect("ignore rules");
    git_in(folder, &["add", ".gitignore"]);
    git_in(folder, &["commit", "-q", "-m", "Ignore build output"]);
}

/// Writes `bytes` zero bytes at `path`, creating its parents.
fn write_bytes(path: &Path, bytes: u64) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("parents");
    std::fs::write(path, vec![0_u8; usize::try_from(bytes).expect("size")]).expect("file");
}

#[tokio::test]
async fn freeing_never_touches_another_sessions_worktree_even_when_listed() {
    // Arrange: another session of the project keeps a parked worktree with
    // build output, which an offer for this session names.
    let fixture = Fixture::new(None).await;
    let project_id = fixture
        .services
        .db()
        .sessions()
        .load_session(SESSION)
        .await
        .expect("session")
        .expect("row")
        .project_id
        .expect("project");
    let other_session = "b2c3d4e5-other";
    fixture
        .services
        .db()
        .sessions()
        .insert_session(other_session, "gpt-6.1-sol", "main", "Review", project_id)
        .await
        .expect("other session");
    let other = ag_session::TaskWorktreeId::for_node(&other_session.into(), "graph", "api");
    fixture
        .services
        .db()
        .task_worktrees()
        .reserve_task_worktree(
            &other,
            &crate::infra::db::TaskWorktreeOwner {
                graph_id: "graph".into(),
                node_id: "api".into(),
            },
            "main",
        )
        .await
        .expect("reservation");
    fixture.prepare(&other, "api").await.expect("created");
    ignore_build_output(&fixture.folder(&other));
    write_bytes(
        &fixture.folder(&other).join("target/app"),
        2 * RECLAIM_MIN_BYTES,
    );
    let foreign = SessionManager::reclaim_offer(&fixture.services, other_session).await;

    // Act
    SessionManager::spawn_reclaim(&fixture.services, SESSION, foreign.clone(), None);
    fixture.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert_eq!(
        foreign.targets.len(),
        1,
        "the other session's worktree is parked"
    );
    assert!(
        fixture.folder(&other).join("target/app").exists(),
        "another session's worktree stays"
    );
}
