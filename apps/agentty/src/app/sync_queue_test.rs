//! App orchestration tests for the Sync queue picker, multi-select session
//! spawning, and `409 human_input_required` popup handling.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ag_contracts::TaskContext;

use crate::app::platform_sync::SyncTicket;
use crate::app::{App, AppRuntimeEvent};
use crate::domain::setting::SettingName;
use crate::infra::platform::{
    ClaimId, MockPlatformClient, PlatformAccount, PlatformError, SyncError, SyncHumanInputGate,
    SyncQueue, SyncQueueMilestone, SyncQueueReadyItem, SyncStart, SyncTask, SyncWork,
};
use crate::presentation::app_mode::AppMode;
use crate::presentation::sync_queue_picker::SyncQueuePickerState;
use crate::test_support;

const PLATFORM_URL: &str = "https://platform.example";

fn queue_response() -> SyncQueue {
    SyncQueue {
        project: "agentty".to_string(),
        ready: vec![
            SyncQueueReadyItem {
                human_input_required: Some(SyncHumanInputGate {
                    what: "Confirm gate".to_string(),
                    when: "before_start".to_string(),
                }),
                kind: "task".to_string(),
                milestone: SyncQueueMilestone {
                    number: 25,
                    title: "Sync".to_string(),
                },
                number: 14,
                repository: Some("agentty-xyz/agentty".to_string()),
                title: "Ready item".to_string(),
                url: None,
            },
            SyncQueueReadyItem {
                human_input_required: Some(SyncHumanInputGate {
                    what: "Confirm gate".to_string(),
                    when: "before_start".to_string(),
                }),
                kind: "task".to_string(),
                milestone: SyncQueueMilestone {
                    number: 25,
                    title: "Sync".to_string(),
                },
                number: 15,
                repository: Some("agentty-xyz/agentty".to_string()),
                title: "Second item".to_string(),
                url: None,
            },
        ],
        more_in_progress: 3,
        more_blocked: 2,
        more_owner_queue: 1,
        ..SyncQueue::default()
    }
}

async fn drive_until(app: &mut App, is_done: impl Fn(&App) -> bool) {
    let wait = async {
        while !is_done(app) {
            match app.next_runtime_event().await {
                AppRuntimeEvent::App(event) => app.apply_app_events(*event).await,
                AppRuntimeEvent::Session(command) => {
                    app.apply_session_runtime_command(*command).await;
                }
            }
        }
    };

    tokio::time::timeout(Duration::from_secs(5), wait)
        .await
        .expect("the awaited state should arrive");
}

fn setup_app(
    client: MockPlatformClient,
    sync_project: Option<&str>,
    git_remote: Option<&'static str>,
) -> Pin<Box<impl Future<Output = (App, tempfile::TempDir)>>> {
    let sync_project = sync_project.map(str::to_string);
    Box::pin(async move {
        let (mut app, base_dir) = test_support::new_git_test_app().await;
        if let Some(origin) = git_remote {
            let config = base_dir.path().join(".git").join("config");
            let text = std::fs::read_to_string(&config).expect("git config");
            let text = format!("{text}[remote \"origin\"]\n\turl = {origin}\n");
            std::fs::write(&config, text).expect("git config should save");
        }
        if let Some(key) = &sync_project {
            app.services
                .db()
                .settings()
                .upsert_project_setting(app.active_project_id(), SettingName::SyncProject, key)
                .await
                .expect("save sync project");
        }
        let stored = serde_json::json!({
            "access_token": "agp_token",
            "platform_url": PLATFORM_URL,
        });
        app.services
            .db()
            .settings()
            .upsert_setting(SettingName::PlatformSignIn, &stored.to_string())
            .await
            .expect("save sign-in");
        app.enable_platform(
            Arc::new(client),
            PLATFORM_URL.to_string(),
            "Agentty on box".to_string(),
        )
        .await;
        drive_until(&mut app, |candidate| {
            candidate
                .platform
                .view()
                .account()
                .is_some_and(|account| account.login.is_some())
        })
        .await;

        (app, base_dir)
    })
}

