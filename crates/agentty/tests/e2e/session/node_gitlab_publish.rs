//! Publish node branches to a GitLab remote, against a fake forge on this
//! machine.
//!
//! The fake forge is a bare repository the session's `origin` is routed to
//! and a `glab` stand-in that serves the version checks, the lookup of a
//! node's merge requests, the creation of a draft, and its reading. Two
//! independent nodes finished in worktrees of their own, and the user allowed
//! publishing to the GitLab project `origin` names, so the host pushes both
//! branches and opens one draft merge request for each.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use testty::assertion;
use testty::region::Region;

use super::execution_graph::{
    SESSION, git_quietly, install_claude_stub, launch_restored_calls, seed_claude_worktree_session,
    standalone_graph,
};
use super::fixture::{E2eResult, run_git_stdout, write_glab_stand_in};
use super::node_base_merged::{GRAPH, complete_node, node, node_folder};
use super::node_check_fixer::{Seed, record_session_publishing_to};
use crate::common::{self, BuilderEnv, FeatureTest};

/// The SSH address of the GitLab project `origin` names.
const GITLAB_ADDRESS: &str = "git@gitlab.com:group/project.git";

/// The fake forge of one scenario, in a directory of its own.
pub(super) struct FakeForge {
    /// Directory holding the bare repository and the forge's notes.
    directory: tempfile::TempDir,
}

impl FakeForge {
    /// An empty fake forge.
    pub(super) fn new() -> std::io::Result<Arc<Self>> {
        Ok(Arc::new(Self {
            directory: tempfile::TempDir::new()?,
        }))
    }

    /// The bare repository standing in for the forge's.
    pub(super) fn bare(&self) -> PathBuf {
        self.directory.path().join("forge.git")
    }

    /// The commit a branch points at on the forge.
    pub(super) fn tip(&self, branch: &str) -> Result<String, Box<dyn std::error::Error>> {
        run_git_stdout(
            &self.bare(),
            &["rev-parse", &format!("refs/heads/{branch}")],
        )
    }

    /// The folder the forge's `glab` keeps the merge requests it opened in.
    pub(super) fn state(&self) -> PathBuf {
        self.directory.path().join("glab-state")
    }

    /// Where the forge's `glab` logs the arguments of each merge request it
    /// created.
    pub(super) fn create_log(&self) -> PathBuf {
        self.directory.path().join("glab-create.log")
    }
}

/// How the session of [`seed_unpublished_nodes`] starts.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Start {
    /// The user allowed publishing to the GitLab project.
    Allowed,
    /// The user was not asked yet.
    Undecided,
    /// The user allowed it, and an earlier run pushed `api` and opened its
    /// merge request without recording it, as a crash between the two does.
    OpenedBeforeRestart,
}

/// Seeds the completed graph `stack-graph` whose independent writers `api`
/// and `ui` committed in worktrees of their own, in a session whose remote is
/// the GitLab project `origin` names; `start` says what the user decided.
pub(super) async fn seed_unpublished_nodes(
    env: &BuilderEnv,
    forge: &FakeForge,
    start: Start,
) -> E2eResult {
    let database = seed_claude_worktree_session(env).await?;
    let bare = forge.bare();
    let bare_text = bare.to_str().ok_or("UTF-8 forge path")?;
    route_origin_to_forge(env, forge)?;
    if start == Start::Undecided {
        // The remote the host recorded and the identity of the user's own
        // Git configuration, which the question names.
        database
            .sessions()
            .record_session_remote(
                SESSION,
                &agentty::infra::db::SessionRemote {
                    fetch_url: GITLAB_ADDRESS.into(),
                    push_urls: vec![GITLAB_ADDRESS.into()],
                },
                Some(1_700_000_000),
            )
            .await?;
        std::fs::write(
            env.home_dir.join(".gitconfig"),
            "[user]\n\tname = Test\n\temail = test@test.com\n",
        )?;
    } else {
        record_session_publishing_to(
            &database,
            Seed::Red,
            (GITLAB_ADDRESS, "https://gitlab.com/group/project"),
        )
        .await?;
    }
    let graph = standalone_graph(GRAPH, &["api", "ui"])?;
    launch_restored_calls(&database, &graph).await?;
    let main = run_git_stdout(&env.workdir, &["rev-parse", "main"])?;
    for node_id in ["api", "ui"] {
        complete_node(env, &database, (&graph.id, graph.revision), node_id, &main).await?;
    }
    install_fake_glab(env, forge)?;
    if start == Start::OpenedBeforeRestart {
        open_api_before_the_restart(env, forge, bare_text)?;
    }

    install_claude_stub(
        env,
        r#"#!/bin/sh
if [ "$1" = "update" ]; then exit 0; fi
if [ "$1" = "--version" ]; then printf 'claude 0.0.0-test\n'; exit 0; fi
IFS= read -r prompt
printf '%s\n' '{"type":"system","subtype":"init"}'
printf '%s\n' '{"type":"result","subtype":"success","result":"{\"answer\":\"Done.\"}","usage":{"input_tokens":5,"output_tokens":9}}'
"#,
    )
}