#[tokio::test]
async fn open_queue_requires_sync_and_chosen_project() {
    // Arrange
    let mut off_client = MockPlatformClient::new();
    off_client.expect_account().returning(|_| {
        Ok(PlatformAccount {
            login: "octocat".to_string(),
            remote_control: None,
            sync: false,
        })
    });
    let (mut off_app, _dir1) = setup_app(off_client, Some("agentty"), None).await;
    let mut on_client = MockPlatformClient::new();
    on_client.expect_account().returning(|_| {
        Ok(PlatformAccount {
            login: "octocat".to_string(),
            remote_control: None,
            sync: true,
        })
    });
    let (mut no_proj_app, _dir2) = setup_app(on_client, None, None).await;

    // Act
    off_app.open_sync_queue_picker().await;
    no_proj_app.open_sync_queue_picker().await;

    // Assert
    assert!(matches!(
        &off_app.mode,
        AppMode::SyncBlockedPopup { message, .. } if message.contains("Sync enabled")
    ));
    assert!(matches!(
        &no_proj_app.mode,
        AppMode::SyncBlockedPopup { message, .. } if message.contains("Choose a Sync project")
    ));
}

fn multi_select_client(works: Arc<Mutex<Vec<SyncWork>>>) -> MockPlatformClient {
    let starts = Arc::new(Mutex::new(VecDeque::from([
        Ok(SyncStart {
            claim_id: ClaimId::new("clm_14".to_string()),
            created: false,
            in_progress: Vec::new(),
            task: SyncTask {
                context: Some(TaskContext {
                    acceptance_criteria: vec!["Shows picker".to_string()],
                    brief: "Details".to_string(),
                    depends_on: Vec::new(),
                    human_input: None,
                    links: Vec::new(),
                    number: Some(14),
                }),
                milestone: None,
                number: 14,
                project: "agentty".to_string(),
                title: "Ready item".to_string(),
                url: Some(format!("{PLATFORM_URL}/sync/projects/agentty/tasks/14")),
            },
        }),
        Err(SyncError::HumanInputRequired {
            message: Some("Approve this work?".to_string()),
            task: Box::new(SyncTask {
                context: None,
                milestone: None,
                number: 15,
                project: "agentty".to_string(),
                title: "Second item".to_string(),
                url: Some(format!("{PLATFORM_URL}/sync/projects/agentty/tasks/15")),
            }),
        }),
    ])));
    let mut client = MockPlatformClient::new();
    client.expect_account().returning(|_| {
        Ok(PlatformAccount {
            login: "octocat".to_string(),
            remote_control: None,
            sync: true,
        })
    });
    client
        .expect_sync_queue()
        .returning(|_, _, _| Ok(queue_response()));
    client.expect_start_sync_work().returning(move |_, work| {
        works.lock().expect("works").push(work.clone());
        starts.lock().expect("starts").pop_front().expect("outcome")
    });
    client
}

#[tokio::test]
async fn queue_claims_multi_select_tasks_and_surfaces_human_input_required() {
    // Arrange
    let works = Arc::new(Mutex::new(Vec::<SyncWork>::new()));
    let client = multi_select_client(Arc::clone(&works));
    let (mut app, _dir) = setup_app(
        client,
        Some("agentty"),
        Some("https://github.com/agentty-xyz/agentty.git"),
    )
    .await;

    // Act: open queue picker and wait for queue loaded
    app.open_sync_queue_picker().await;
    drive_until(&mut app, |candidate| {
        matches!(
            &candidate.mode,
            AppMode::SyncQueuePicker { picker }
                if matches!(picker.state, SyncQueuePickerState::Ready { .. })
        )
    })
    .await;

    // Toggle filter off & on, select both tasks, confirm
    app.toggle_sync_queue_repository_filter();
    drive_until(&mut app, |candidate| {
        matches!(
            &candidate.mode,
            AppMode::SyncQueuePicker { picker }
                if matches!(picker.state, SyncQueuePickerState::Ready { .. })
                    && !picker.filter_to_repository
        )
    })
    .await;
    app.toggle_sync_queue_repository_filter();
    drive_until(&mut app, |candidate| {
        matches!(
            &candidate.mode,
            AppMode::SyncQueuePicker { picker }
                if matches!(picker.state, SyncQueuePickerState::Ready { .. })
                    && picker.filter_to_repository
        )
    })
    .await;
    if let AppMode::SyncQueuePicker { picker } = &mut app.mode {
        picker.toggle_selected();
        picker.select_next();
        picker.toggle_selected();
    }
    app.confirm_sync_queue_selection().await;
    drive_until(&mut app, |candidate| {
        !matches!(candidate.mode, AppMode::SyncQueuePicker { .. })
    })
    .await;

    // Assert: task #14 spawned a session with held context; #15 showed popup
    // with URL
    assert_eq!(works.lock().expect("works").len(), 2);
    assert_eq!(works.lock().expect("works")[0].task_number, Some(14));
    assert_eq!(works.lock().expect("works")[1].task_number, Some(15));
    assert!(matches!(
        &app.mode,
        AppMode::SyncBlockedPopup { message, .. }
            if message.contains("Approve this work?")
                && message.contains("tasks/15")
    ));
    let tasks = app.services.db().platform_tasks();
    assert_eq!(app.sessions.sessions().len(), 1);
    let session_id = app.sessions.sessions()[0].id.clone();
    let row = tasks
        .load_platform_task(session_id.as_str())
        .await
        .expect("row")
        .expect("row exists");
    assert_eq!(row.task_number, Some(14));
    assert!(row.task_context.is_some());
}

#[tokio::test]
async fn queue_load_failure_disables_sync_or_displays_error() {
    // Arrange
    let mut client = MockPlatformClient::new();
    client.expect_account().returning(|_| {
        Ok(PlatformAccount {
            login: "octocat".to_string(),
            remote_control: None,
            sync: true,
        })
    });
    client
        .expect_sync_queue()
        .returning(|_, _, _| Err(SyncError::Failed(PlatformError::Unreachable)));
    let (mut app, _dir) = setup_app(client, Some("agentty"), None).await;

    // Act
    app.open_sync_queue_picker().await;
    drive_until(&mut app, |candidate| {
        matches!(
            &candidate.mode,
            AppMode::SyncQueuePicker { picker }
                if matches!(picker.state, SyncQueuePickerState::Failed(_))
        )
    })
    .await;

    // Assert
    assert!(matches!(
        &app.mode,
        AppMode::SyncQueuePicker { picker }
            if matches!(&picker.state, SyncQueuePickerState::Failed(msg) if msg.contains("Could not load"))
    ));
}

fn account_client(sync: bool, queue: Result<SyncQueue, SyncError>) -> MockPlatformClient {
    let mut client = MockPlatformClient::new();
    client.expect_account().returning(move |_| {
        Ok(PlatformAccount {
            login: "octocat".to_string(),
            remote_control: None,
            sync,
        })
    });
    client
        .expect_sync_queue()
        .returning(move |_, _, _| queue.clone());
    client
}