/// Gives the project the bare repository of `forge` as its `origin`, at the
/// GitLab project's address, holding `main`.
pub(super) fn route_origin_to_forge(env: &BuilderEnv, forge: &FakeForge) -> E2eResult {
    let bare = forge.bare();
    let bare_text = bare.to_str().ok_or("UTF-8 forge path")?;
    git_quietly(
        &env.workdir,
        &["init", "-q", "--bare", "-b", "main", bare_text],
    )?;
    git_quietly(&env.workdir, &["push", "-q", bare_text, "main:main"])?;
    git_quietly(&env.workdir, &["remote", "add", "origin", GITLAB_ADDRESS])?;
    env.route_origin_to(&env.workdir, GITLAB_ADDRESS, &bare)?;

    Ok(())
}

/// Lets the session publish to the GitLab project `origin` names, as a user
/// who answered yes to the question.
pub(super) async fn allow_publishing_to_gitlab(env: &BuilderEnv) -> E2eResult {
    let database = common::open_database(env).await?;

    record_session_publishing_to(
        &database,
        Seed::Red,
        (GITLAB_ADDRESS, "https://gitlab.com/group/project"),
    )
    .await
}

/// Pushes `api`'s branch to the forge and has the forge hold its merge request
/// `!1`, which nothing recorded.
fn open_api_before_the_restart(env: &BuilderEnv, forge: &FakeForge, bare_text: &str) -> E2eResult {
    let branch = node("api").branch();
    git_quietly(
        &node_folder(env, "api"),
        &[
            "push",
            "-q",
            bare_text,
            &format!("HEAD:refs/heads/{branch}"),
        ],
    )?;
    let state = forge.state();
    let key = branch.replace('/', "_");
    std::fs::write(state.join("count"), "1\n")?;
    std::fs::write(state.join(format!("branch-{key}")), "1\nAdd api\n")?;
    std::fs::write(state.join("iid-1"), format!("{branch}\nAdd api\n"))?;

    Ok(())
}