#[tokio::test]
async fn queue_picker_guards_missing_remote_and_sync_disabled_load() {
    // Arrange: signed-out/disabled Sync ignores filter, confirm, and outside
    // close
    let (mut off_app, _dir1) = setup_app(
        account_client(false, Ok(SyncQueue::default())),
        Some("agentty"),
        None,
    )
    .await;
    off_app.toggle_sync_queue_repository_filter();
    off_app.confirm_sync_queue_selection().await;
    off_app.close_sync_queue_picker();
    assert!(matches!(off_app.mode, AppMode::List));

    // Empty queue without git remote exercises filter/confirm/stale-loaded
    // guards
    let (mut empty_app, _dir2) = setup_app(
        account_client(true, Ok(SyncQueue::default())),
        Some("agentty"),
        None,
    )
    .await;
    empty_app.toggle_sync_queue_repository_filter();
    empty_app.confirm_sync_queue_selection().await;
    let ticket = empty_app.platform.sync_access().expect("sync").ticket;
    empty_app.apply_sync_queue_loaded(999, ticket, Ok(SyncQueue::default()));
    empty_app.open_sync_queue_picker().await;
    let loading_req = match &empty_app.mode {
        AppMode::SyncQueuePicker { picker } => picker.request_id,
        _ => 0,
    };
    empty_app.apply_sync_queue_loaded(999, ticket, Ok(SyncQueue::default()));
    empty_app.apply_sync_queue_loaded(
        loading_req,
        SyncTicket {
            sign_in: ticket.sign_in + 1,
            ..ticket
        },
        Ok(SyncQueue::default()),
    );
    empty_app.close_sync_queue_picker();
    empty_app.open_sync_queue_picker().await;
    drive_until(&mut empty_app, |candidate| {
        matches!(
            &candidate.mode,
            AppMode::SyncQueuePicker { picker }
                if matches!(picker.state, SyncQueuePickerState::Ready { .. })
        )
    })
    .await;
    empty_app.toggle_sync_queue_repository_filter();
    empty_app.confirm_sync_queue_selection().await;
    assert!(matches!(empty_app.mode, AppMode::SyncQueuePicker { .. }));

    // Non-empty queue without origin remote fails confirm with clear message
    let (mut no_remote_app, _dir3) = setup_app(
        account_client(true, Ok(queue_response())),
        Some("agentty"),
        None,
    )
    .await;
    no_remote_app.open_sync_queue_picker().await;
    drive_until(&mut no_remote_app, |candidate| {
        matches!(
            &candidate.mode,
            AppMode::SyncQueuePicker { picker }
                if matches!(picker.state, SyncQueuePickerState::Ready { .. })
        )
    })
    .await;
    no_remote_app.confirm_sync_queue_selection().await;
    assert!(matches!(
        &no_remote_app.mode,
        AppMode::SyncQueuePicker { picker }
            if matches!(&picker.state, SyncQueuePickerState::Failed(msg) if msg.contains("origin remote"))
    ));

    // SyncDisabled on queue load disables Sync and shows SYNC_OFF
    let (mut disabled_app, _dir4) = setup_app(
        account_client(true, Err(SyncError::SyncDisabled)),
        Some("agentty"),
        None,
    )
    .await;
    disabled_app.open_sync_queue_picker().await;
    drive_until(&mut disabled_app, |candidate| {
        matches!(
            &candidate.mode,
            AppMode::SyncQueuePicker { picker }
                if matches!(picker.state, SyncQueuePickerState::Failed(_))
        )
    })
    .await;
    assert!(disabled_app.platform.sync_access().is_none());
}

fn claim_start(number: u64) -> SyncStart {
    SyncStart {
        claim_id: ClaimId::new(format!("clm_{number}")),
        created: false,
        in_progress: Vec::new(),
        task: SyncTask {
            context: None,
            milestone: None,
            number,
            project: "agentty".to_string(),
            title: format!("Task #{number}"),
            url: None,
        },
    }
}

fn claiming_picker(project_id: i64) -> crate::presentation::sync_queue_picker::SyncQueuePicker {
    let mut picker = crate::presentation::sync_queue_picker::SyncQueuePicker::loading(
        10,
        project_id,
        "agentty".to_string(),
        "agentty".to_string(),
        None,
        false,
    );
    picker.start_claiming(11, 1);
    picker
}