/// Installs the `glab` of `forge`: GitLab 18.1.1 and `glab` 1.140.0, no
/// merge request for a branch until one is created, and each creation
/// numbered in turn, logged, and then readable with its branch's tip on the
/// forge. Every other call fails.
pub(super) fn install_fake_glab(env: &BuilderEnv, forge: &FakeForge) -> E2eResult {
    let quote = |path: &Path| path.to_string_lossy().replace('\'', "'\"'\"'");
    std::fs::create_dir_all(forge.state())?;
    let glab_path = env.stub_bin.join("glab");
    write_glab_stand_in(
        &glab_path,
        format!(
            r#"#!/bin/sh
state='{state}'
tip() {{ git --git-dir='{bare}' rev-parse --verify -q "refs/heads/$1"; }}
entry() {{
  printf '{{"draft":true,"iid":%s,"merged_at":null,"sha":"%s","state":"opened","target_branch":"main","title":"%s","target_project_id":1,"source_project_id":1,"source_branch":"%s","detailed_merge_status":"mergeable","merge_status":"can_be_merged","description":"","web_url":"https://gitlab.com/group/project/-/merge_requests/%s"}}' "$1" "$(tip "$2")" "$3" "$2" "$1"
}}
case "$*" in
  "auth status"*) exit 0 ;;
  "version") echo "glab 1.140.0 (2026-11-01)" ;;
  "api --hostname gitlab.com /version") printf '{{"version":"18.1.1-ee","revision":"abc"}}\n' ;;
  "api --hostname gitlab.com /projects/group%2Fproject/merge_requests?source_branch="*)
    branch=$(printf '%s' "$4" | sed 's/.*source_branch=\([^&]*\)&.*/\1/; s/%2F/\//g')
    key=$(printf '%s' "$branch" | tr '/' '_')
    if [ -e "$state/branch-$key" ]; then
      iid=$(sed -n 1p "$state/branch-$key")
      printf '['; entry "$iid" "$branch" "$(sed -n 2p "$state/branch-$key")"; printf ']\n'
    else
      echo '[]'
    fi
    ;;
  "mr create "*)
    printf '%s\n' "$*" >> '{creates}'
    while [ $# -gt 0 ]; do
      case "$1" in
        --source-branch) branch=$2; shift ;;
        --title) title=$2; shift ;;
      esac
      shift
    done
    iid=$(( $(cat "$state/count" 2>/dev/null || echo 0) + 1 ))
    echo "$iid" > "$state/count"
    printf '%s\n%s\n' "$iid" "$title" > "$state/branch-$(printf '%s' "$branch" | tr '/' '_')"
    printf '%s\n%s\n' "$branch" "$title" > "$state/iid-$iid"
    echo "https://gitlab.com/group/project/-/merge_requests/$iid"
    ;;
  "mr view "*)
    iid=$3
    entry "$iid" "$(sed -n 1p "$state/iid-$iid")" "$(sed -n 2p "$state/iid-$iid")"
    echo
    ;;
  *)
    echo "unexpected glab invocation: $*" >&2
    exit 1
    ;;
esac
"#,
            state = quote(&forge.state()),
            bare = quote(&forge.bare()),
            creates = quote(&forge.create_log()),
        ),
    )?;
    std::fs::set_permissions(&glab_path, std::fs::Permissions::from_mode(0o750))?;

    Ok(())
}

/// Two finished nodes of a session that may publish to GitLab each get their
/// branch pushed and a draft merge request that keeps its source branch:
/// the chat opens two drafts with their GitLab addresses, and the forge holds
/// both branches.
#[tokio::test]
async fn finished_nodes_are_published_as_draft_merge_requests_on_gitlab() -> E2eResult {
    // Arrange
    let forge = FakeForge::new()?;
    let seeded = Arc::clone(&forge);
    let checked = Arc::clone(&forge);
    FeatureTest::new("finished_nodes_are_published_on_gitlab")
        .with_git()
        .with_terminal_size(180, 40)
        .setup(move |env| {
            Box::pin(async move { seed_unpublished_nodes(env, &seeded, Start::Allowed).await })
        })
        .run(
            |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Graph controls", 5000)
                    .compose(&common::open_selected_session_view())
                    .wait_for_text("Opened draft !1 for node", 30000)
                    .wait_for_text("Opened draft !2 for node", 30000)
                    .capture_labeled("opened", "The chat says both merge requests were opened")
            },
            move |_, report| {
                Box::pin(async move {
                    // Assert
                    let opened = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(opened.cols(), opened.rows());
                    for expected in [
                        "https://gitlab.com/group/project/-/merge_requests/1",
                        "https://gitlab.com/group/project/-/merge_requests/2",
                    ] {
                        assertion::assert_text_in_region(&opened, expected, &full);
                    }
                    for node_id in ["api", "ui"] {
                        let branch = node(node_id).branch();
                        assert!(
                            checked.tip(&branch).is_ok(),
                            "the forge holds the branch of node {node_id}"
                        );
                    }
                    let created =
                        std::fs::read_to_string(checked.create_log()).expect("a creation log");
                    let creations = created
                        .split("mr create ")
                        .filter(|creation| !creation.is_empty())
                        .collect::<Vec<_>>();
                    assert_eq!(creations.len(), 2, "{created}");
                    for creation in creations {
                        assert!(creation.contains(" --draft "), "{creation}");
                        assert!(
                            creation.contains(" --remove-source-branch=false"),
                            "{creation}"
                        );
                    }
                })
            },
        )
        .await?;

    Ok(())
}