#[tokio::test]
async fn queue_claim_handles_stale_ticket_spawn_error_and_clean_success() {
    // Arrange
    let released = Arc::new(Mutex::new(Vec::<(u64, String)>::new()));
    let released_capture = Arc::clone(&released);
    let mut client = account_client(true, Ok(queue_response()));
    client
        .expect_release_sync_task()
        .returning(move |_, task_ref, claim_id| {
            released_capture
                .lock()
                .expect("released")
                .push((task_ref.number, claim_id.expose().to_string()));
            Ok(())
        });
    let (mut app, _dir) = setup_app(client, Some("agentty"), None).await;
    let project_id = app.active_project_id();
    let ticket = app.platform.sync_access().expect("sync").ticket;
    app.apply_sync_queue_claimed(1, project_id, ticket, vec![(19, Ok(claim_start(19)))])
        .await;
    app.apply_sync_queue_claimed(
        1,
        project_id,
        SyncTicket {
            sign_in: ticket.sign_in + 1,
            ..ticket
        },
        Vec::new(),
    )
    .await;

    // Stale ticket while claiming opens blocked popup without releasing
    let picker = claiming_picker(project_id);
    app.mode = AppMode::SyncQueuePicker {
        picker: Box::new(picker.clone()),
    };
    app.apply_sync_queue_claimed(
        11,
        project_id,
        SyncTicket {
            sign_in: ticket.sign_in + 1,
            ..ticket
        },
        Vec::new(),
    )
    .await;
    assert!(matches!(app.mode, AppMode::SyncBlockedPopup { .. }));

    // Spawn error releases Ok(start) and reports failures in blocked popup
    app.mode = AppMode::SyncQueuePicker {
        picker: Box::new(picker.clone()),
    };
    app.apply_sync_queue_claimed(
        11,
        999_999,
        ticket,
        vec![
            (14, Ok(claim_start(14))),
            (15, Err(SyncError::Failed(PlatformError::Unreachable))),
            (16, Err(SyncError::SyncDisabled)),
        ],
    )
    .await;
    assert!(matches!(
        &app.mode,
        AppMode::SyncBlockedPopup { message, .. }
            if message.contains("Task #14")
                && message.contains("Task #15")
                && message.contains("Task #16")
    ));
    assert!(app.platform.sync_access().is_none());
    tokio::time::timeout(Duration::from_secs(5), async {
        while released.lock().expect("released").len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("claimed tasks should release");
    assert_eq!(
        released.lock().expect("released").as_slice(),
        &[(19, "clm_19".to_string()), (14, "clm_14".to_string())]
    );

    // All-success outcome on valid project returns to AppMode::List
    let (mut ok_app, _dir2) = setup_app(
        account_client(true, Ok(queue_response())),
        Some("agentty"),
        None,
    )
    .await;
    let ok_project = ok_app.active_project_id();
    let ok_ticket = ok_app.platform.sync_access().expect("sync").ticket;
    ok_app.mode = AppMode::SyncQueuePicker {
        picker: Box::new(picker),
    };
    ok_app
        .apply_sync_queue_claimed(11, ok_project, ok_ticket, vec![(14, Ok(claim_start(14)))])
        .await;
    assert!(matches!(ok_app.mode, AppMode::List));
    assert_eq!(ok_app.sessions.sessions().len(), 1);
}

#[tokio::test]
async fn queue_claim_releases_tasks_if_sync_is_disabled_mid_claim_and_sums_overflow_counts() {
    // Arrange
    let released = Arc::new(Mutex::new(Vec::<(u64, String)>::new()));
    let released_capture = Arc::clone(&released);
    let mut client = account_client(true, Ok(queue_response()));
    client
        .expect_release_sync_task()
        .returning(move |_, task_ref, claim_id| {
            released_capture
                .lock()
                .expect("released")
                .push((task_ref.number, claim_id.expose().to_string()));
            Ok(())
        });
    let (mut app, _dir) = setup_app(client, Some("agentty"), None).await;
    let project_id = app.active_project_id();
    let ticket = app.platform.sync_access().expect("sync").ticket;
    let picker = claiming_picker(project_id);
    app.mode = AppMode::SyncQueuePicker {
        picker: Box::new(picker),
    };
    app.platform.disable_sync(ticket);

    // Act
    app.apply_sync_queue_claimed(11, project_id, ticket, vec![(21, Ok(claim_start(21)))])
        .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while released.lock().expect("released").is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("claimed task should release when Sync turns off");

    // Assert
    assert!(matches!(
        &app.mode,
        AppMode::SyncBlockedPopup { message, .. } if message.contains("no longer offers Sync")
    ));
    assert_eq!(
        released.lock().expect("released").as_slice(),
        &[(21, "clm_21".to_string())]
    );
    let summary = super::queue_summary(queue_response());
    assert_eq!(summary.in_progress_count, 3);
    assert_eq!(summary.blocked_count, 2);
    assert_eq!(summary.owner_queue_count, 1);
}
