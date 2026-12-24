//! The in-memory store: local runs and the tests of everything above the
//! port. One mutex guards everything, so each operation is one critical
//! section, and nothing survives the process.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Mutex, MutexGuard, PoisonError};

use ag_sync_types::block::{self, Change, Request as BlockRequest};
use ag_sync_types::calibration::{Closed, FORECAST_EVENT_KINDS};
use ag_sync_types::checkpoint::OpenGraph;
use ag_sync_types::decision::{self as standing, sort};
use ag_sync_types::decision_change::PersonAnswer;
use ag_sync_types::decision_record::{AgentDecision, DecisionRecord, RuleDraft};
use ag_sync_types::dependency::Edge;
use ag_sync_types::edit::{Current, Request as EditRequest};
use ag_sync_types::funnel::{self, OnboardingFunnel};
use ag_sync_types::human_input::{Topic, When};
use ag_sync_types::idea::{Idea, IdeaState};
use ag_sync_types::limit::{TASK_DEPENDENTS, TASK_FOLLOW_UPS};
use ag_sync_types::model::{
    Blocked, DoneWork, EventKind, HumanInput, HumanInputRecorded, MemberRole, MilestoneStatus,
    RoadmapScope, StandingDecision, TaskKind, TaskLink, Wait,
};
use ag_sync_types::proposal::{Proposal, Snapshot};
use ag_sync_types::review::{
    self as schedules, Lens, ReviewRecord, ReviewSchedule, Schedule, Severity,
};
use ag_sync_types::roadmap::{OpenRead, ReadDependency, RoadmapLimits, RoadmapRead, Unmet};
use ag_sync_types::timing::window_start_ms;
use ag_sync_types::usage::{MilestoneUsage, SourceUsage, UsageReport};
use ag_sync_types::worker::WorkerReport;
use async_trait::async_trait;

use crate::domain::account::Account;
use crate::domain::activity::TaskTimes;
use crate::domain::automatic_release::{
    AutomaticRelease, CLAIM_EVENTS_READ, ReleasedTask, is_claim_event,
};
use crate::domain::block_wait::{self, KnownLogin};
use crate::domain::claim::{
    self, ClaimDecision, ClaimRequest, HeldChange, NextRelease, Note, OtherClaims, QuietClaim,
    ReleaseStep,
};
use crate::domain::decision_record::{
    self, DecisionQuery, DigestDecisions, DigestQuery, RecentDecisions, RecentQuery,
};
use crate::domain::dependency::{self, Cost, DependencyChange};
use crate::domain::earlier_decision::{Compared, EarlierQuery};
use crate::domain::empty_milestone::{self, EmptyMilestone, NextCheck};
use crate::domain::event::{Event, Subject};
use crate::domain::funnel::Window;
use crate::domain::idea::{IdeaId, Recovery};
use crate::domain::link::{self, LinkChange};
use crate::domain::member::{
    self, Departure, Invitation, InvitationId, InviteContext, Member, Members, Received,
};
use crate::domain::milestone::{self, AutomaticClosure, Milestone, MilestoneEdit, Settlement};
use crate::domain::notice::{
    self, ClosureKey, DigestKey, DueNotice, Notice, NoticeChange, NoticeEnding, NoticeKey,
    NoticeStatus, ProjectHead, StaleKey, WaitKey, undelivered,
};
use crate::domain::project::{Holdings, Project, ProjectAccess, ProjectId, ProjectKey};
use crate::domain::pull_request::{
    self, Applied, ClosedPullRequest, LinkedTask, Outcome as PullRequestOutcome,
};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::related::{Basis, Embedded, Filed, Finished};
use crate::domain::repair::{self, Followed};
use crate::domain::review::{
    Due, Facts, Outcome, Request, Requested, Requester, Reviewed, Standing,
};
use crate::domain::roster::{self, RosterMember};
use crate::domain::search::{SearchQuery, Searchable};
use crate::domain::secret::SecretHash;
use crate::domain::task::{
    self, Cancellation, Finish, Hold, KindChange, Staleness, Task, TaskEntry, TaskStatus,
};
use crate::domain::time_box::{self, Passed};
use crate::domain::token::{self, AuthenticatedToken, NewToken, Token};
use crate::domain::usage::{self, UsageChange};
use crate::domain::wait::{self, AccountWaits, NextWait, PersonWait, SentWait};
use crate::domain::work::{self, Start, Work};
use crate::domain::worker::{self, Reported, WorkerClaim};
use crate::domain::{
    checkpoint, closing_check, decision, decision_change, guard, idea, project, repository, review,
    roadmap,
};
use crate::embedding::{Pending, PendingDecision, Position, Source};
use crate::store::decided::KeptDecision;
use crate::store::{
    Acceptance, Accepted, AnswerRecorded, Changes, Claimed, ClosedTask, Costed, Counts, DoneLife,
    Edited, EmptiedMilestone, Filing, FinishedSpike, Listed, MilestoneEntry, MilestoneLimits,
    MilestoneView, NewMilestone, NewTask, Noted, Overview, PlannedTask, Recovered, Releaser,
    ReviewFound, Searched, Seed, Started, Status, StatusLimits, StatusRead, Store,
    TIMING_EVENT_KINDS, TakenIdea, TaskView,
};

/// Everything Sync keeps, in this process's memory.
#[derive(Default)]
pub struct MemoryStore {
    state: Mutex<State>,
}

impl MemoryStore {
    /// Returns a store that starts from `state`, which a database adapter
    /// loads to run one operation over and then reads back.
    pub(super) fn from_state(state: State) -> Self {
        Self {
            state: Mutex::new(state),
        }
    }

    /// Returns what the store holds now.
    pub(super) fn into_state(self) -> State {
        self.state
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Locks the state. No operation panics while it holds the lock, so a
    /// poisoned lock still guards consistent state.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl Store for MemoryStore {
    async fn create_project(&self, project: Project, seed: Seed) -> Result<Project, SyncError> {
        self.state().insert(project.clone(), seed)?;

        Ok(project)
    }

    async fn create_project_in_quota(
        &self,
        project: Project,
        seed: Seed,
    ) -> Result<Project, SyncError> {
        let mut state = self.state();
        if state.named(&project.id.key).is_some() {
            return Err(Refusal::ProjectExists.into());
        }
        let holdings = state.holdings(project.created_by, project.created_at_ms);
        project::check_quota(holdings, project.created_at_ms)?;
        state.insert(project.clone(), seed)?;

        Ok(project)
    }

    async fn list_projects(
        &self,
        member: u64,
        staleness: Staleness,
    ) -> Result<Vec<Listed>, SyncError> {
        let state = self.state();

        Ok(state
            .joined(member)
            .map(|ledger| Listed {
                counts: ledger.counts(staleness),
                open_milestones: ledger
                    .milestones
                    .iter()
                    .filter(|milestone| milestone.status == MilestoneStatus::Open)
                    .cloned()
                    .collect(),
                project: ledger.project.clone(),
            })
            .collect())
    }

    async fn member_projects(&self, member: u64) -> Result<Vec<Project>, SyncError> {
        let state = self.state();

        Ok(state
            .joined(member)
            .map(|ledger| ledger.project.clone())
            .collect())
    }

    async fn find_project(
        &self,
        member: u64,
        key: &ProjectKey,
    ) -> Result<Option<Project>, SyncError> {
        let state = self.state();

        Ok(state
            .named(key)
            .filter(|ledger| ledger.members.contains_key(&member))
            .map(|ledger| ledger.project.clone()))
    }

    async fn overview(
        &self,
        project: &ProjectAccess,
        closed_limit: usize,
        event_limit: usize,
        staleness: Staleness,
    ) -> Result<Overview, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;
        let (mut open, mut closed): (Vec<TaskEntry>, Vec<TaskEntry>) = ledger
            .entries()
            .partition(|entry| entry.task.status == TaskStatus::Open);
        ledger.attach_latest_links(&mut open);
        closed.sort_by_key(|entry| Reverse((entry.task.closed_at_ms, entry.task.number)));
        closed.truncate(closed_limit);

        Ok(Overview {
            closed,
            events: latest(ledger.events.iter(), event_limit),
            latest_seq: ledger.latest_seq(),
            milestones: ledger.milestone_entries(staleness),
            unmet: ledger.unmet_of(&open),
            open,
            project: ledger.project.clone(),
        })
    }

    async fn recent_spike_outcomes(
        &self,
        project: &ProjectAccess,
        limit: usize,
    ) -> Result<Vec<FinishedSpike>, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;
        let mut finished: Vec<&Task> = ledger
            .tasks
            .iter()
            .filter(|task| task.spike_outcome.is_some())
            .filter(|task| {
                ledger.milestones.iter().any(|milestone| {
                    milestone.number == task.milestone && milestone.status == MilestoneStatus::Open
                })
            })
            .collect();
        finished.sort_by_key(|task| Reverse((task.closed_at_ms, task.number)));
        finished.truncate(limit);

        Ok(finished
            .into_iter()
            .map(|task| FinishedSpike {
                entry: ledger.entry_of(task),
                follow_ups: u64::try_from(
                    ledger
                        .tasks
                        .iter()
                        .filter(|other| other.follows_up == Some(task.number))
                        .count(),
                )
                .unwrap_or(u64::MAX),
            })
            .collect())
    }

    async fn status(
        &self,
        project: &ProjectAccess,
        limits: StatusLimits,
        staleness: Staleness,
    ) -> Result<Status, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;
        let (mut held, unheld): (Vec<TaskEntry>, Vec<TaskEntry>) = ledger
            .entries()
            .partition(|entry| entry.hold.is_some() && entry.task.status == TaskStatus::Open);
        ledger.attach_latest_links(&mut held);
        let mut finished: Vec<TaskEntry> = unheld
            .iter()
            .filter(|entry| entry.task.status == TaskStatus::Done)
            .cloned()
            .collect();
        finished.sort_by_key(|entry| Reverse((entry.task.closed_at_ms, entry.task.number)));
        finished.truncate(limits.finished);
        let read = StatusRead {
            blocked: unheld
                .iter()
                .chain(&held)
                .filter(|entry| entry.blocked().is_some())
                .cloned()
                .collect(),
            closed: ledger.closed_lives(staleness.now_ms),
            done: ledger.done_lives(staleness.now_ms),
            finished,
            history: ledger
                .tasks
                .iter()
                .map(|task| TaskTimes {
                    closed_at_ms: task.closed_at_ms,
                    created_at_ms: task.created_at_ms,
                    status: task.status,
                })
                .collect(),
            held,
            milestones: ledger.milestones.clone(),
            open_bugs: ledger.counts(staleness).open_bugs,
            project: ledger.project.clone(),
            unheld: unheld
                .iter()
                .map(|entry| (entry.task.milestone, entry.state(staleness), 1))
                .collect(),
        };

        Ok(Status::new(read, limits, staleness))
    }

    async fn roadmap(
        &self,
        project: &ProjectAccess,
        scope: RoadmapScope,
        done: Option<DoneWork>,
        limits: RoadmapLimits,
        staleness: Staleness,
    ) -> Result<RoadmapRead, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;
        if let RoadmapScope::Milestone(number) = scope {
            ledger.existing_milestone(number)?;
        }
        let (mut open, closed): (Vec<TaskEntry>, Vec<TaskEntry>) = ledger
            .entries()
            .partition(|entry| entry.task.status == TaskStatus::Open);
        ledger.attach_latest_links(&mut open);
        let count = u64::try_from(open.len()).unwrap_or(u64::MAX);
        let (open, dependencies) = if limits.overflows(count) {
            (
                OpenRead::Counted(roadmap::state_counts(&open, staleness)),
                Vec::new(),
            )
        } else {
            let dependencies = ledger
                .dependencies
                .iter()
                .filter(|edge| ledger.status_of(edge.task) == Some(TaskStatus::Open))
                .filter_map(|edge| {
                    Some(ReadDependency {
                        depends_on: edge.depends_on,
                        status: dependency::rule_status(ledger.status_of(edge.depends_on)?),
                        task: edge.task,
                    })
                })
                .collect();

            (
                OpenRead::Tasks(
                    open.iter()
                        .map(|entry| roadmap::open_task(entry, staleness))
                        .collect(),
                ),
                dependencies,
            )
        };

        let mut read = RoadmapRead {
            closed: roadmap::state_counts(&closed, staleness),
            dependencies,
            done: Vec::new(),
            milestones: ledger
                .milestones
                .iter()
                .map(roadmap::lane_milestone)
                .collect(),
            open,
            project: ledger.project.to_api(),
        };
        if read.shows_done(scope, done) {
            let mut finished: Vec<&TaskEntry> = closed
                .iter()
                .filter(|entry| {
                    entry.task.status == TaskStatus::Done && scope.holds(entry.task.milestone)
                })
                .collect();
            finished.sort_by_key(|entry| Reverse((entry.task.closed_at_ms, entry.task.number)));
            read.done = finished
                .into_iter()
                .take(limits.tasks)
                .map(|entry| roadmap::done_task(entry, ledger.dependencies_of(entry.task.number)))
                .collect();
        }

        Ok(read)
    }

    async fn task(
        &self,
        project: &ProjectAccess,
        number: u64,
        event_limit: Option<usize>,
    ) -> Result<TaskView, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;
        let entry = ledger.entry(number)?;
        let events = ledger
            .events
            .iter()
            .filter(|event| event.task == Some(number));
        let marks = events
            .clone()
            .filter(|event| TIMING_EVENT_KINDS.contains(&event.kind))
            .map(|event| (event.kind, event.at_ms))
            .collect();

        let mut follow_ups: Vec<TaskEntry> = ledger
            .tasks
            .iter()
            .filter(|task| task.follows_up == Some(number))
            .map(|task| ledger.entry_of(task))
            .collect();
        follow_ups.sort_by_key(|follow_up| {
            (
                follow_up.task.status != TaskStatus::Open,
                follow_up.task.number,
            )
        });
        let more_follow_ups = follow_ups.len().saturating_sub(TASK_FOLLOW_UPS);
        follow_ups.truncate(TASK_FOLLOW_UPS);
        let depends_on = ledger.dependencies_of(number);
        let dependencies: Vec<TaskEntry> = depends_on
            .iter()
            .filter_map(|other| ledger.entry(*other).ok())
            .collect();
        let mut dependents = ledger.dependents_of(number);
        let more_dependents = dependents.len().saturating_sub(TASK_DEPENDENTS);
        dependents.truncate(TASK_DEPENDENTS);
        let dependents: Vec<TaskEntry> = dependents
            .iter()
            .filter_map(|other| ledger.entry(*other).ok())
            .collect();
        let listed: Vec<TaskEntry> = dependencies.iter().chain(&dependents).cloned().collect();

        Ok(TaskView {
            unmet: ledger.unmet_of(&listed),
            dependencies,
            dependents,
            depends_on,
            events: latest(events, event_limit.unwrap_or(usize::MAX)),
            follow_ups,
            follows_up: entry
                .task
                .follows_up
                .and_then(|followed| ledger.entry(followed).ok()),
            links: ledger.links_of(number),
            marks,
            milestone: milestone::named(entry.task.milestone, &ledger.milestones)?.clone(),
            more_dependents: u64::try_from(more_dependents).unwrap_or(u64::MAX),
            more_follow_ups: u64::try_from(more_follow_ups).unwrap_or(u64::MAX),
            entry,
        })
    }

    async fn search(
        &self,
        project: &ProjectAccess,
        query: &SearchQuery,
    ) -> Result<Searched, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;
        let model = query
            .semantic
            .as_ref()
            .map(|semantic| semantic.model.as_str());
        let ranking = query.rank(ledger.tasks.iter().map(|task| {
            let vector = ledger
                .embeddings
                .get(&task.number)
                .filter(|(made_by, _)| Some(made_by.as_str()) == model)
                .map(|(_, vector)| vector.as_slice());

            Searchable::of(task).with_vector(vector)
        }));
        let entries: Vec<TaskEntry> = ranking
            .matches
            .iter()
            .filter_map(|found| ledger.entry(found.number).ok())
            .collect();

        Ok(Searched::of(ranking, entries))
    }

    async fn open_embeddings(
        &self,
        project: &ProjectAccess,
        model: &str,
    ) -> Result<Vec<Embedded>, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;

        Ok(ledger
            .tasks
            .iter()
            .filter(|task| task.status == TaskStatus::Open)
            .filter_map(|task| {
                let (made_by, vector) = ledger.embeddings.get(&task.number)?;

                (made_by == model).then(|| Embedded {
                    number: task.number,
                    title: task.title.clone(),
                    vector: vector.clone(),
                })
            })
            .collect())
    }

    async fn finished_spikes(
        &self,
        project: &ProjectAccess,
        model: Option<&str>,
    ) -> Result<Vec<Finished>, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;

        Ok(ledger
            .tasks
            .iter()
            .filter_map(|task| {
                let outcome = task.spike_outcome?;
                let vector = ledger
                    .embeddings
                    .get(&task.number)
                    .filter(|(made_by, _)| Some(made_by.as_str()) == model)
                    .map(|(_, vector)| vector.clone());

                Some(Finished {
                    basis: Basis::Spike {
                        findings: task.summary.clone().unwrap_or_default(),
                        outcome,
                    },
                    number: task.number,
                    title: task.title.clone(),
                    vector,
                })
            })
            .collect())
    }

    async fn review_found(
        &self,
        project: &ProjectAccess,
        model: Option<&str>,
    ) -> Result<ReviewFound, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;
        let lenses: BTreeMap<u64, Lens> = ledger
            .tasks
            .iter()
            .filter_map(|task| Some((task.number, task.review?.lens)))
            .collect();

        Ok(ReviewFound {
            found: ledger
                .tasks
                .iter()
                .filter_map(|task| {
                    let lens = *lenses.get(&task.follows_up?)?;
                    let vector = ledger
                        .embeddings
                        .get(&task.number)
                        .filter(|(made_by, _)| Some(made_by.as_str()) == model)
                        .map(|(_, vector)| vector.clone());

                    Some(Filed {
                        lens,
                        number: task.number,
                        severity: ledger.severity_of(task.number),
                        status: task.status,
                        summary: task.summary.clone().unwrap_or_default(),
                        title: task.title.clone(),
                        vector,
                    })
                })
                .collect(),
            reviews: lenses.into_keys().collect(),
        })
    }

    async fn pending_embeddings(
        &self,
        model: &str,
        after: Option<&Position>,
        limit: usize,
    ) -> Result<Vec<Pending>, SyncError> {
        let state = self.state();
        let mut pending: Vec<Pending> = state
            .projects
            .values()
            .flat_map(|ledger| {
                ledger
                    .tasks
                    .iter()
                    .filter(|task| {
                        ledger
                            .embeddings
                            .get(&task.number)
                            .is_none_or(|(made_by, _)| made_by != model)
                    })
                    .map(|task| Pending {
                        position: Position {
                            created_at_ms: task.created_at_ms,
                            number: task.number,
                            project: ledger.project.id.key.as_str().to_owned(),
                        },
                        source: Source {
                            acceptance_criteria: task.acceptance_criteria.clone(),
                            brief: task.brief.clone(),
                            summary: task.summary.clone(),
                            title: task.title.clone(),
                        },
                    })
            })
            .filter(|pending| after.is_none_or(|after| &pending.position > after))
            .collect();
        pending.sort_by(|left, right| left.position.cmp(&right.position));
        pending.truncate(limit);

        Ok(pending)
    }

    async fn store_embedding(
        &self,
        pending: &Pending,
        model: &str,
        vector: &[f32],
    ) -> Result<bool, SyncError> {
        let mut state = self.state();
        let Some(ledger) = state
            .projects
            .values_mut()
            .find(|ledger| ledger.project.id.key.as_str() == pending.position.project)
        else {
            return Ok(false);
        };
        let unchanged = ledger.tasks.iter().any(|task| {
            task.number == pending.position.number
                && task.title == pending.source.title
                && task.brief == pending.source.brief
                && task.summary == pending.source.summary
                && task.acceptance_criteria == pending.source.acceptance_criteria
        });
        if unchanged {
            ledger
                .embeddings
                .insert(pending.position.number, (model.to_owned(), vector.to_vec()));
        }

        Ok(unchanged)
    }

    async fn changes(
        &self,
        project: &ProjectAccess,
        after: u64,
        limit: usize,
    ) -> Result<Changes, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;

        Ok(Changes {
            events: ledger
                .events
                .iter()
                .filter(|event| event.seq > after)
                .take(limit)
                .cloned()
                .collect(),
            latest_seq: ledger.latest_seq(),
        })
    }

    async fn create_task(
        &self,
        project: &ProjectAccess,
        mut task: NewTask,
    ) -> Result<Costed<TaskEntry>, SyncError> {
        let mut state = self.state();
        let workers = state.worker_names(task.creator.github_id);
        let ledger = state.ledger_mut(project)?;
        task.claim = task
            .claim
            .map(|request| claim::check_worker(request, &workers))
            .transpose()?;
        task.repository =
            repository::file(&ledger.project.repositories, task.repository.as_deref())?;
        let number = task.draft.milestone;
        milestone::check_filing(number, ledger.milestone(number))?;
        let mut reports = None;
        if let Some(follows_up) = task.follows_up {
            let found = ledger.entry(follows_up).ok();
            task::check_follow_up(follows_up, found.as_ref(), &task.creator, task.staleness)?;
            reports = repair::reported(task.kind.kind, found.as_ref());
        }
        let next_number = ledger.next_number();
        let depends_on = dependency::plan_new(next_number, &task.depends_on, |other| {
            ledger.status_of(other)
        })?;
        let mut costs = Vec::new();
        if !depends_on.is_empty() {
            let before = ledger.open_graph();
            let after = checkpoint::with_created(&before, [(next_number, depends_on.as_slice())]);
            checkpoint::check_horizon(
                &before,
                &after,
                |number| {
                    number == next_number && task.kind.kind == TaskKind::Checkpoint
                        || ledger.is_checkpoint(number)
                },
                "depends_on",
                |_| None,
            )?;
            costs = dependency::costs(&before, &after);
        }
        if let Some(not_duplicates) = &task.guard {
            ledger.guard(&task, not_duplicates, reports)?;
        }
        if let Some(request) = &task.claim {
            claim::check_settled(&ledger.held_entries(), request, None, None)?;
        }
        let number = ledger.insert(task);
        for other in depends_on {
            ledger.dependencies.insert(Edge {
                depends_on: other,
                task: number,
            });
        }

        Ok(Costed {
            costs,
            value: ledger.entry(number)?,
        })
    }

    async fn create_tasks(
        &self,
        project: &ProjectAccess,
        mut tasks: Vec<PlannedTask>,
    ) -> Result<Costed<Vec<TaskEntry>>, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;

        Ok(ledger.insert_planned(&mut tasks)?)
    }

    async fn set_task_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        milestone: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        if ledger.entry(number)?.task.milestone != milestone {
            milestone::check_filing(milestone, ledger.milestone(milestone))?;
            for task in ledger.tasks.iter_mut().filter(|task| task.number == number) {
                task.milestone = milestone;
            }
            ledger.append(
                Subject::task_in(number, milestone),
                EventKind::TaskMilestoneSet,
                actor,
                None,
                None,
                at_ms,
            );
        }

        Ok(ledger.entry(number)?)
    }

    async fn change_task_dependencies(
        &self,
        project: &ProjectAccess,
        number: u64,
        change: DependencyChange,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Costed<TaskEntry>, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let task = ledger.entry(number)?.task;
        let current = ledger.dependencies_of(number);
        let planned = dependency::plan(&task, &current, &change, |other| ledger.status_of(other))?;
        let edges: Vec<Edge> = ledger.dependencies.iter().copied().collect();
        dependency::check_cycle(number, &planned, &edges, |other| {
            ledger.status_of(other) == Some(TaskStatus::Open)
        })?;
        let before = ledger.open_graph();
        checkpoint::check_change(&before, number, &planned, |other| {
            ledger.is_checkpoint(other)
        })?;
        let costs = dependency::costs(&before, &before.with_change(number, &planned));
        for removed in planned.removed {
            ledger.dependencies.remove(&Edge {
                depends_on: removed,
                task: number,
            });
            ledger.append(
                Subject::task(number),
                EventKind::TaskDependencyRemoved,
                actor,
                session.clone(),
                Some(dependency::event_body(removed)),
                at_ms,
            );
        }
        for added in planned.added {
            ledger.dependencies.insert(Edge {
                depends_on: added,
                task: number,
            });
            ledger.append(
                Subject::task(number),
                EventKind::TaskDependencyAdded,
                actor,
                session.clone(),
                Some(dependency::event_body(added)),
                at_ms,
            );
        }

        Ok(Costed {
            costs,
            value: ledger.entry(number)?,
        })
    }

    async fn change_task_links(
        &self,
        project: &ProjectAccess,
        number: u64,
        change: LinkChange,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let task = ledger.entry(number)?.task;
        let current = ledger.links_of(number);
        let planned = link::plan(&task, &current, &change)?;
        ledger.links.insert(number, planned.apply(&current));
        for removed in planned.removed {
            ledger.append(
                Subject::task(number),
                EventKind::TaskLinkRemoved,
                actor,
                session.clone(),
                Some(removed),
                at_ms,
            );
        }
        for changed in planned.relabeled.iter().chain(&planned.added) {
            ledger.append(
                Subject::task(number),
                EventKind::TaskLinkAdded,
                actor,
                session.clone(),
                Some(link::event_body(changed)),
                at_ms,
            );
        }

        Ok(ledger.entry(number)?)
    }

    async fn edit_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: EditRequest,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Edited, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let entry = ledger.entry(number)?;
        let task = entry.task.clone();
        let change = request
            .decide(
                number,
                Current {
                    acceptance_criteria: &task.acceptance_criteria,
                    brief: &task.brief,
                    human_input: task.human_input.as_ref(),
                    human_input_recorded: task.human_input_recorded.as_ref(),
                    spike: task.spike.as_ref(),
                    title: &task.title,
                },
                task.status == TaskStatus::Open,
                at_ms,
            )
            .map_err(Refusal::Invalid)?;
        let mut withdrawn = None;
        if let Some(change) = change {
            if change.spike.is_some() {
                task::check_spike_editor(&entry, actor)?;
            }
            for stored in ledger.tasks.iter_mut().filter(|task| task.number == number) {
                stored.title.clone_from(&change.title);
                if change.spike.is_some() {
                    stored.spike.clone_from(&change.spike);
                }
                stored.brief.clone_from(&change.brief);
                stored
                    .acceptance_criteria
                    .clone_from(&change.acceptance_criteria);
            }
            if change.title != task.title
                || change.brief != task.brief
                || change.acceptance_criteria != task.acceptance_criteria
            {
                ledger.embeddings.remove(&number);
            }
            if let Some(body) = change.body {
                ledger.append(
                    Subject::task(number),
                    EventKind::TaskEdited,
                    actor,
                    session.clone(),
                    Some(body),
                    at_ms,
                );
            }
            if let Some(set) = change.human_input {
                for stored in ledger.tasks.iter_mut().filter(|task| task.number == number) {
                    stored.human_input = Some(set.forecast.clone());
                }
                let changed_seq = ledger.append(
                    Subject::task(number),
                    EventKind::TaskHumanInputSet,
                    actor,
                    session.clone(),
                    Some(set.body),
                    at_ms,
                );
                ledger.reopen_question(
                    (number, changed_seq),
                    task.human_input_recorded.as_ref(),
                    task.human_input.as_ref(),
                    &set.forecast,
                );
                let mut recorded = task.human_input_recorded.as_ref();
                withdrawn = standing::outdated(recorded, &set.forecast);
                if let Some(topic) = withdrawn {
                    ledger.withdraw_answer(number, topic, (actor, session), at_ms);
                    recorded = None;
                }
                ledger.answer_from_decision(number, (Some(&set.forecast), recorded), at_ms);
            }
        }
        let passed = ledger.note_time_box(number, actor, at_ms)?;

        Ok(Edited {
            entry: ledger.entry(number)?,
            passed,
            withdrawn,
        })
    }

    async fn change_task_kind(
        &self,
        project: &ProjectAccess,
        number: u64,
        change: KindChange,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let task = ledger.entry(number)?.task;
        task::check_open(&task)?;
        task::check_not_spike(&task)?;
        task::check_not_review(&task)?;
        if !change.is_of(&task) {
            checkpoint::check_kind(&ledger.open_graph(), &task, change.kind)?;
            let body = change.event_body();
            for stored in ledger.tasks.iter_mut().filter(|task| task.number == number) {
                stored.kind = change.kind;
                stored.found_in.clone_from(&change.found_in);
            }
            ledger.append(
                Subject::task(number),
                EventKind::TaskKindChanged,
                actor,
                session,
                Some(body),
                at_ms,
            );
        }

        Ok(ledger.entry(number)?)
    }

    async fn set_task_repository(
        &self,
        project: &ProjectAccess,
        number: u64,
        requested: &str,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let task = ledger.entry(number)?.task;
        let named = repository::named(&ledger.project.repositories, requested)?;
        if task.repository.as_deref() != Some(named.as_str()) {
            ledger.name_repository(number, &named, actor, session, at_ms);
        }

        Ok(ledger.entry(number)?)
    }

    async fn change_repositories(
        &self,
        project: &ProjectAccess,
        (add, remove): (&[String], &[String]),
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Project, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let role = ledger
            .role_of(project.member)
            .ok_or(Refusal::ProjectNotFound)?;
        let open: Vec<(u64, String)> = ledger
            .tasks
            .iter()
            .filter(|task| task.status == TaskStatus::Open)
            .filter_map(|task| Some((task.number, task.repository.clone()?)))
            .collect();
        let change = repository::plan(role, &ledger.project.repositories, (add, remove), &open)?;
        ledger.project.repositories = change.apply(&ledger.project.repositories);
        let events = change
            .removed
            .into_iter()
            .map(|name| (EventKind::ProjectRepositoryRemoved, name))
            .chain(
                change
                    .added
                    .into_iter()
                    .map(|name| (EventKind::ProjectRepositoryAdded, name)),
            );
        for (kind, name) in events {
            ledger.append(
                Subject::project(),
                kind,
                actor,
                session.clone(),
                Some(name),
                at_ms,
            );
        }

        Ok(ledger.project.clone())
    }

    async fn decisions(&self, project: &ProjectAccess) -> Result<Vec<StandingDecision>, SyncError> {
        let state = self.state();

        Ok(state.ledger(project)?.decisions.clone())
    }

    async fn set_decision(
        &self,
        project: &ProjectAccess,
        (topic, text): (Topic, &str),
        actor: &Account,
        at_ms: u64,
    ) -> Result<StandingDecision, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let role = ledger
            .role_of(project.member)
            .ok_or(Refusal::ProjectNotFound)?;
        let current = ledger.decision_of(topic).cloned();
        let set = decision::set(role, (topic, text), current.as_ref(), (actor, at_ms))?;
        if let Some(body) = set.body {
            ledger.decisions.retain(|kept| kept.topic != topic);
            ledger.decisions.push(set.decision.clone());
            sort(&mut ledger.decisions);
            ledger.append(
                Subject::project(),
                EventKind::DecisionSet,
                actor,
                None,
                Some(body),
                at_ms,
            );
            ledger.answer_open_tasks(&set.decision, at_ms);
        }

        Ok(set.decision)
    }

    async fn revoke_decision(
        &self,
        project: &ProjectAccess,
        topic: Topic,
        actor: &Account,
        at_ms: u64,
    ) -> Result<(), SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let role = ledger
            .role_of(project.member)
            .ok_or(Refusal::ProjectNotFound)?;
        let body = decision::revoke(role, topic, ledger.decision_of(topic))?;
        if let Some(body) = body {
            ledger.decisions.retain(|kept| kept.topic != topic);
            ledger.append(
                Subject::project(),
                EventKind::DecisionRevoked,
                actor,
                None,
                Some(body),
                at_ms,
            );
            ledger.withdraw_decision_answers(topic, actor, at_ms);
        }

        Ok(())
    }

    async fn set_agents_decide(
        &self,
        project: &ProjectAccess,
        on: bool,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Project, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let role = ledger
            .role_of(project.member)
            .ok_or(Refusal::ProjectNotFound)?;
        let body = decision_record::agents_decide(role, ledger.project.agents_decide, on)?;
        if let Some(body) = body {
            ledger.project.agents_decide = on;
            ledger.append(
                Subject::project(),
                EventKind::AgentsDecideSet,
                actor,
                None,
                Some(body.to_owned()),
                at_ms,
            );
        }

        Ok(ledger.project.clone())
    }

    async fn record_agent_decision(
        &self,
        project: &ProjectAccess,
        number: u64,
        proof: SecretHash,
        decision: AgentDecision,
        actor: &Account,
        at_ms: u64,
    ) -> Result<DecisionRecord, SyncError> {
        self.state()
            .ledger_mut(project)?
            .record_agent_decision(number, &proof, decision, actor, at_ms)
    }

    async fn decision_records(
        &self,
        project: &ProjectAccess,
        query: DecisionQuery,
    ) -> Result<Vec<DecisionRecord>, SyncError> {
        Ok(self.state().ledger(project)?.decision_records(query))
    }

    async fn recent_agent_decisions(
        &self,
        project: &ProjectAccess,
        query: RecentQuery<'_>,
    ) -> Result<RecentDecisions, SyncError> {
        Ok(self.state().ledger(project)?.recent_agent_decisions(query))
    }

    async fn digest_decisions(
        &self,
        project: &ProjectAccess,
        query: DigestQuery,
    ) -> Result<DigestDecisions, SyncError> {
        Ok(self.state().ledger(project)?.digest_decisions(query))
    }

    async fn set_rule(
        &self,
        project: &ProjectAccess,
        draft: RuleDraft,
        actor: &Account,
        at_ms: u64,
    ) -> Result<DecisionRecord, SyncError> {
        self.state()
            .ledger_mut(project)?
            .set_rule(project.member, &draft, actor, at_ms)
    }

    async fn revoke_rule(
        &self,
        project: &ProjectAccess,
        seq: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<DecisionRecord, SyncError> {
        self.state()
            .ledger_mut(project)?
            .revoke_rule(project.member, seq, actor, at_ms)
    }

    async fn pending_decision_embeddings(
        &self,
        model: &str,
        after: Option<&Position>,
        limit: usize,
    ) -> Result<Vec<PendingDecision>, SyncError> {
        let mut pending: Vec<PendingDecision> = self
            .state()
            .projects
            .values()
            .flat_map(|ledger| ledger.pending_decisions(model))
            .filter(|pending| after.is_none_or(|after| &pending.position > after))
            .collect();
        pending.sort_by(|left, right| left.position.cmp(&right.position));
        pending.truncate(limit);

        Ok(pending)
    }

    async fn store_decision_embedding(
        &self,
        pending: &PendingDecision,
        model: &str,
        vector: &[f32],
    ) -> Result<bool, SyncError> {
        Ok(self
            .state()
            .projects
            .values_mut()
            .find(|ledger| ledger.project.id.key.as_str() == pending.position.project)
            .is_some_and(|ledger| ledger.embed_decision(pending.position.number, model, vector)))
    }

    async fn earlier_decisions(
        &self,
        project: &ProjectAccess,
        query: EarlierQuery<'_>,
    ) -> Result<Vec<Compared>, SyncError> {
        Ok(self.state().ledger(project)?.earlier_decisions(query))
    }

    async fn review_schedules(
        &self,
        project: &ProjectAccess,
    ) -> Result<Vec<ReviewSchedule>, SyncError> {
        let state = self.state();

        Ok(state.ledger(project)?.review_schedules.clone())
    }

    async fn set_review_schedule(
        &self,
        project: &ProjectAccess,
        schedule: &Schedule,
        actor: &Account,
        at_ms: u64,
    ) -> Result<ReviewSchedule, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let role = ledger
            .role_of(project.member)
            .ok_or(Refusal::ProjectNotFound)?;
        let current = ledger.review_schedule_of(schedule.lens).cloned();
        let set = review::set(
            role,
            (schedule, ledger.milestone(schedule.milestone)),
            current.as_ref(),
            (actor, at_ms),
        )?;
        if let Some(body) = set.body {
            ledger.keep_review_schedule(set.schedule.clone());
            ledger.append(
                Subject::milestone(set.schedule.schedule.milestone),
                EventKind::ReviewScheduleSet,
                actor,
                None,
                Some(body),
                at_ms,
            );
        }

        Ok(set.schedule)
    }

    async fn remove_review_schedule(
        &self,
        project: &ProjectAccess,
        lens: Lens,
        actor: &Account,
        at_ms: u64,
    ) -> Result<(), SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let role = ledger
            .role_of(project.member)
            .ok_or(Refusal::ProjectNotFound)?;
        let removal = review::remove(role, ledger.review_schedule_of(lens))?;
        if let Some(removal) = removal {
            ledger
                .review_schedules
                .retain(|kept| kept.schedule.lens != lens);
            ledger.append(
                Subject::milestone(removal.milestone),
                EventKind::ReviewScheduleRemoved,
                actor,
                None,
                Some(removal.body),
                at_ms,
            );
        }

        Ok(())
    }

    async fn apply_review_preset(
        &self,
        project: &ProjectAccess,
        milestone: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Vec<ReviewSchedule>, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let role = ledger
            .role_of(project.member)
            .ok_or(Refusal::ProjectNotFound)?;
        let added = review::apply_preset(
            role,
            (milestone, ledger.milestone(milestone)),
            &ledger.review_schedules,
            (actor, at_ms),
        )?;
        for schedule in added {
            let lens = schedule.schedule.lens;
            ledger.keep_review_schedule(schedule);
            ledger.append(
                Subject::milestone(milestone),
                EventKind::ReviewScheduleSet,
                actor,
                None,
                Some(lens.as_str().to_owned()),
                at_ms,
            );
        }

        Ok(ledger.review_schedules.clone())
    }

    async fn review_records(
        &self,
        project: &ProjectAccess,
        lens: Lens,
        limit: usize,
    ) -> Result<Vec<ReviewRecord>, SyncError> {
        let state = self.state();

        Ok(state
            .ledger(project)?
            .review_records
            .iter()
            .rev()
            .filter(|record| record.lens == lens)
            .take(limit)
            .cloned()
            .collect())
    }

    async fn review_standing(&self, project: &ProjectAccess) -> Result<Vec<Standing>, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;

        Ok(Lens::ALL
            .into_iter()
            .filter_map(|lens| {
                let latest = ledger
                    .review_records
                    .iter()
                    .rev()
                    .find(|record| record.lens == lens)?;

                Some(Standing {
                    latest: latest.clone(),
                    lens,
                    open: ledger.lens_open_tasks(lens).into_iter().collect(),
                })
            })
            .collect())
    }

    async fn due_reviews(&self, now_ms: u64, limit: usize) -> Result<Vec<Due>, SyncError> {
        let state = self.state();
        let mut due: Vec<Due> = state
            .projects
            .iter()
            .flat_map(|(project, ledger)| {
                ledger
                    .review_schedules
                    .iter()
                    .filter(|kept| schedules::is_due(&kept.schedule, now_ms, false))
                    .map(|kept| Due {
                        last: ledger.last_review(kept.schedule.lens),
                        project: project.clone(),
                        schedule: kept.schedule.clone(),
                    })
            })
            .collect();
        due.sort_by(|left, right| {
            (
                left.schedule.next_due_at_ms,
                &left.project.key,
                left.schedule.lens.as_str(),
            )
                .cmp(&(
                    right.schedule.next_due_at_ms,
                    &right.project.key,
                    right.schedule.lens.as_str(),
                ))
        });
        due.truncate(limit);

        Ok(due)
    }

    async fn file_due_review(
        &self,
        project: &ProjectAccess,
        lens: Lens,
        request: &Request,
        now_ms: u64,
    ) -> Result<Outcome, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let current = ledger.review_schedule_of(lens).cloned();
        let open_review = ledger.open_review(lens).is_some();
        let home = current
            .as_ref()
            .and_then(|kept| ledger.milestone(kept.schedule.milestone));
        if let Some(skipped) = review::skip(current.as_ref(), open_review, home, now_ms) {
            if skipped != Outcome::NotDue
                && let Some(kept) = &current
            {
                if let (Outcome::Computed, Some(board)) = (&skipped, &request.board) {
                    ledger
                        .review_records
                        .push(ReviewRecord::of_board(board.clone(), now_ms));
                }
                ledger.keep_review_schedule(review::advance(kept, now_ms));
            }

            return Ok(skipped);
        }
        let kept = current.ok_or(Refusal::ProjectNotFound)?;
        let task = review::new_task((&kept, project.project.owner), request, now_ms)?;
        let number = ledger.insert(task);
        ledger.keep_review_schedule(review::advance(&kept, now_ms));

        Ok(Outcome::Filed(Box::new(ledger.entry(number)?)))
    }

    async fn lens_review(
        &self,
        project: &ProjectAccess,
        lens: Lens,
    ) -> Result<Option<Due>, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;

        Ok(ledger.review_schedule_of(lens).map(|kept| Due {
            last: ledger.last_review(lens),
            project: project.project.clone(),
            schedule: kept.schedule.clone(),
        }))
    }

    async fn file_requested_review(
        &self,
        project: &ProjectAccess,
        lens: Lens,
        requester: &Requester,
        request: &Request,
        now_ms: u64,
    ) -> Result<Requested, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let current = ledger.review_schedule_of(lens).cloned();
        let home = current
            .as_ref()
            .and_then(|kept| ledger.milestone(kept.schedule.milestone));
        if let Some(open) = review::check_request(
            lens,
            current.as_ref().map(|kept| &kept.schedule),
            ledger.open_review(lens),
            home,
        )? {
            return Ok(open);
        }
        let kept = current.ok_or(Refusal::ProjectNotFound)?;
        let task =
            review::new_requested_task((&kept, project.project.owner), requester, request, now_ms)?;
        let number = ledger.insert(task);
        ledger.keep_review_schedule(review::advance(&kept, now_ms));

        Ok(Requested::Filed(Box::new(ledger.entry(number)?)))
    }

    async fn submit_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        text: &str,
        submitter: &Account,
        at_ms: u64,
    ) -> Result<Idea, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let (from_ms, to_ms) = idea::day_of(at_ms);
        let taken = ledger
            .ideas
            .iter()
            .filter(|taken| (from_ms..to_ms).contains(&taken.submitted_at_ms))
            .count();
        let stored = idea::submit((id, &project.project.key), text, taken, (submitter, at_ms))?;
        ledger.ideas.push(stored.clone());
        ledger.append(
            Subject::project(),
            EventKind::IdeaSubmitted,
            submitter,
            None,
            Some(id.as_str().to_owned()),
            at_ms,
        );

        Ok(idea::answer(stored))
    }

    async fn take_idea(&self, at_ms: u64) -> Result<Option<TakenIdea>, SyncError> {
        let mut state = self.state();
        let next = state
            .projects
            .iter()
            .flat_map(|(project, ledger)| {
                ledger
                    .ideas
                    .iter()
                    .filter(|idea| idea.state == IdeaState::Submitted)
                    .map(move |idea| (idea.submitted_at_ms, &project.key, &idea.id, project))
            })
            .min()
            .map(|(_, _, id, project)| (project.clone(), id.clone()));
        let Some((project, id)) = next else {
            return Ok(None);
        };
        let ledger = state
            .projects
            .get_mut(&project)
            .ok_or(Refusal::ProjectNotFound)?;
        let taken = ledger.change_idea(&id, idea::begin_planning);
        if let Some(idea) = &taken {
            ledger
                .runs
                .entry(idea.id.clone())
                .or_default()
                .begin(at_ms.max(idea.submitted_at_ms));
        }

        Ok(taken.map(|idea| TakenIdea {
            idea: idea::answer(idea),
            project,
        }))
    }

    async fn recover_ideas(&self, now_ms: u64, lease_ms: u64) -> Result<Recovered, SyncError> {
        let mut state = self.state();
        let mut lapsed: Vec<(u64, ProjectKey, String, ProjectId)> = state
            .projects
            .iter()
            .flat_map(|(project, ledger)| {
                ledger
                    .planning()
                    .filter(|(_, run)| !idea::held(run.since_ms, (now_ms, lease_ms)))
                    .map(move |(idea, run)| {
                        (
                            run.since_ms,
                            project.key.clone(),
                            idea.id.clone(),
                            project.clone(),
                        )
                    })
            })
            .collect();
        lapsed.sort();
        let mut recovered = Recovered::default();
        for (_, _, id, project) in lapsed {
            let ledger = state
                .projects
                .get_mut(&project)
                .ok_or(Refusal::ProjectNotFound)?;
            match ledger.recover_idea(&id, now_ms) {
                Some(Recovery::Requeue(_)) => recovered.requeued += 1,
                Some(Recovery::Fail(_)) => recovered.failed += 1,
                None => {}
            }
        }
        recovered.next_ms = state
            .projects
            .values()
            .flat_map(Ledger::planning)
            .map(|(_, run)| run.since_ms.saturating_add(lease_ms))
            .min();

        Ok(recovered)
    }

    async fn propose_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        run_ms: u64,
        proposal: &Proposal,
        at_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        if !ledger.runs_since(id, run_ms) {
            return Ok(false);
        }

        Ok(ledger.planned(
            id,
            |idea| idea::propose(idea, proposal),
            EventKind::IdeaProposed,
            at_ms,
        ))
    }

    async fn accept_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        acceptance: Acceptance,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Accepted, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let role = ledger
            .role_of(project.member)
            .ok_or(Refusal::ProjectNotFound)?;
        let before = ledger.clone();
        let accepted = ledger.accept(role, id, acceptance, (actor, at_ms));
        if accepted.is_err() {
            *ledger = before;
        }

        Ok(accepted?)
    }

    async fn reject_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        reason: &str,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Idea, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let role = ledger
            .role_of(project.member)
            .ok_or(Refusal::ProjectNotFound)?;
        let (rejected, body) = idea::reject(role, ledger.idea(id), reason)?;
        ledger.change_idea(id.as_str(), |_| Some(rejected.clone()));
        ledger.append(
            Subject::project(),
            EventKind::IdeaRejected,
            actor,
            None,
            Some(body),
            at_ms,
        );

        Ok(idea::answer(rejected))
    }

    async fn fail_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        run_ms: u64,
        reason: &str,
        at_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        if !ledger.runs_since(id, run_ms) {
            return Ok(false);
        }

        Ok(ledger.planned(
            id,
            |idea| idea::fail(idea, reason),
            EventKind::IdeaFailed,
            at_ms,
        ))
    }

    async fn proposal_snapshot(&self, project: &ProjectAccess) -> Result<Snapshot, SyncError> {
        let state = self.state();

        Ok(state.ledger(project)?.snapshot())
    }

    async fn idea(&self, project: &ProjectAccess, id: &IdeaId) -> Result<Idea, SyncError> {
        let state = self.state();

        Ok(state
            .ledger(project)?
            .idea(id)
            .cloned()
            .map(idea::answer)
            .ok_or(Refusal::IdeaNotFound)?)
    }

    async fn ideas(&self, project: &ProjectAccess, limit: usize) -> Result<Vec<Idea>, SyncError> {
        let state = self.state();
        let mut ideas = state.ledger(project)?.ideas.clone();
        ideas.sort_by(|left, right| {
            (right.submitted_at_ms, &right.id).cmp(&(left.submitted_at_ms, &left.id))
        });

        Ok(ideas.into_iter().take(limit).map(idea::answer).collect())
    }

    async fn set_task_blocked(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: BlockRequest,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<(TaskEntry, bool), SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let task = ledger.entry(number)?.task;
        task::check_open(&task)?;
        let change = request.decide(task.blocked.as_ref(), at_ms);
        if let Some(change) = &change {
            if let Some(blocked) = &change.blocked {
                ledger.check_wait(number, &blocked.waits_on, actor)?;
            } else {
                ledger.touch(number, at_ms);
            }
            ledger.set_blocked(number, change.blocked.as_ref());
            ledger.append(
                Subject::task(number),
                change.kind,
                actor,
                session,
                change.body.clone(),
                at_ms,
            );
        }

        Ok((ledger.entry(number)?, change.is_some()))
    }

    async fn record_human_input(
        &self,
        project: &ProjectAccess,
        number: u64,
        answer: &PersonAnswer,
        actor: &Account,
        at_ms: u64,
    ) -> Result<AnswerRecorded, SyncError> {
        self.state().ledger_mut(project)?.record_answer(
            project.member,
            number,
            answer,
            actor,
            at_ms,
        )
    }

    async fn milestones(&self, project: &ProjectAccess) -> Result<Vec<Milestone>, SyncError> {
        let state = self.state();

        Ok(state.ledger(project)?.milestones.clone())
    }

    async fn milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        limits: MilestoneLimits,
        staleness: Staleness,
    ) -> Result<MilestoneView, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;
        let found = ledger
            .milestone(number)
            .ok_or(Refusal::MilestoneNotFound(number))?;
        let tasks: Vec<TaskEntry> = ledger
            .entries()
            .filter(|entry| entry.task.milestone == number)
            .collect();
        let counts = counts_of(&tasks, staleness, ledger.project.agents_decide);
        let total = tasks.len();
        let (tasks, more_tasks) =
            milestone::shown_tasks(tasks, limits.tasks, limits.closed_tasks, total);
        let events = ledger
            .events
            .iter()
            .filter(|event| event.milestone == Some(number));

        let (dependencies, dependents) = milestone::neighbors(number, &ledger.milestones);

        Ok(MilestoneView {
            dependencies,
            dependents,
            entry: MilestoneEntry {
                counts,
                milestone: found.clone(),
            },
            events: latest(events, limits.events),
            more_tasks,
            unmet: ledger.unmet_of(&tasks),
            tasks,
        })
    }

    async fn create_milestone(
        &self,
        project: &ProjectAccess,
        milestone: NewMilestone,
    ) -> Result<Milestone, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let number = ledger.insert_milestone(milestone)?;

        Ok(ledger.existing_milestone(number)?.clone())
    }

    async fn edit_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        edit: MilestoneEdit,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let found = ledger.existing_milestone(number)?;
        milestone::check_open(found)?;
        if let Some(text) = edit.apply(found) {
            let found = ledger.existing_milestone_mut(number)?;
            found.title = text.title;
            found.goal = text.goal;
            found.acceptance_criteria = text.acceptance_criteria;
            ledger.append(
                Subject::milestone(number),
                EventKind::MilestoneEdited,
                actor,
                None,
                None,
                at_ms,
            );
        }

        Ok(ledger.existing_milestone(number)?.clone())
    }

    async fn move_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        placement: ag_sync_types::milestone::Placement,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        if let Some(plan) = milestone::plan_move(number, placement, &ledger.milestones)? {
            for existing in &mut ledger.milestones {
                if existing.number == number {
                    existing.position = plan.to;
                } else if plan.to < plan.from && (plan.to..plan.from).contains(&existing.position) {
                    existing.position += 1;
                } else if plan.to > plan.from
                    && ((plan.from + 1)..=plan.to).contains(&existing.position)
                {
                    existing.position -= 1;
                }
            }
            ledger.append(
                Subject::milestone(number),
                EventKind::MilestoneMoved,
                actor,
                session,
                Some(plan.event_body(placement)),
                at_ms,
            );
        }

        Ok(ledger.existing_milestone(number)?.clone())
    }

    async fn change_milestone_dependencies(
        &self,
        project: &ProjectAccess,
        number: u64,
        change: DependencyChange,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let found = ledger.existing_milestone(number)?;
        let planned = milestone::plan_dependencies(found, &change, |other| {
            ledger.milestone(other).map(|other| other.status)
        })?;
        milestone::check_cycle(number, &planned, &ledger.milestones)?;
        for removed in planned.removed {
            ledger
                .existing_milestone_mut(number)?
                .depends_on
                .retain(|depends_on| *depends_on != removed);
            ledger.append(
                Subject::milestone(number),
                EventKind::MilestoneDependencyRemoved,
                actor,
                session.clone(),
                Some(milestone::dependency_event_body(removed)),
                at_ms,
            );
        }
        for added in planned.added {
            let found = ledger.existing_milestone_mut(number)?;
            found.depends_on.push(added);
            found.depends_on.sort_unstable();
            ledger.append(
                Subject::milestone(number),
                EventKind::MilestoneDependencyAdded,
                actor,
                session.clone(),
                Some(milestone::dependency_event_body(added)),
                at_ms,
            );
        }

        Ok(ledger.existing_milestone(number)?.clone())
    }

    async fn close_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        (status, criteria_met): (MilestoneStatus, Option<&[u64]>),
        actor: &Account,
        at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        milestone::check_open(ledger.existing_milestone(number)?)?;
        let kind = milestone::closure(status)?;
        let confirmed =
            milestone::confirms_closure(ledger.existing_milestone(number)?, status, criteria_met)?;
        let found = ledger.existing_milestone_mut(number)?;
        found.status = status;
        found.closed_at_ms = Some(at_ms);
        found.criteria_confirmed = confirmed;
        ledger.append(Subject::milestone(number), kind, actor, None, None, at_ms);

        Ok(ledger.existing_milestone(number)?.clone())
    }

    async fn reopen_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        milestone::check_closed(ledger.existing_milestone(number)?)?;
        ledger.reopen(number, (actor, None), None, at_ms);

        Ok(ledger.existing_milestone(number)?.clone())
    }

    async fn claim_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: ClaimRequest,
    ) -> Result<Claimed, SyncError> {
        let mut state = self.state();
        let workers = state.worker_names(request.account.github_id);
        let ledger = state.ledger_mut(project)?;
        let mut request = claim::check_worker(request, &workers)?;
        request.takeover_decision = ledger.decision_of(Topic::Takeover).is_some();
        let current = ledger.entry(number)?;
        let decision = claim::decide(&current, &request, &project.project.key)?;
        let released = AutomaticRelease::standing(&ledger.claim_events(number));
        claim::check_settled(
            &ledger.held_entries(),
            &request,
            Some(&current),
            released.as_ref(),
        )?;
        let replaced = ledger.grant(number, &request, decision);
        let passed = ledger.note_time_box(number, &request.account, request.staleness.now_ms)?;

        Ok(Claimed {
            entry: ledger.entry(number)?,
            passed,
            released,
            replaced,
        })
    }

    async fn add_note(
        &self,
        project: &ProjectAccess,
        number: u64,
        proof: SecretHash,
        actor: &Account,
        note: Note,
        at_ms: u64,
    ) -> Result<Noted, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let session = ledger.proven_session(number, &proof)?;
        ledger.touch(number, at_ms);
        ledger.mark_held(number, note.held);
        let seq = ledger.append(
            Subject::task(number),
            EventKind::NoteAdded,
            actor,
            session,
            Some(note.text),
            at_ms,
        );
        let passed = ledger.note_time_box(number, actor, at_ms)?;

        Ok(Noted { passed, seq })
    }

    async fn finish_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        proof: SecretHash,
        actor: &Account,
        finish: Finish,
        at_ms: u64,
    ) -> Result<ClosedTask, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let session = ledger.proven_session(number, &proof)?;
        let task = ledger.entry(number)?.task;
        let produced: Vec<(u64, TaskStatus)> = ledger
            .tasks
            .iter()
            .filter(|produced| produced.follows_up == Some(number))
            .map(|produced| (produced.number, produced.status))
            .collect();
        checkpoint::check_finish(&task, &produced, &finish)?;
        finish.check_spike(&task)?;
        let review = finish.check_review(&task)?;
        let planned = review
            .as_ref()
            .map(|report| {
                let needs = review::needs(report);
                let facts = Facts {
                    milestones: needs
                        .milestones
                        .iter()
                        .filter_map(|found| {
                            ledger.milestone(*found).map(|kept| (*found, kept.clone()))
                        })
                        .collect(),
                    produced: produced.clone(),
                    statuses: needs
                        .tasks
                        .iter()
                        .filter_map(|other| ledger.status_of(*other).map(|status| (*other, status)))
                        .collect(),
                };

                review::plan(&task, report, &facts, at_ms)
            })
            .transpose()?;
        let confirmed = finish.confirms(
            &task,
            closing_check::is_check(number, task.milestone, &ledger.events),
        )?;
        let rewired = if task.kind != TaskKind::Checkpoint {
            link::check_result(&ledger.links_of(number), finish.result_url.as_deref())?;
            Vec::new()
        } else if finish.nothing_needed {
            Vec::new()
        } else {
            let open = checkpoint::open_numbers(&produced);
            checkpoint::rewire(number, &open, &ledger.open_graph().edges)?
        };
        task.check_gate(&project.project.key, When::AtLanding)?;
        decision_change::check_followed(
            number,
            &ledger.decisions_about(number),
            finish.work_follows_change,
        )?;
        if let (Some(report), Some(plan)) = (review, planned) {
            let earlier = ledger.lens_open_tasks(plan.lens);
            let proposed: Vec<u64> = plan
                .proposals
                .into_iter()
                .map(|proposal| ledger.insert(proposal))
                .collect();
            let still_open = review::still_open(&earlier, &report);
            ledger
                .review_records
                .push(report.record(plan.lens, number, at_ms, still_open, &proposed));
            ledger.append(
                Subject::task(number),
                EventKind::ReviewRecorded,
                actor,
                session.clone(),
                Some(plan.lens.as_str().to_owned()),
                at_ms,
            );
        }
        let summary = finish.summary.clone();
        ledger.close(number, TaskStatus::Done, &finish, confirmed, at_ms);
        ledger.append(
            Subject::task(number),
            EventKind::TaskFinished,
            actor,
            session.clone(),
            Some(summary),
            at_ms,
        );
        for added in rewired {
            ledger.dependencies.insert(added);
            ledger.append(
                Subject::task(added.task),
                EventKind::TaskDependencyAdded,
                actor,
                session.clone(),
                Some(dependency::event_body(added.depends_on)),
                at_ms,
            );
        }
        let settled = ledger.settle_emptied_milestone(number, actor, session, at_ms);

        Ok(ClosedTask {
            entry: ledger.entry(number)?,
            settled,
        })
    }

    async fn linked_tasks(
        &self,
        pull_request: &ClosedPullRequest,
        owners: &[u64],
    ) -> Result<Vec<LinkedTask>, SyncError> {
        let state = self.state();
        let mut linked: Vec<LinkedTask> = state
            .projects
            .iter()
            .filter(|(project, ledger)| {
                owners.contains(&project.owner) && pull_request.is_of(&ledger.project.repositories)
            })
            .flat_map(|(project, ledger)| {
                ledger
                    .tasks
                    .iter()
                    .filter(|task| {
                        task.status == TaskStatus::Open
                            && ledger
                                .links_of(task.number)
                                .iter()
                                .any(|link| pull_request.is_at(&link.target))
                    })
                    .map(|task| LinkedTask {
                        number: task.number,
                        project: project.clone(),
                    })
            })
            .collect();
        linked.sort_by(|left, right| {
            (&left.project.key, left.number).cmp(&(&right.project.key, right.number))
        });

        Ok(linked)
    }

    async fn apply_pull_request(
        &self,
        project: &ProjectAccess,
        number: u64,
        pull_request: &ClosedPullRequest,
        at_ms: u64,
    ) -> Result<Applied, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let TaskEntry { hold, task, .. } = ledger.entry(number)?;
        if !pull_request.is_of(&ledger.project.repositories) {
            return Ok(Applied::Unchanged);
        }
        let events: Vec<Event> = ledger
            .events
            .iter()
            .filter(|event| event.task == Some(number))
            .cloned()
            .collect();
        let outcome = pull_request.decide(
            &task,
            &ledger.links_of(number),
            &events,
            &ledger.decisions_about(number),
        );
        let actor = ledger.holder_or_owner(hold);
        let (applied, kind, body) = match outcome {
            PullRequestOutcome::Nothing => return Ok(Applied::Unchanged),
            PullRequestOutcome::Note(body) => (Applied::Noted, EventKind::NoteAdded, body),
            PullRequestOutcome::Finish(finish) => {
                ledger.close(number, TaskStatus::Done, &finish, false, at_ms);

                (Applied::Finished, EventKind::TaskFinished, finish.summary)
            }
        };
        ledger.append(Subject::task(number), kind, &actor, None, Some(body), at_ms);
        if applied == Applied::Finished {
            ledger.settle_emptied_milestone(number, &actor, None, at_ms);
        }

        Ok(applied)
    }

    async fn report_activity(
        &self,
        project: &ProjectAccess,
        number: u64,
        proof: SecretHash,
        at_ms: u64,
    ) -> Result<(), SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        ledger.proven_session(number, &proof)?;
        ledger.touch(number, at_ms);

        Ok(())
    }

    async fn release_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        releaser: Releaser,
        actor: &Account,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let (session, note) = match releaser {
            Releaser::Holder { note, proof } => (ledger.proven_session(number, &proof)?, note),
            Releaser::Administrator => {
                claim::check_held(&ledger.entry(number)?)?;

                (None, None)
            }
        };
        ledger.claims.remove(&number);
        ledger.append(
            Subject::task(number),
            EventKind::ClaimReleased,
            actor,
            session,
            note,
            at_ms,
        );

        Ok(ledger.entry(number)?)
    }

    async fn cancel_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        cancellation: &Cancellation,
        actor: &Account,
        at_ms: u64,
    ) -> Result<ClosedTask, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        task::check_open(&ledger.entry(number)?.task)?;
        ledger.close(
            number,
            TaskStatus::Canceled,
            &cancellation.outcome(),
            false,
            at_ms,
        );
        ledger.append(
            Subject::task(number),
            EventKind::TaskCanceled,
            actor,
            cancellation.session.clone(),
            Some(cancellation.reason.clone()),
            at_ms,
        );
        let settled =
            ledger.settle_emptied_milestone(number, actor, cancellation.session.clone(), at_ms);

        Ok(ClosedTask {
            entry: ledger.entry(number)?,
            settled,
        })
    }

    async fn start_work(
        &self,
        project: &ProjectAccess,
        mut work: Work,
    ) -> Result<Started, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        work.claim.takeover_decision = ledger.decision_of(Topic::Takeover).is_some();
        let project = ledger.project.clone();
        let tasks: Vec<TaskEntry> = ledger.entries().collect();
        let session_repository = repository::of_session(&project.repositories, &work.repository);
        let (number, created) =
            match work::decide(&work, &project.id.key, &tasks, &ledger.milestones)? {
                Start::Claim { decision, number } => {
                    ledger.grant(number, &work.claim, decision);
                    let unnamed = ledger.entry(number)?.task.repository.is_none();
                    if let Some(named) = session_repository.filter(|_| unnamed) {
                        let account = work.claim.account.clone();
                        let session = work.claim.session.clone();
                        let at_ms = work.claim.staleness.now_ms;
                        ledger.name_repository(number, &named, &account, session, at_ms);
                    }

                    (number, false)
                }
                Start::Create { milestone, wording } => {
                    let number = ledger.insert(NewTask {
                        body: None,
                        follows_up: None,
                        kind: KindChange::default(),
                        links: Vec::new(),
                        creator: work.claim.account.clone(),
                        depends_on: Vec::new(),
                        draft: wording.under(milestone),
                        guard: None,
                        repository: session_repository,
                        session: None,
                        staleness: work.claim.staleness,
                        claim: Some(work.claim),
                    });

                    (number, true)
                }
            };
        let entry = ledger.entry(number)?;
        let dependencies: Vec<TaskEntry> = ledger
            .dependencies_of(number)
            .into_iter()
            .filter_map(|dependency| ledger.entry(dependency).ok())
            .collect();
        let links = ledger.links_of(number);
        let open: Vec<TaskEntry> = ledger
            .entries()
            .filter(|entry| entry.task.status == TaskStatus::Open)
            .collect();

        Ok(Started {
            created,
            dependencies,
            milestone: milestone::named(entry.task.milestone, &ledger.milestones)?.clone(),
            entry,
            links,
            unmet: ledger.unmet_of(&open),
            open,
            project,
        })
    }

    async fn create_token(&self, token: NewToken) -> Result<Token, SyncError> {
        Ok(self.state().store_token(token))
    }

    async fn list_tokens(&self, github_id: u64) -> Result<Vec<Token>, SyncError> {
        let state = self.state();
        let mut tokens: Vec<Token> = state
            .tokens
            .values()
            .filter(|token| token.account.github_id == github_id && token.expires_at_ms.is_none())
            .cloned()
            .collect();
        tokens.sort_by(|left, right| {
            (right.created_at_ms, &right.id).cmp(&(left.created_at_ms, &left.id))
        });

        Ok(tokens)
    }

    async fn revoke_token(&self, github_id: u64, token_id: &str) -> Result<(), SyncError> {
        let mut state = self.state();
        state
            .tokens
            .retain(|_, token| token.account.github_id != github_id || token.id != token_id);

        Ok(())
    }

    async fn revoke_all_tokens(&self, github_id: u64) -> Result<(), SyncError> {
        self.state()
            .tokens
            .retain(|_, token| token.account.github_id != github_id);

        Ok(())
    }

    async fn members(&self, project: &ProjectAccess, now_ms: u64) -> Result<Members, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;
        let invitations = if ledger.role_of(project.member) == Some(MemberRole::Owner) {
            ledger
                .invitations
                .iter()
                .filter(|invitation| invitation.is_pending(now_ms))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };

        Ok(Members {
            invitations,
            members: ledger.members.values().cloned().collect(),
        })
    }

    async fn invite(
        &self,
        project: &ProjectAccess,
        invitation: Invitation,
    ) -> Result<Invitation, SyncError> {
        let mut state = self.state();
        let now_ms = invitation.invited_at_ms;
        let received_elsewhere = state.received_elsewhere(invitation.invitee, project, now_ms);
        let ledger = state.ledger_mut(project)?;
        let role = ledger
            .role_of(project.member)
            .ok_or(Refusal::ProjectNotFound)?;
        ledger
            .invitations
            .retain(|pending| pending.is_pending(now_ms));
        let members: Vec<u64> = ledger.members.keys().copied().collect();
        let pending: Vec<u64> = ledger
            .invitations
            .iter()
            .map(|pending| pending.invitee)
            .collect();
        member::check_invite(
            role,
            InviteContext {
                members: &members,
                pending: &pending,
                received_elsewhere,
            },
            invitation.invitee,
        )?;
        if let Some(renewed) = ledger
            .invitations
            .iter_mut()
            .find(|pending| pending.invitee == invitation.invitee)
        {
            *renewed = Invitation {
                id: renewed.id.clone(),
                ..invitation
            };

            return Ok(renewed.clone());
        }
        ledger.invitations.push(invitation.clone());

        Ok(invitation)
    }

    async fn revoke_invitation(
        &self,
        project: &ProjectAccess,
        id: &InvitationId,
        now_ms: u64,
    ) -> Result<(), SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        member::check_owner(
            ledger
                .role_of(project.member)
                .ok_or(Refusal::ProjectNotFound)?,
        )?;
        let position = ledger
            .invitations
            .iter()
            .position(|invitation| &invitation.id == id && invitation.is_pending(now_ms))
            .ok_or(Refusal::InvitationNotFound)?;
        ledger.invitations.remove(position);

        Ok(())
    }

    async fn invitations(&self, invitee: u64, now_ms: u64) -> Result<Vec<Received>, SyncError> {
        let state = self.state();
        let mut received: Vec<Received> = state
            .projects
            .values()
            .flat_map(|ledger| {
                ledger
                    .invitations
                    .iter()
                    .filter(move |invitation| {
                        invitation.invitee == invitee && invitation.is_pending(now_ms)
                    })
                    .map(|invitation| Received {
                        invitation: invitation.clone(),
                        project: ledger.project.clone(),
                    })
            })
            .collect();
        received.sort_by(|left, right| {
            (left.invitation.invited_at_ms, &left.invitation.id)
                .cmp(&(right.invitation.invited_at_ms, &right.invitation.id))
        });

        Ok(received)
    }

    async fn accept_invitation(
        &self,
        invitee: u64,
        id: &InvitationId,
        now_ms: u64,
    ) -> Result<Project, SyncError> {
        let mut state = self.state();
        let (project, invited_by) = state
            .pending(invitee, id, now_ms)
            .ok_or(Refusal::InvitationNotFound)?;
        let members = state
            .projects
            .get(&project)
            .map_or(0, |ledger| ledger.members.len());
        member::check_member_room(members)?;
        let ledger = state
            .projects
            .get_mut(&project)
            .ok_or(Refusal::InvitationNotFound)?;
        ledger.invitations.retain(|invitation| &invitation.id != id);
        ledger.members.insert(
            invitee,
            Member {
                added_at_ms: now_ms,
                added_by: invited_by,
                github_id: invitee,
                role: MemberRole::Member,
            },
        );

        Ok(ledger.project.clone())
    }

    async fn decline_invitation(
        &self,
        invitee: u64,
        id: &InvitationId,
        now_ms: u64,
    ) -> Result<(), SyncError> {
        let mut state = self.state();
        let (project, _) = state
            .pending(invitee, id, now_ms)
            .ok_or(Refusal::InvitationNotFound)?;
        if let Some(ledger) = state.projects.get_mut(&project) {
            ledger.invitations.retain(|invitation| &invitation.id != id);
        }

        Ok(())
    }

    async fn remove_member(
        &self,
        project: &ProjectAccess,
        departing: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Departure, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let role = ledger
            .role_of(project.member)
            .ok_or(Refusal::ProjectNotFound)?;
        let departure =
            member::check_removal(project.member, role, departing, ledger.role_of(departing))?;
        let mut held: Vec<(u64, String)> = ledger
            .claims
            .iter()
            .filter(|(_, claim)| claim.hold.account.github_id == departing)
            .map(|(number, claim)| (*number, claim.hold.account.github_login.clone()))
            .collect();
        held.sort_unstable();
        for (number, login) in held {
            ledger.claims.remove(&number);
            ledger.append(
                Subject::task(number),
                EventKind::ClaimReleased,
                actor,
                None,
                Some(departure.note(&login)),
                at_ms,
            );
        }
        let waits: Vec<(u64, Change)> = ledger
            .tasks
            .iter()
            .filter_map(|task| {
                let change = block::depart(task.blocked.as_ref()?, departing)?;

                Some((task.number, change))
            })
            .collect();
        for (number, change) in waits {
            ledger.set_blocked(number, change.blocked.as_ref());
            ledger.append(
                Subject::task(number),
                change.kind,
                actor,
                None,
                change.body,
                at_ms,
            );
        }
        ledger.members.remove(&departing);

        Ok(departure)
    }

    async fn member_logins(&self, project: &ProjectAccess) -> Result<Vec<KnownLogin>, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;
        let listed = state.roster.values().map(|member| KnownLogin {
            account: member.account(),
            seen_at_ms: member.added_at_ms,
        });
        let connected = state.tokens.values().map(|token| KnownLogin {
            account: token.account.clone(),
            seen_at_ms: token.created_at_ms,
        });
        let holders = ledger.claims.values().map(|claim| KnownLogin {
            account: claim.hold.account.clone(),
            seen_at_ms: claim.hold.claimed_at_ms,
        });
        let creators = ledger.tasks.iter().filter_map(|task| {
            Some(KnownLogin {
                account: Account {
                    github_id: task.created_by_github_id?,
                    github_login: task.created_by.clone(),
                },
                seen_at_ms: task.created_at_ms,
            })
        });

        Ok(listed
            .chain(connected)
            .chain(holders)
            .chain(creators)
            .filter(|known| ledger.role_of(known.account.github_id).is_some())
            .collect())
    }

    async fn transfer_ownership(
        &self,
        project: &ProjectAccess,
        heir: u64,
    ) -> Result<(), SyncError> {
        let mut state = self.state();
        let ledger = state.ledger(project)?;
        let role = ledger
            .role_of(project.member)
            .ok_or(Refusal::ProjectNotFound)?;
        member::check_transfer(project.member, role, heir, ledger.role_of(heir))?;
        // The project's owner is part of the key it is stored under.
        let mut ledger = state
            .projects
            .remove(&project.project)
            .ok_or(Refusal::ProjectNotFound)?;
        for (github_id, role) in [
            (project.member, MemberRole::Member),
            (heir, MemberRole::Owner),
        ] {
            if let Some(member) = ledger.members.get_mut(&github_id) {
                member.role = role;
            }
        }
        ledger.project.id.owner = heir;
        state.projects.insert(ledger.project.id.clone(), ledger);

        Ok(())
    }

    async fn project_heads(&self) -> Result<Vec<ProjectHead>, SyncError> {
        let state = self.state();
        let mut heads: Vec<ProjectHead> = state
            .projects
            .iter()
            .map(|(project, ledger)| ProjectHead {
                latest_seq: u64::try_from(ledger.events.len()).unwrap_or(u64::MAX),
                members: u64::try_from(ledger.members.len()).unwrap_or(u64::MAX),
                project: project.clone(),
            })
            .collect();
        heads.sort_by(|left, right| left.project.key.cmp(&right.project.key));

        Ok(heads)
    }

    async fn onboarding_funnel(&self, window: Window) -> Result<OnboardingFunnel, SyncError> {
        let state = self.state();
        let mut funnel = OnboardingFunnel::new(window.from_ms, window.to_ms);
        for ledger in state.projects.values() {
            let created_at_ms = ledger.project.created_at_ms;
            if created_at_ms < window.from_ms || created_at_ms >= window.to_ms {
                continue;
            }
            let events: Vec<_> = ledger.events.iter().map(Event::to_api).collect();
            funnel.count(&funnel::reached(created_at_ms, &events));
        }

        Ok(funnel)
    }

    async fn insert_notice(
        &self,
        project: &ProjectAccess,
        key: NoticeKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        ledger.entry(key.task)?;
        if ledger.notices.contains_key(&key) {
            return Ok(false);
        }
        ledger
            .notices
            .insert(key, Notice::new(key, due_at_ms, now_ms));

        Ok(true)
    }

    async fn due_notices(&self, now_ms: u64, limit: usize) -> Result<Vec<DueNotice>, SyncError> {
        Ok(due_in(
            &self.state(),
            |ledger| &ledger.notices,
            now_ms,
            limit,
        ))
    }

    async fn finish_notice(
        &self,
        project: &ProjectAccess,
        key: NoticeKey,
        ending: NoticeEnding,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;

        Ok(change_in(&mut ledger.notices, key, |notice| {
            notice.ended(ending, now_ms)
        }))
    }

    async fn reschedule_notice(
        &self,
        project: &ProjectAccess,
        key: NoticeKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;

        Ok(change_in(&mut ledger.notices, key, |notice| {
            notice.rescheduled(due_at_ms, now_ms)
        }))
    }

    async fn due_closures(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> Result<Vec<DueNotice<ClosureKey>>, SyncError> {
        Ok(due_in(
            &self.state(),
            |ledger| &ledger.closures,
            now_ms,
            limit,
        ))
    }

    async fn finish_closure(
        &self,
        project: &ProjectAccess,
        key: ClosureKey,
        ending: NoticeEnding,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;

        Ok(change_in(&mut ledger.closures, key, |notice| {
            notice.ended(ending, now_ms)
        }))
    }

    async fn reschedule_closure(
        &self,
        project: &ProjectAccess,
        key: ClosureKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;

        Ok(change_in(&mut ledger.closures, key, |notice| {
            notice.rescheduled(due_at_ms, now_ms)
        }))
    }

    async fn insert_stale_notice(
        &self,
        project: &ProjectAccess,
        key: StaleKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        ledger.entry(key.task)?;
        if ledger.stale_notices.contains_key(&key) {
            return Ok(false);
        }
        ledger
            .stale_notices
            .insert(key, Notice::new(key, due_at_ms, now_ms));

        Ok(true)
    }

    async fn due_stale_notices(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> Result<Vec<DueNotice<StaleKey>>, SyncError> {
        Ok(due_in(
            &self.state(),
            |ledger| &ledger.stale_notices,
            now_ms,
            limit,
        ))
    }

    async fn finish_stale_notice(
        &self,
        project: &ProjectAccess,
        key: StaleKey,
        ending: NoticeEnding,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;

        Ok(change_in(&mut ledger.stale_notices, key, |notice| {
            notice.ended(ending, now_ms)
        }))
    }

    async fn reschedule_stale_notice(
        &self,
        project: &ProjectAccess,
        key: StaleKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;

        Ok(change_in(&mut ledger.stale_notices, key, |notice| {
            notice.rescheduled(due_at_ms, now_ms)
        }))
    }

    async fn undelivered_notices(&self, project: &ProjectAccess) -> Result<u64, SyncError> {
        Ok(undelivered(self.state().ledger(project)?.notice_endings()))
    }

    async fn other_claims(
        &self,
        project: &ProjectAccess,
        handled: u64,
        staleness: Staleness,
        limit: usize,
    ) -> Result<OtherClaims, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;
        let session = ledger
            .events
            .iter()
            .rev()
            .find(|event| {
                event.task == Some(handled) && claim::HANDLING_EVENTS.contains(&event.kind)
            })
            .and_then(|event| event.session.as_deref());

        Ok(OtherClaims::of(
            &ledger.held_entries(),
            project.member,
            (handled, session),
            staleness,
            limit,
        ))
    }

    async fn account_waits(
        &self,
        project: &ProjectAccess,
        login: &str,
        limit: usize,
    ) -> Result<AccountWaits, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;
        let waits = ledger
            .tasks
            .iter()
            .filter(|task| task.status == TaskStatus::Open)
            .filter_map(|task| {
                let blocked = task.blocked.clone()?;

                matches!(blocked.waits_on, Wait::Person { .. }).then(|| PersonWait {
                    blocked,
                    blocked_by: ledger.blocker_of(task),
                    task: task.number,
                })
            });

        Ok(AccountWaits::of(waits, (project.member, login), limit))
    }

    async fn next_waits(&self, limit: usize) -> Result<Vec<NextWait>, SyncError> {
        let state = self.state();
        let mut waits: Vec<NextWait> = state
            .projects
            .iter()
            .flat_map(|(project, ledger)| {
                ledger
                    .tasks
                    .iter()
                    .filter_map(|task| NextWait::of(project, task))
                    .filter(|wait| {
                        wait.recipient_github_id.is_none()
                            || !ledger.has_wait_notice(wait.task, wait.check_at_ms)
                    })
            })
            .collect();
        waits.sort_by(|left, right| {
            (left.check_at_ms, &left.project.key, left.task).cmp(&(
                right.check_at_ms,
                &right.project.key,
                right.task,
            ))
        });
        waits.truncate(limit);

        Ok(waits)
    }

    async fn end_date_wait(
        &self,
        project: &ProjectAccess,
        number: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let task = ledger.entry(number)?.task;
        let Some(change) = wait::date_passed(&task, now_ms) else {
            return Ok(false);
        };
        let actor = ledger.blocker_of(&task);
        ledger.set_blocked(number, change.blocked.as_ref());
        ledger.touch(number, now_ms);
        ledger.append_by(
            Subject::task(number),
            change.kind,
            (&actor, Some(wait::SESSION.to_owned())),
            change.body,
            now_ms,
        );

        Ok(true)
    }

    async fn next_claim_releases(
        &self,
        stale_after_ms: u64,
        limit: usize,
    ) -> Result<Vec<NextRelease>, SyncError> {
        let state = self.state();
        let mut releases = Vec::new();
        for (project, ledger) in &state.projects {
            let warnings = ledger.claim_warnings();
            for number in ledger.claims.keys().copied() {
                let entry = ledger.entry(number)?;
                let warned_at_ms = warnings.get(&number).copied();
                let quiet = QuietClaim::of(&entry, warned_at_ms, stale_after_ms);
                releases.extend(quiet.map(|quiet| NextRelease {
                    at_ms: quiet.next().0,
                    project: project.clone(),
                    task: number,
                }));
            }
        }

        Ok(claim::earliest_releases(releases, limit))
    }

    async fn advance_claim_release(
        &self,
        project: &ProjectAccess,
        number: u64,
        staleness: Staleness,
    ) -> Result<Option<ReleaseStep>, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let entry = ledger.entry(number)?;
        let warned_at_ms = ledger.claim_warnings().get(&number).copied();
        let Some(event) = QuietClaim::of(&entry, warned_at_ms, staleness.stale_after_ms)
            .and_then(|quiet| quiet.due(staleness.now_ms))
        else {
            return Ok(None);
        };
        if event.step == ReleaseStep::Release {
            ledger.claims.remove(&number);
        }
        ledger.append_by(
            Subject::task(number),
            event.kind,
            (&event.actor, Some(claim::RELEASE_SESSION.to_owned())),
            Some(event.body),
            staleness.now_ms,
        );

        Ok(Some(event.step))
    }

    async fn claim_warnings(
        &self,
        project: &ProjectAccess,
    ) -> Result<BTreeMap<u64, u64>, SyncError> {
        let state = self.state();

        Ok(state.ledger(project)?.claim_warnings())
    }

    async fn empty_milestones(
        &self,
        project: &ProjectAccess,
    ) -> Result<Vec<EmptyMilestone>, SyncError> {
        let state = self.state();
        let mut empty = state.ledger(project)?.empty_milestones();
        empty.sort_by_key(|milestone| (milestone.position, milestone.number));

        Ok(empty)
    }

    async fn next_closing_checks(&self, limit: usize) -> Result<Vec<NextCheck>, SyncError> {
        let state = self.state();
        let empty = state.projects.iter().flat_map(|(project, ledger)| {
            ledger
                .empty_milestones()
                .into_iter()
                .map(|milestone| (project.clone(), milestone))
        });

        Ok(empty_milestone::earliest_checks(empty, limit))
    }

    async fn file_closing_check(
        &self,
        project: &ProjectAccess,
        milestone: u64,
        now_ms: u64,
    ) -> Result<Option<u64>, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let due = ledger
            .empty_milestones()
            .into_iter()
            .filter(|empty| empty.number == milestone)
            .filter_map(|empty| empty.check_at_ms())
            .any(|at_ms| at_ms <= now_ms);

        Ok(due.then(|| ledger.file_check(milestone, now_ms)).flatten())
    }

    async fn released_tasks(
        &self,
        project: &ProjectAccess,
    ) -> Result<BTreeMap<u64, ReleasedTask>, SyncError> {
        let state = self.state();

        Ok(state.ledger(project)?.released_tasks())
    }

    async fn followed_tasks(
        &self,
        project: &ProjectAccess,
    ) -> Result<BTreeMap<u64, Followed>, SyncError> {
        let state = self.state();

        Ok(state.ledger(project)?.followed_tasks())
    }

    async fn insert_wait_notice(
        &self,
        project: &ProjectAccess,
        key: WaitKey,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let task = ledger.entry(key.task)?.task;
        if wait::awaited_block(&task, key).is_none()
            || ledger.has_wait_notice(key.task, key.check_at_ms)
        {
            return Ok(false);
        }
        ledger
            .wait_notices
            .insert(key, Notice::new(key, now_ms, now_ms));

        Ok(true)
    }

    async fn next_wait_notices(&self, limit: usize) -> Result<Vec<DueNotice<WaitKey>>, SyncError> {
        Ok(due_in(
            &self.state(),
            |ledger| &ledger.wait_notices,
            u64::MAX,
            limit,
        ))
    }

    async fn change_wait_notice(
        &self,
        project: &ProjectAccess,
        key: WaitKey,
        change: NoticeChange,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;

        Ok(change_in(&mut ledger.wait_notices, key, |notice| {
            notice.changed(change, now_ms)
        }))
    }

    async fn sent_wait_notices(
        &self,
        recipient_github_id: u64,
        after_ms: u64,
    ) -> Result<Vec<SentWait>, SyncError> {
        let state = self.state();
        let mut sent: Vec<SentWait> = state
            .projects
            .iter()
            .flat_map(|(project, ledger)| {
                ledger
                    .wait_notices
                    .values()
                    .filter(|notice| {
                        notice.status == NoticeStatus::Sent
                            && notice.key.recipient_github_id == recipient_github_id
                            && notice.updated_at_ms > after_ms
                    })
                    .map(|notice| SentWait {
                        project: project.key.clone(),
                        sent_at_ms: notice.updated_at_ms,
                        task: notice.key.task,
                    })
            })
            .collect();
        sent.sort_by(|left, right| {
            (right.sent_at_ms, &left.project, left.task).cmp(&(
                left.sent_at_ms,
                &right.project,
                right.task,
            ))
        });

        Ok(sent)
    }

    async fn insert_decision_digest(
        &self,
        project: &ProjectAccess,
        key: DigestKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        if ledger.record_of(key.through_seq).is_none() {
            return Err(notice::no_such_decision().into());
        }
        if ledger.digests.range(key..).next().is_some() {
            return Ok(false);
        }
        ledger
            .digests
            .insert(key, Notice::new(key, due_at_ms, now_ms));

        Ok(true)
    }

    async fn decision_digests(
        &self,
        project: &ProjectAccess,
    ) -> Result<Vec<Notice<DigestKey>>, SyncError> {
        Ok(self
            .state()
            .ledger(project)?
            .digests
            .values()
            .copied()
            .collect())
    }

    async fn due_decision_digests(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> Result<Vec<DueNotice<DigestKey>>, SyncError> {
        Ok(due_in(
            &self.state(),
            |ledger| &ledger.digests,
            now_ms,
            limit,
        ))
    }

    async fn change_decision_digest(
        &self,
        project: &ProjectAccess,
        key: DigestKey,
        change: NoticeChange,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;

        Ok(change_in(&mut ledger.digests, key, |digest| {
            digest.changed(change, now_ms)
        }))
    }

    async fn authenticate(
        &self,
        hash: SecretHash,
        now_ms: u64,
    ) -> Result<Option<AuthenticatedToken>, SyncError> {
        let mut state = self.state();
        let Some(token) = state.tokens.get_mut(&hash) else {
            return Ok(None);
        };
        if token.expires_at_ms.is_some_and(|exp| exp <= now_ms) {
            return Ok(None);
        }
        if token::records_use(token.last_used_at_ms, now_ms) {
            token.last_used_at_ms = Some(now_ms);
        }

        Ok(Some(AuthenticatedToken {
            account: token.account.clone(),
            project_key: token.project_key.clone(),
        }))
    }

    async fn add_roster_member(&self, login: &str, now_ms: u64) -> Result<RosterMember, SyncError> {
        let mut state = self.state();
        if state
            .roster
            .values()
            .any(|member| roster::same_login(&member.login, login))
        {
            return Err(roster::login_taken().into());
        }
        let member = RosterMember {
            added_at_ms: now_ms,
            id: roster::FIRST_ID + state.roster_issued,
            login: login.to_owned(),
        };
        state.roster_issued += 1;
        state.roster.insert(member.id, member.clone());

        Ok(member)
    }

    async fn roster(&self) -> Result<Vec<RosterMember>, SyncError> {
        Ok(self.state().roster.values().cloned().collect())
    }

    async fn remove_roster_member(&self, id: u64) -> Result<(), SyncError> {
        let mut state = self.state();
        if !state.roster.contains_key(&id) {
            return Err(Refusal::MemberNotFound.into());
        }
        if state.joined(id).next().is_some() {
            return Err(roster::still_in_a_project().into());
        }
        state.roster.remove(&id);
        state
            .tokens
            .retain(|_, token| token.account.github_id != id);

        Ok(())
    }

    async fn create_roster_token(&self, token: NewToken) -> Result<Token, SyncError> {
        let mut state = self.state();
        let listed = state
            .roster
            .get(&token.token.account.github_id)
            .is_some_and(|member| member.login == token.token.account.github_login);
        if !listed {
            return Err(Refusal::MemberNotFound.into());
        }

        Ok(state.store_token(token))
    }

    async fn report_worker(
        &self,
        github_id: u64,
        report: WorkerReport,
        now_ms: u64,
    ) -> Result<Reported, SyncError> {
        let mut state = self.state();
        let key = (github_id, worker::key(&report.name));
        if !state.workers.contains_key(&key) {
            let held = state
                .workers
                .keys()
                .filter(|(account, _)| *account == github_id)
                .count();
            worker::check_room(held)?;
        }
        let reported = Reported {
            report,
            reported_at_ms: now_ms,
        };
        state.workers.insert(key, reported.clone());

        Ok(reported)
    }

    async fn workers(&self, github_id: u64) -> Result<Vec<Reported>, SyncError> {
        Ok(self.state().workers_of(github_id).cloned().collect())
    }

    async fn worker_claims(&self, github_id: u64) -> Result<Vec<WorkerClaim>, SyncError> {
        let state = self.state();
        let mut claims: Vec<WorkerClaim> = state
            .joined(github_id)
            .flat_map(|ledger| {
                ledger
                    .claims
                    .iter()
                    .filter(|(_, live)| {
                        live.hold.account.github_id == github_id && live.hold.worker.is_some()
                    })
                    .filter_map(|(number, live)| {
                        let entry = ledger.entry(*number).ok()?;

                        Some(WorkerClaim {
                            hold: live.hold.clone(),
                            number: *number,
                            project: ledger.project.id.key.clone(),
                            title: entry.task.title,
                        })
                    })
            })
            .collect();
        claims.sort_by(|left, right| {
            (left.project.as_str(), left.number).cmp(&(right.project.as_str(), right.number))
        });

        Ok(claims)
    }

    async fn remove_worker(
        &self,
        github_id: u64,
        name: &str,
        now_ms: u64,
    ) -> Result<(), SyncError> {
        let mut state = self.state();
        let key = (github_id, worker::key(name));
        let reported = state.workers.get(&key).ok_or(Refusal::WorkerNotFound)?;
        worker::check_removal(reported, now_ms)?;
        state.workers.remove(&key);

        Ok(())
    }

    async fn report_usage(
        &self,
        project: &ProjectAccess,
        number: u64,
        report: UsageReport,
        reporter: &Account,
        at_ms: u64,
    ) -> Result<UsageChange, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let change = usage::report(ledger.usage_of(number)?, report, reporter, at_ms)?;
        ledger.usage.insert(number, change.sources.clone());

        Ok(change)
    }

    async fn remove_usage(
        &self,
        project: &ProjectAccess,
        number: u64,
        source: (u64, &str),
    ) -> Result<UsageChange, SyncError> {
        let mut state = self.state();
        let ledger = state.ledger_mut(project)?;
        let role = ledger
            .role_of(project.member)
            .ok_or(Refusal::ProjectNotFound)?;
        let held = ledger.usage_of(number)?;
        let change = usage::remove(held, source, (project.member, role))?;
        ledger.usage.insert(number, change.sources.clone());

        Ok(change)
    }

    async fn task_usage(
        &self,
        project: &ProjectAccess,
        number: u64,
    ) -> Result<Vec<SourceUsage>, SyncError> {
        let state = self.state();

        Ok(state.ledger(project)?.usage_of(number)?)
    }

    async fn milestone_usage(
        &self,
        project: &ProjectAccess,
        number: u64,
    ) -> Result<MilestoneUsage, SyncError> {
        let state = self.state();
        let ledger = state.ledger(project)?;
        ledger.existing_milestone(number)?;
        let tasks: Vec<u64> = ledger
            .entries()
            .filter(|entry| entry.task.milestone == number)
            .map(|entry| entry.task.number)
            .collect();
        let reports = tasks
            .iter()
            .filter_map(|task| ledger.usage.get(task))
            .map(Vec::as_slice);

        Ok(MilestoneUsage::of(tasks.len() as u64, reports))
    }
}

/// Everything the store holds.
#[derive(Default)]
pub(super) struct State {
    /// Every project, by key and then owner.
    pub(super) projects: BTreeMap<ProjectId, Ledger>,
    /// The roster's members, by identifier.
    pub(super) roster: BTreeMap<u64, RosterMember>,
    /// How many identifiers the roster issued, so a removed member's is
    /// never issued again.
    pub(super) roster_issued: u64,
    /// Live tokens by the hash of their secret.
    pub(super) tokens: HashMap<SecretHash, Token>,
    /// The workers, by the account and the lowercase name.
    pub(super) workers: BTreeMap<(u64, String), Reported>,
}

impl State {
    /// Returns the workers of the account `github_id`, by lowercase name.
    fn workers_of(&self, github_id: u64) -> impl Iterator<Item = &Reported> {
        self.workers
            .range((github_id, String::new())..)
            .take_while(move |((account, _), _)| *account == github_id)
            .map(|(_, reported)| reported)
    }

    /// Returns the names of the account `github_id`'s workers, which a claim
    /// that names a worker is checked against.
    fn worker_names(&self, github_id: u64) -> Vec<String> {
        self.workers_of(github_id)
            .map(|reported| reported.report.name.clone())
            .collect()
    }

    /// Stores `token`, after dropping the expired ephemeral tokens of its
    /// account.
    fn store_token(&mut self, token: NewToken) -> Token {
        let github_id = token.token.account.github_id;
        let now_ms = token.token.created_at_ms;
        self.tokens.retain(|_, existing| {
            existing.account.github_id != github_id
                || existing.expires_at_ms.is_none_or(|exp| exp > now_ms)
        });
        self.tokens.insert(token.hash, token.token.clone());

        token.token
    }

    /// Stores `project` with its owner as its only member and seeds `seed`
    /// in the same step.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectExists` when a project of any account has its
    /// key, as a database store does.
    fn insert(&mut self, project: Project, seed: Seed) -> Result<(), Refusal> {
        if self.named(&project.id.key).is_some() {
            return Err(Refusal::ProjectExists);
        }
        let mut ledger = Ledger {
            claims: HashMap::new(),
            decisions: Vec::new(),
            digests: BTreeMap::new(),
            records: Vec::new(),
            dependencies: BTreeSet::new(),
            embeddings: HashMap::new(),
            links: HashMap::new(),
            events: Vec::new(),
            ideas: Vec::new(),
            review_records: Vec::new(),
            review_schedules: Vec::new(),
            runs: BTreeMap::new(),
            invitations: Vec::new(),
            members: BTreeMap::from([(
                project.id.owner,
                Member {
                    added_at_ms: project.created_at_ms,
                    added_by: project.id.owner,
                    github_id: project.id.owner,
                    role: MemberRole::Owner,
                },
            )]),
            milestones: Vec::new(),
            notices: BTreeMap::new(),
            closures: BTreeMap::new(),
            stale_notices: BTreeMap::new(),
            wait_notices: BTreeMap::new(),
            project: project.clone(),
            tasks: Vec::new(),
            usage: BTreeMap::new(),
        };
        if let Some(milestone) = seed.milestone {
            ledger.insert_milestone(milestone)?;
        }
        for mut task in seed.tasks {
            task.repository =
                repository::file(&ledger.project.repositories, task.repository.as_deref())?;
            ledger.insert(task);
        }
        self.projects.insert(project.id, ledger);

        Ok(())
    }

    /// Returns what the account `github_id` has when an agent creates a
    /// project for it at `at_ms`.
    fn holdings(&self, github_id: u64, at_ms: u64) -> Holdings {
        let (from_ms, to_ms) = idea::day_of(at_ms);
        let projects = || self.projects.values().map(|ledger| &ledger.project);

        Holdings {
            created_that_day: projects()
                .filter(|project| {
                    project.created_by == github_id
                        && (from_ms..to_ms).contains(&project.created_at_ms)
                })
                .count(),
            owned: projects()
                .filter(|project| project.id.owner == github_id)
                .count(),
        }
    }

    /// Returns the ledgers of the projects the account `member` is a member
    /// of, whoever owns them, by key and then owner.
    fn joined(&self, member: u64) -> impl Iterator<Item = &Ledger> {
        self.projects
            .values()
            .filter(move |ledger| ledger.members.contains_key(&member))
    }

    /// Returns the ledger of the one project with `key`, whoever owns it
    /// and whoever asks, if there is one.
    fn named(&self, key: &ProjectKey) -> Option<&Ledger> {
        self.projects
            .values()
            .find(|ledger| &ledger.project.id.key == key)
    }

    /// Returns the ledger of the project `access` names when its account is
    /// one of the project's members: the one check every read makes.
    fn ledger(&self, access: &ProjectAccess) -> Result<&Ledger, Refusal> {
        self.projects
            .get(&access.project)
            .filter(|ledger| ledger.members.contains_key(&access.member))
            .ok_or(Refusal::ProjectNotFound)
    }

    /// Returns the ledger of the project `access` names to change, when its
    /// account is one of the project's members: the one check every write
    /// makes.
    fn ledger_mut(&mut self, access: &ProjectAccess) -> Result<&mut Ledger, Refusal> {
        self.projects
            .get_mut(&access.project)
            .filter(|ledger| ledger.members.contains_key(&access.member))
            .ok_or(Refusal::ProjectNotFound)
    }

    /// Returns how many invitations of projects other than the one `access`
    /// names the account `invitee` holds pending at `now_ms`.
    fn received_elsewhere(&self, invitee: u64, access: &ProjectAccess, now_ms: u64) -> usize {
        self.projects
            .iter()
            .filter(|(project, _)| **project != access.project)
            .flat_map(|(_, ledger)| &ledger.invitations)
            .filter(|invitation| invitation.invitee == invitee && invitation.is_pending(now_ms))
            .count()
    }

    /// Returns the project and the inviting owner of the invitation `id` of
    /// the account `invitee` pending at `now_ms`, if there is one.
    fn pending(&self, invitee: u64, id: &InvitationId, now_ms: u64) -> Option<(ProjectId, u64)> {
        self.projects.iter().find_map(|(project, ledger)| {
            ledger
                .invitations
                .iter()
                .find(|invitation| {
                    &invitation.id == id
                        && invitation.invitee == invitee
                        && invitation.is_pending(now_ms)
                })
                .map(|invitation| (project.clone(), invitation.invited_by))
        })
    }
}

/// One project's tasks, live claims, and events.
#[derive(Clone)]
pub(super) struct Ledger {
    /// Live claims by task number.
    pub(super) claims: HashMap<u64, LiveClaim>,
    /// Its standing decisions, ordered by topic.
    pub(super) decisions: Vec<StandingDecision>,
    /// Its decision digests by key, in every status.
    pub(super) digests: BTreeMap<DigestKey, Notice<DigestKey>>,
    /// Its recorded decisions, by `seq`, the ended ones too.
    pub(super) records: Vec<KeptDecision>,
    /// Its review records, oldest first.
    pub(super) review_records: Vec<ReviewRecord>,
    /// Its review schedules, ordered by lens.
    pub(super) review_schedules: Vec<ReviewSchedule>,
    /// Every task's dependencies.
    pub(super) dependencies: BTreeSet<Edge>,
    /// The vectors of the tasks that have one, by number, each with the
    /// model that made it.
    pub(super) embeddings: HashMap<u64, (String, Vec<f32>)>,
    /// Every task's links by number, in the order they were added.
    pub(super) links: HashMap<u64, Vec<TaskLink>>,
    /// Oldest first; an event's `seq` is its position counted from 1.
    pub(super) events: Vec<Event>,
    /// Its ideas in the order they were submitted.
    pub(super) ideas: Vec<Idea>,
    /// The runs that took its ideas, by identifier.
    pub(super) runs: BTreeMap<String, IdeaRun>,
    /// Its invitations, oldest first; expired ones stay until the project's
    /// next invitation, and no read answers them.
    pub(super) invitations: Vec<Invitation>,
    /// Its members by GitHub identifier, its owner among them.
    pub(super) members: BTreeMap<u64, Member>,
    /// By number; a milestone's number is its position counted from 1.
    pub(super) milestones: Vec<Milestone>,
    /// Its question notices by key, in every status.
    pub(super) notices: BTreeMap<NoticeKey, Notice>,
    /// Its milestone-closed notices by key, in every status.
    pub(super) closures: BTreeMap<ClosureKey, Notice<ClosureKey>>,
    /// Its stale-claim notices by key, in every status.
    pub(super) stale_notices: BTreeMap<StaleKey, Notice<StaleKey>>,
    /// Its wait notices by key, in every status, one per task and date.
    pub(super) wait_notices: BTreeMap<WaitKey, Notice<WaitKey>>,
    pub(super) project: Project,
    /// By number; a task's number is its position counted from 1.
    pub(super) tasks: Vec<Task>,
    /// The reports of the usage of its tasks by task number, in the order of
    /// [`UsageChange::sources`].
    pub(super) usage: BTreeMap<u64, Vec<SourceUsage>>,
}

impl Ledger {
    /// Returns every task closed within the history's window at `now_ms`,
    /// done or canceled, with the events its forecast comparison follows
    /// from.
    fn closed_lives(&self, now_ms: u64) -> Vec<Closed> {
        let since_ms = window_start_ms(now_ms);
        let mut marks: HashMap<u64, Vec<(EventKind, u64)>> = HashMap::new();
        for event in &self.events {
            if let Some(task) = event
                .task
                .filter(|_| FORECAST_EVENT_KINDS.contains(&event.kind))
            {
                marks
                    .entry(task)
                    .or_default()
                    .push((event.kind, event.at_ms));
            }
        }

        self.tasks
            .iter()
            .filter_map(|task| {
                let closed_at_ms = task
                    .closed_at_ms
                    .filter(|closed_ms| *closed_ms >= since_ms)?;

                Some(Closed {
                    answered: task.human_input_recorded.is_some(),
                    closed_at_ms,
                    created_at_ms: task.created_at_ms,
                    level: task.human_input.as_ref().map(|forecast| forecast.level),
                    marks: marks.remove(&task.number).unwrap_or_default(),
                    milestone: Some(task.milestone),
                    number: task.number,
                    title: task.title.clone(),
                })
            })
            .collect()
    }

    /// Returns every task done within the history's window at `now_ms`, with
    /// the events its times follow from.
    fn done_lives(&self, now_ms: u64) -> Vec<DoneLife> {
        let since_ms = window_start_ms(now_ms);
        let mut marks: HashMap<u64, Vec<(EventKind, u64)>> = HashMap::new();
        for event in &self.events {
            if let Some(task) = event
                .task
                .filter(|_| TIMING_EVENT_KINDS.contains(&event.kind))
            {
                marks
                    .entry(task)
                    .or_default()
                    .push((event.kind, event.at_ms));
            }
        }

        self.tasks
            .iter()
            .filter(|task| task.status == TaskStatus::Done)
            .filter_map(|task| {
                let closed_at_ms = task
                    .closed_at_ms
                    .filter(|closed_ms| *closed_ms >= since_ms)?;

                Some(DoneLife {
                    closed_at_ms,
                    created_at_ms: task.created_at_ms,
                    marks: marks.remove(&task.number).unwrap_or_default(),
                    milestone: task.milestone,
                })
            })
            .collect()
    }

    /// Answers task `number`, whose forecast and recorded input are the ones
    /// given, from the project's standing decision of the forecast's topic
    /// when it matches them and no recorded decision settles it, recording it
    /// at `at_ms`.
    fn answer_from_decision(
        &mut self,
        number: u64,
        (forecast, recorded): (Option<&HumanInput>, Option<&HumanInputRecorded>),
        at_ms: u64,
    ) {
        let decision = forecast
            .and_then(|forecast| forecast.topic)
            .and_then(|topic| self.decision_of(topic))
            .filter(|decision| standing::matches(decision, forecast, recorded))
            .filter(|_| !self.is_settled(number))
            .cloned();
        if let Some(decision) = decision {
            self.record_decision(number, &decision, at_ms);
        }
    }

    /// Records the answer of `decision` as task `number`'s input and appends
    /// the `human_input_recorded` that says so, by the decision's setter.
    fn record_decision(&mut self, number: u64, decision: &StandingDecision, at_ms: u64) {
        let recording = standing::recording(decision);
        for stored in self.tasks.iter_mut().filter(|task| task.number == number) {
            stored.human_input_recorded = Some(recording.recorded.clone());
        }
        self.append_by(
            Subject::task(number),
            EventKind::HumanInputRecorded,
            (&decision.set_by, None),
            Some(recording.body),
            at_ms,
        );
    }

    /// Records `decision`, which the project has just come to keep, on every
    /// open task it answers: the tasks it matches and those whose answer it
    /// gave before, by ascending number.
    fn answer_open_tasks(&mut self, decision: &StandingDecision, at_ms: u64) {
        let answered: Vec<u64> = self
            .tasks
            .iter()
            .filter(|task| task.status == TaskStatus::Open && task.decided_seq.is_none())
            .filter(|task| {
                standing::answers(
                    decision,
                    task.human_input.as_ref(),
                    task.human_input_recorded.as_ref(),
                )
            })
            .map(|task| task.number)
            .collect();
        for number in answered {
            self.record_decision(number, decision, at_ms);
        }
    }

    /// Withdraws the answer of the decision of `topic`, which the project
    /// has just revoked as `actor`, from every open task that holds it, by
    /// ascending number.
    fn withdraw_decision_answers(&mut self, topic: Topic, actor: &Account, at_ms: u64) {
        let withdrawn: Vec<u64> = self
            .tasks
            .iter()
            .filter(|task| task.status == TaskStatus::Open)
            .filter(|task| standing::owns(topic, task.human_input_recorded.as_ref()))
            .map(|task| task.number)
            .collect();
        for number in withdrawn {
            self.withdraw_answer(number, topic, (actor, None), at_ms);
        }
    }

    /// Withdraws the answer of the decision of `topic` from task `number` as
    /// `actor`, whose session is labeled `session`.
    fn withdraw_answer(
        &mut self,
        number: u64,
        topic: Topic,
        (actor, session): (&Account, Option<String>),
        at_ms: u64,
    ) {
        for stored in self.tasks.iter_mut().filter(|task| task.number == number) {
            stored.human_input_recorded = None;
        }
        self.append(
            Subject::task(number),
            EventKind::HumanInputWithdrawn,
            actor,
            session,
            Some(standing::withdrawal_body(topic)),
            at_ms,
        );
    }

    /// Keeps `schedule` as the project's schedule of its lens, replacing the
    /// one before, and keeps the schedules ordered by lens.
    fn keep_review_schedule(&mut self, schedule: ReviewSchedule) {
        self.review_schedules
            .retain(|kept| kept.schedule.lens != schedule.schedule.lens);
        self.review_schedules.push(schedule);
        schedules::sort(&mut self.review_schedules);
    }

    /// Returns the last review of `lens` that finished, if any: its task, and
    /// the time and `seq` of the event that finished it.
    fn last_review(&self, lens: Lens) -> Option<Reviewed> {
        self.tasks
            .iter()
            .filter(|task| {
                task.status == TaskStatus::Done
                    && task.review.is_some_and(|review| review.lens == lens)
            })
            .filter_map(|task| {
                let finished = self.events.iter().rev().find(|event| {
                    event.kind == EventKind::TaskFinished && event.task == Some(task.number)
                })?;

                Some(Reviewed {
                    at_ms: finished.at_ms,
                    seq: finished.seq,
                    task: task.number,
                })
            })
            .max_by_key(|reviewed| reviewed.seq)
    }

    /// Returns the tasks that the findings of the lens's records name and
    /// that are still open.
    fn lens_open_tasks(&self, lens: Lens) -> BTreeSet<u64> {
        self.review_records
            .iter()
            .filter(|record| record.lens == lens)
            .flat_map(|record| record.findings.iter().map(|finding| finding.outcome.task()))
            .filter(|task| self.status_of(*task) == Some(TaskStatus::Open))
            .collect()
    }

    /// Returns the number of the open review of `lens`, if one is open.
    fn open_review(&self, lens: Lens) -> Option<u64> {
        self.tasks
            .iter()
            .find(|task| {
                task.status == TaskStatus::Open
                    && task.review.is_some_and(|review| review.lens == lens)
            })
            .map(|task| task.number)
    }

    /// Returns how serious the latest record that names task `number` as a
    /// finding says it is.
    fn severity_of(&self, number: u64) -> Option<Severity> {
        self.review_records.iter().rev().find_map(|record| {
            record
                .findings
                .iter()
                .find(|finding| finding.outcome.task() == number)
                .map(|finding| finding.severity)
        })
    }

    /// Returns the project's review schedule of `lens`, if it keeps one.
    fn review_schedule_of(&self, lens: Lens) -> Option<&ReviewSchedule> {
        self.review_schedules
            .iter()
            .find(|kept| kept.schedule.lens == lens)
    }

    /// Returns the standing decision of `topic`, if the project keeps one.
    fn decision_of(&self, topic: Topic) -> Option<&StandingDecision> {
        self.decisions.iter().find(|kept| kept.topic == topic)
    }

    /// Returns the role of the member `github_id`, if it is one.
    pub(super) fn role_of(&self, github_id: u64) -> Option<MemberRole> {
        self.members.get(&github_id).map(|member| member.role)
    }

    /// Stores task `number` as `blocked`, or as not blocked.
    fn set_blocked(&mut self, number: u64, blocked: Option<&Blocked>) {
        for stored in self.tasks.iter_mut().filter(|task| task.number == number) {
            stored.blocked = blocked.cloned();
        }
    }

    /// Decides whether `actor` may block task `number` on `wait`, as
    /// [`block_wait::check`] does.
    fn check_wait(&self, number: u64, wait: &Wait, actor: &Account) -> Result<(), Refusal> {
        let Wait::Person { github_id, .. } = wait else {
            return Ok(());
        };
        let on_member = |blocked: &Blocked| matches!(&blocked.waits_on, Wait::Person { github_id: other, .. } if other == github_id);
        let others = self
            .tasks
            .iter()
            .filter(|task| task.number != number && task.blocked.as_ref().is_some_and(on_member))
            .filter(|task| self.blocked_by(task.number, &actor.github_login))
            .count();

        block_wait::check(
            wait,
            actor,
            block_wait::Standing {
                is_member: self.role_of(*github_id).is_some(),
                others: u64::try_from(others).unwrap_or(u64::MAX),
            },
        )
    }

    /// Returns whether the account whose login is `login` appended the
    /// latest `task_blocked` event of task `number`.
    fn blocked_by(&self, number: u64, login: &str) -> bool {
        self.events
            .iter()
            .rev()
            .find(|event| event.task == Some(number) && event.kind == EventKind::TaskBlocked)
            .is_some_and(|event| roster::same_login(&event.actor, login))
    }

    /// Returns the login of the account that blocked `task` last, or of its
    /// creator when no event says who did.
    fn blocker_of(&self, task: &Task) -> String {
        self.events
            .iter()
            .rfind(|event| event.task == Some(task.number) && event.kind == EventKind::TaskBlocked)
            .map_or(&task.created_by, |event| &event.actor)
            .clone()
    }

    /// Returns the reports of task `number`'s usage.
    ///
    /// # Errors
    ///
    /// Refuses with `TaskNotFound`.
    fn usage_of(&self, number: u64) -> Result<Vec<SourceUsage>, Refusal> {
        self.entry(number)?;

        Ok(self.usage.get(&number).cloned().unwrap_or_default())
    }

    /// Returns the links of task `number`, in the order they were added.
    fn links_of(&self, number: u64) -> Vec<TaskLink> {
        self.links.get(&number).cloned().unwrap_or_default()
    }

    /// Gives each held task among `entries` its latest link, the last in
    /// the order they were added.
    fn attach_latest_links(&self, entries: &mut [TaskEntry]) {
        for entry in entries.iter_mut().filter(|entry| entry.hold.is_some()) {
            entry.link = self.latest_link(entry.task.number);
        }
    }

    /// Returns the latest link of task `number`, the last in the order they
    /// were added, if it has one.
    fn latest_link(&self, number: u64) -> Option<TaskLink> {
        self.links
            .get(&number)
            .and_then(|links| links.last().cloned())
    }

    /// Returns the numbers task `number` depends on, ascending.
    fn dependencies_of(&self, number: u64) -> Vec<u64> {
        self.dependencies
            .iter()
            .filter(|edge| edge.task == number)
            .map(|edge| edge.depends_on)
            .collect()
    }

    /// Returns the numbers of the tasks that depend on task `number`,
    /// ascending.
    fn dependents_of(&self, number: u64) -> Vec<u64> {
        self.dependencies
            .iter()
            .filter(|edge| edge.depends_on == number)
            .map(|edge| edge.task)
            .collect()
    }

    /// Returns what task `number` is stored as, if the project has it.
    fn status_of(&self, number: u64) -> Option<TaskStatus> {
        self.entry(number).ok().map(|entry| entry.task.status)
    }

    /// Returns what the tasks of `entries` wait on.
    fn unmet_of(&self, entries: &[TaskEntry]) -> BTreeMap<u64, Unmet> {
        let numbers: BTreeSet<u64> = entries.iter().map(|entry| entry.task.number).collect();

        dependency::unmet_by_task(
            self.dependencies
                .iter()
                .filter(|edge| numbers.contains(&edge.task))
                .filter_map(|edge| {
                    Some((edge.task, edge.depends_on, self.status_of(edge.depends_on)?))
                }),
        )
    }

    /// Returns every task with its claim, by number.
    fn entries(&self) -> impl Iterator<Item = TaskEntry> + '_ {
        self.tasks.iter().map(|task| self.entry_of(task))
    }

    /// Creates the `tasks` of one call, all or none, as
    /// [`Store::create_tasks`] says, and returns them in order with what
    /// their dependencies cost.
    fn insert_planned(
        &mut self,
        tasks: &mut [PlannedTask],
    ) -> Result<Costed<Vec<TaskEntry>>, Refusal> {
        for (planned, position) in tasks.iter_mut().zip(1..) {
            let requested = planned.task.repository.as_deref();
            planned.task.repository = repository::file(&self.project.repositories, requested)
                .map_err(|refusal| refusal.at(position))?;
        }
        let (dependencies, costs) = self.check_call(tasks)?;
        let mut entries = Vec::with_capacity(tasks.len());
        for (planned, depends_on) in tasks.iter().zip(dependencies) {
            let number = self.insert(planned.task.clone());
            for other in depends_on {
                self.dependencies.insert(Edge {
                    depends_on: other,
                    task: number,
                });
            }
            entries.push(self.entry(number)?);
        }

        Ok(Costed {
            costs,
            value: entries,
        })
    }

    /// Applies `acceptance` to the idea `id` as [`Store::accept_idea`] says,
    /// for the member whose role is `role`. A refusal may leave the ledger
    /// changed: the caller restores it.
    fn accept(
        &mut self,
        role: MemberRole,
        id: &IdeaId,
        acceptance: Acceptance,
        (actor, at_ms): (&Account, u64),
    ) -> Result<Accepted, Refusal> {
        let applied = idea::accept(role, self.idea(id), &acceptance.proposal)?;
        let number = match acceptance.milestone {
            Filing::Existing(number) => number,
            Filing::New(milestone) => self.insert_milestone(milestone)?,
        };
        let mut tasks = acceptance.tasks;
        for planned in &mut tasks {
            planned.task.draft.milestone = number;
        }
        let entries = self.insert_planned(&mut tasks)?.value;
        let created: Vec<u64> = entries.iter().map(|entry| entry.task.number).collect();
        self.append(
            Subject::project(),
            EventKind::IdeaAccepted,
            actor,
            None,
            Some(idea::accepted_body(id, number, &created)),
            at_ms,
        );
        self.change_idea(id.as_str(), |_| Some(applied.clone()));

        Ok(Accepted {
            idea: idea::answer(applied),
            milestone: number,
            tasks: entries,
        })
    }

    /// Returns the idea `id`, if the project has it.
    fn idea(&self, id: &IdeaId) -> Option<&Idea> {
        self.ideas.iter().find(|idea| idea.id == id.as_str())
    }

    /// Replaces the idea `id` with what `change` makes of it, and returns
    /// the new idea: nothing when there is no such idea or `change` makes
    /// nothing of it.
    fn change_idea(
        &mut self,
        id: &str,
        change: impl FnOnce(&Idea) -> Option<Idea>,
    ) -> Option<Idea> {
        let stored = self.ideas.iter_mut().find(|idea| idea.id == id)?;
        let changed = change(stored)?;
        stored.clone_from(&changed);

        Some(changed)
    }

    /// Returns the ideas that are `planning`, each with the run that took
    /// it.
    fn planning(&self) -> impl Iterator<Item = (&Idea, IdeaRun)> + '_ {
        self.ideas
            .iter()
            .filter(|idea| idea.state == IdeaState::Planning)
            .map(|idea| (idea, self.runs.get(&idea.id).copied().unwrap_or_default()))
    }

    /// Returns whether the run that took the idea `id` took it at `run_ms`,
    /// counted from the idea's submission when the run started before it,
    /// as [`Store::take_idea`] begins it: a run that a recovery ended, and
    /// another run replaced, does not.
    fn runs_since(&self, id: &IdeaId, run_ms: u64) -> bool {
        self.idea(id)
            .zip(self.runs.get(id.as_str()))
            .is_some_and(|(idea, run)| run.since_ms == run_ms.max(idea.submitted_at_ms))
    }

    /// Recovers the `planning` idea `id` at `now_ms`, as
    /// [`idea::recover`] decides, and appends `idea_failed` when its runs
    /// are spent; returns what it did.
    fn recover_idea(&mut self, id: &str, now_ms: u64) -> Option<Recovery> {
        let runs = self.runs.get(id).map_or(0, |run| run.taken);
        let mut recovery = None;
        self.change_idea(id, |idea| {
            recovery = idea::recover(idea, runs);
            recovery.as_ref().map(Recovery::idea).cloned()
        });
        if let Some(Recovery::Fail(failed)) = &recovery {
            self.append_by(
                Subject::project(),
                EventKind::IdeaFailed,
                (&failed.submitter, Some(idea::PLANNER_SESSION.to_owned())),
                Some(id.to_owned()),
                now_ms,
            );
        }

        recovery
    }

    /// Changes the idea `id` as the planner's run does, with `change`, and
    /// appends `kind` as the idea's submitter with the planner's session
    /// label at `at_ms`; returns whether it changed.
    fn planned(
        &mut self,
        id: &IdeaId,
        change: impl FnOnce(&Idea) -> Option<Idea>,
        kind: EventKind,
        at_ms: u64,
    ) -> bool {
        let Some(changed) = self.change_idea(id.as_str(), change) else {
            return false;
        };
        self.append_by(
            Subject::project(),
            kind,
            (&changed.submitter, Some(idea::PLANNER_SESSION.to_owned())),
            Some(id.as_str().to_owned()),
            at_ms,
        );

        true
    }

    /// Returns what a proposal is checked against: see
    /// [`Store::proposal_snapshot`].
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            graph: self.open_graph(),
            milestones: (1..)
                .zip(&self.milestones)
                .map(|(number, milestone)| (number, milestone.status))
                .collect(),
            next_milestone: u64::try_from(self.milestones.len())
                .map_or(u64::MAX, |count| count + 1),
            next_task: self.next_number(),
            repositories: self.project.repositories.clone(),
            tasks: self
                .tasks
                .iter()
                .map(|task| (task.number, dependency::rule_status(task.status)))
                .collect(),
        }
    }

    /// Settles the milestone of task `number`, which has just closed, when
    /// that leaves it none open, as [`milestone::automatic_closure`] decides,
    /// and returns it as it stands then. A close appends the event the
    /// closure's status names with the automatic body, as `actor` with the
    /// `session` label, and queues the owner's notice, due at once; a closing
    /// check is filed as the project's owner.
    fn settle_emptied_milestone(
        &mut self,
        number: u64,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Option<EmptiedMilestone> {
        let milestone = self
            .tasks
            .iter()
            .find(|task| task.number == number)?
            .milestone;
        let scheduled = review::is_home(&self.review_schedules, milestone);
        let closing = closing_check::is_check(number, milestone, &self.events).then_some(number);
        let settlement = milestone::automatic_closure(
            self.milestone(milestone)?,
            &self.tasks,
            closing,
            scheduled,
        )?;
        let check = match settlement {
            Settlement::Close(closure) => {
                self.close_milestone_by_itself(milestone, closure, (actor, session), at_ms);

                None
            }
            Settlement::FileCheck => Some(self.file_check(milestone, at_ms)?),
            Settlement::LeaveOpen => None,
        };

        Some(EmptiedMilestone {
            check,
            milestone: self.milestone(milestone)?.clone(),
        })
    }

    /// Opens closed milestone `number` again and appends `milestone_reopened`
    /// with `body`, as `actor` with the session label at `at_ms`.
    pub(super) fn reopen(
        &mut self,
        number: u64,
        (actor, session): (&Account, Option<String>),
        body: Option<String>,
        at_ms: u64,
    ) {
        for stored in self
            .milestones
            .iter_mut()
            .filter(|stored| stored.number == number)
        {
            stored.status = MilestoneStatus::Open;
            stored.closed_at_ms = None;
            stored.criteria_confirmed = false;
        }
        self.append(
            Subject::milestone(number),
            EventKind::MilestoneReopened,
            actor,
            session,
            body,
            at_ms,
        );
    }

    /// Files the closing check of milestone `number` as the project's owner at
    /// `at_ms` and returns its number, or `None` when there is no such
    /// milestone.
    fn file_check(&mut self, number: u64, at_ms: u64) -> Option<u64> {
        let owner = self.holder_or_owner(None);
        let task = closing_check::new_task(self.milestone(number)?, owner, at_ms);

        Some(self.insert(task))
    }

    /// Returns the open milestones that have no open task, without the homes of
    /// enabled review schedules, by number.
    fn empty_milestones(&self) -> Vec<EmptyMilestone> {
        self.milestones
            .iter()
            .filter(|milestone| !review::is_home(&self.review_schedules, milestone.number))
            .filter_map(|milestone| EmptyMilestone::of(milestone, &self.tasks, &self.events))
            .collect()
    }

    /// Closes milestone `number` as `closure` says at `at_ms`, appending its
    /// event as `actor` with the session label, and queues the owner's
    /// notice.
    fn close_milestone_by_itself(
        &mut self,
        number: u64,
        closure: AutomaticClosure,
        (actor, session): (&Account, Option<String>),
        at_ms: u64,
    ) {
        for stored in self
            .milestones
            .iter_mut()
            .filter(|stored| stored.number == number)
        {
            stored.status = closure.status;
            stored.closed_at_ms = Some(at_ms);
            stored.criteria_confirmed = closure.criteria_confirmed;
        }
        let key = ClosureKey {
            milestone: number,
            closed_at_ms: at_ms,
        };
        self.closures.insert(key, Notice::new(key, at_ms, at_ms));
        self.append(
            Subject::milestone(number),
            closure.kind,
            actor,
            session,
            Some(milestone::AUTOMATIC_CLOSE_BODY.to_owned()),
            at_ms,
        );
    }

    /// Returns the account Sync acts as by itself: that of `hold`, else the
    /// project's owner, as [`pull_request::actor`] names it.
    fn holder_or_owner(&self, hold: Option<Hold>) -> Account {
        let owner = self.project.id.owner;
        let login = self
            .tasks
            .iter()
            .rfind(|created| created.created_by_github_id == Some(owner))
            .map(|created| created.created_by.clone());

        pull_request::actor(hold, owner, login)
    }

    /// Returns task `number` with its claim.
    pub(super) fn entry(&self, number: u64) -> Result<TaskEntry, Refusal> {
        let index = usize::try_from(number)
            .ok()
            .and_then(|number| number.checked_sub(1));

        index
            .and_then(|index| self.tasks.get(index))
            .map(|task| self.entry_of(task))
            .ok_or(Refusal::TaskNotFound(number))
    }

    /// Returns `task` with its claim.
    fn entry_of(&self, task: &Task) -> TaskEntry {
        TaskEntry {
            hold: self.claims.get(&task.number).map(|live| live.hold.clone()),
            link: None,
            task: task.clone(),
        }
    }

    /// Returns the open tasks a session holds, each with its claim and its
    /// latest link, by number.
    fn held_entries(&self) -> Vec<TaskEntry> {
        let mut held: Vec<TaskEntry> = self
            .tasks
            .iter()
            .filter(|task| self.claims.contains_key(&task.number))
            .map(|task| self.entry_of(task))
            .collect();
        self.attach_latest_links(&mut held);

        held
    }

    /// Returns the number the next task takes.
    fn next_number(&self) -> u64 {
        u64::try_from(self.tasks.len()).map_or(u64::MAX, |count| count + 1)
    }

    /// Returns the `seq` of the latest event, or 0 before the first.
    fn latest_seq(&self) -> u64 {
        self.events.last().map_or(0, |event| event.seq)
    }

    /// Returns the task counts by the state derived at `staleness`.
    fn counts(&self, staleness: Staleness) -> Counts {
        counts_of(
            &self.entries().collect::<Vec<_>>(),
            staleness,
            self.project.agents_decide,
        )
    }

    /// Returns milestone `number`, if the project has it.
    fn milestone(&self, number: u64) -> Option<&Milestone> {
        usize::try_from(number)
            .ok()
            .and_then(|number| number.checked_sub(1))
            .and_then(|index| self.milestones.get(index))
    }

    /// Returns milestone `number`.
    pub(super) fn existing_milestone(&self, number: u64) -> Result<&Milestone, Refusal> {
        self.milestone(number)
            .ok_or(Refusal::MilestoneNotFound(number))
    }

    /// Returns milestone `number` to change.
    fn existing_milestone_mut(&mut self, number: u64) -> Result<&mut Milestone, Refusal> {
        self.milestones
            .iter_mut()
            .find(|milestone| milestone.number == number)
            .ok_or(Refusal::MilestoneNotFound(number))
    }

    /// Returns every milestone with its task counts at `staleness`, by
    /// number.
    fn milestone_entries(&self, staleness: Staleness) -> Vec<MilestoneEntry> {
        let entries: Vec<TaskEntry> = self.entries().collect();

        self.milestones
            .iter()
            .map(|milestone| {
                let tasks: Vec<TaskEntry> = entries
                    .iter()
                    .filter(|entry| entry.task.milestone == milestone.number)
                    .cloned()
                    .collect();

                MilestoneEntry {
                    counts: counts_of(&tasks, staleness, self.project.agents_decide),
                    milestone: milestone.clone(),
                }
            })
            .collect()
    }

    /// Returns the project's open tasks as the duplicate guard reads them.
    fn guarded_against(&self) -> Vec<guard::OpenTask<'_>> {
        self.tasks
            .iter()
            .filter(|open| open.status == TaskStatus::Open)
            .map(|open| guard::OpenTask {
                number: open.number,
                title: open.title.as_str(),
                milestone: open.milestone,
                follows_up: open.follows_up,
                kind: open.kind,
            })
            .collect()
    }

    /// Applies the duplicate guard to `task`, which reports the failure of the
    /// finished task `reports`, if any: refuses a `not_duplicates` that names
    /// no task of the project, and while it leaves out an open task that
    /// [`guard::single`] finds.
    fn guard(
        &self,
        task: &NewTask,
        not_duplicates: &[u64],
        reports: Option<u64>,
    ) -> Result<(), Refusal> {
        guard::check_named(not_duplicates, self.next_number())?;
        let open = self.guarded_against();
        let Some(blocked) = guard::single(&task.guarded(reports), &open) else {
            return Ok(());
        };
        let summaries = |numbers: Vec<u64>| -> Vec<_> {
            numbers
                .into_iter()
                .filter_map(|number| self.entry(number).ok())
                .map(|entry| entry.to_summary(task.staleness))
                .collect()
        };

        Err(Refusal::PossibleDuplicates {
            blocking: summaries(blocked.blocking),
            named: summaries(blocked.named),
        })
    }

    /// Returns the project's open tasks and every dependency whose dependent
    /// is open.
    fn open_graph(&self) -> OpenGraph {
        let tasks: BTreeSet<u64> = self
            .tasks
            .iter()
            .filter(|task| task.status == TaskStatus::Open)
            .map(|task| task.number)
            .collect();
        let edges = self
            .dependencies
            .iter()
            .filter(|edge| tasks.contains(&edge.task))
            .copied()
            .collect();

        OpenGraph { edges, tasks }
    }

    /// Returns whether task `number` is a checkpoint.
    fn is_checkpoint(&self, number: u64) -> bool {
        self.entry(number)
            .is_ok_and(|entry| entry.task.kind == TaskKind::Checkpoint)
    }

    /// Refuses a `create_tasks` call whose tasks, the first numbered
    /// `next_number`, with `dependencies`, would take one that is no
    /// checkpoint past the planning horizon, and returns what the
    /// dependencies cost.
    fn check_call_horizon(
        &self,
        tasks: &[PlannedTask],
        next_number: u64,
        dependencies: &[Vec<u64>],
    ) -> Result<Vec<Cost>, Refusal> {
        if dependencies.iter().all(Vec::is_empty) {
            return Ok(Vec::new());
        }
        let before = self.open_graph();
        let after = checkpoint::with_created(
            &before,
            dependencies
                .iter()
                .zip(next_number..)
                .map(|(depends_on, number)| (number, depends_on.as_slice())),
        );
        let position = |number: u64| {
            number
                .checked_sub(next_number)
                .and_then(|offset| usize::try_from(offset).ok())
                .filter(|offset| *offset < tasks.len())
        };

        checkpoint::check_horizon(
            &before,
            &after,
            // A call deepens none of the tasks it does not create.
            |number| {
                position(number)
                    .is_some_and(|offset| tasks[offset].task.kind.kind == TaskKind::Checkpoint)
            },
            "depends_on",
            |number| position(number).map(|offset| offset + 1),
        )?;

        Ok(dependency::costs(&before, &after))
    }

    /// Checks every task of one `create_tasks` call as [`Store::create_tasks`]
    /// says, before any is created, and returns each one's dependencies and
    /// what they cost.
    fn check_call(&self, tasks: &[PlannedTask]) -> Result<(Vec<Vec<u64>>, Vec<Cost>), Refusal> {
        let Some(staleness) = tasks.first().map(|planned| planned.task.staleness) else {
            return Ok((Vec::new(), Vec::new()));
        };
        let next_number = self.next_number();
        let mut reports = Vec::with_capacity(tasks.len());
        for (planned, position) in tasks.iter().zip(1..) {
            let task = &planned.task;
            let number = task.draft.milestone;
            milestone::check_filing(number, self.milestone(number))?;
            let mut reported = None;
            if let Some(follows_up) = task.follows_up {
                let found = self.entry(follows_up).ok();
                task::check_follow_up(follows_up, found.as_ref(), &task.creator, task.staleness)
                    .map_err(|refusal| refusal.at(position))?;
                reported = repair::reported(task.kind.kind, found.as_ref());
            }
            reports.push(reported);
            let not_duplicates = task.guard.as_deref().unwrap_or_default();
            guard::check_named(not_duplicates, next_number)
                .map_err(|refusal| refusal.at(position))?;
        }
        let planned: Vec<(&[u64], &[u64])> = tasks
            .iter()
            .map(|planned| {
                (
                    planned.task.depends_on.as_slice(),
                    planned.depends_on_new.as_slice(),
                )
            })
            .collect();
        let dependencies =
            dependency::plan_call(next_number, &planned, |other| self.status_of(other))?;
        let costs = self.check_call_horizon(tasks, next_number, &dependencies)?;
        let open = self.guarded_against();
        let titles: Vec<&str> = tasks
            .iter()
            .map(|planned| planned.task.draft.title.as_str())
            .collect();
        guard::check_reported(&reports)?;
        let new: Vec<guard::Guarded<'_>> = tasks
            .iter()
            .zip(reports)
            .map(|(planned, reports)| planned.task.guarded(reports))
            .collect();
        if let Err(blocked) = guard::bulk(&new, &open) {
            return Err(guard::call_refusal(blocked, &titles, |number| {
                self.entry(number)
                    .ok()
                    .map(|entry| entry.to_summary(staleness))
            }));
        }

        Ok((dependencies, costs))
    }

    /// Stores `milestone` as the project's next milestone, open, with the
    /// dependencies [`milestone::plan_new_dependencies`] decides and the
    /// position [`milestone::plan_creation_position`] decides, appending
    /// `milestone_created` (and `milestone_moved` when placed), and returns
    /// its number.
    fn insert_milestone(&mut self, milestone: NewMilestone) -> Result<u64, Refusal> {
        let number = u64::try_from(self.milestones.len()).map_or(u64::MAX, |count| count + 1);
        let depends_on =
            milestone::plan_new_dependencies(number, &milestone.depends_on, |other| {
                self.milestone(other).map(|found| found.status)
            })?;
        let position = milestone::plan_creation_position(milestone.placement, &self.milestones)?;
        if milestone.placement.is_some() {
            for existing in &mut self.milestones {
                if existing.position >= position {
                    existing.position += 1;
                }
            }
        }
        self.milestones.push(Milestone {
            acceptance_criteria: milestone.draft.acceptance_criteria,
            closed_at_ms: None,
            created_at_ms: milestone.at_ms,
            created_by: milestone.creator.github_login.clone(),
            criteria_confirmed: false,
            depends_on,
            first_claimed_at_ms: None,
            goal: milestone.draft.goal,
            number,
            position,
            status: MilestoneStatus::Open,
            title: milestone.draft.title,
            updated_at_ms: milestone.at_ms,
        });
        self.append(
            Subject::milestone(number),
            EventKind::MilestoneCreated,
            &milestone.creator,
            None,
            None,
            milestone.at_ms,
        );
        if let Some(place) = milestone.placement {
            self.append(
                Subject::milestone(number),
                EventKind::MilestoneMoved,
                &milestone.creator,
                None,
                Some(place.created_event_body()),
                milestone.at_ms,
            );
        }

        Ok(number)
    }

    /// Stores `task` as the project's next task, appending `task_created`,
    /// claims it when `task.claim` asks, and returns its number.
    pub(super) fn insert(&mut self, task: NewTask) -> u64 {
        let now_ms = task.staleness.now_ms;
        let session = task.event_session();
        let body = task.event_body();
        let number = self.next_number();
        let forecast = task.draft.human_input.map(|forecast| forecast.at(now_ms));
        self.tasks.push(Task {
            acceptance_criteria: task.draft.acceptance_criteria,
            blocked: None,
            brief: task.draft.brief,
            closed_at_ms: None,
            created_at_ms: now_ms,
            created_by: task.creator.github_login.clone(),
            created_by_github_id: Some(task.creator.github_id),
            criteria_confirmed: false,
            decided_seq: None,
            first_claimed_at_ms: None,
            follows_up: task.follows_up,
            found_in: task.kind.found_in,
            human_input: forecast.clone(),
            human_input_recorded: None,
            kind: task.kind.kind,
            milestone: task.draft.milestone,
            number,
            repository: task.repository,
            result_url: None,
            review: task.kind.review,
            spike: task.kind.spike,
            spike_outcome: None,
            status: TaskStatus::Open,
            summary: None,
            title: task.draft.title,
            updated_at_ms: now_ms,
        });
        self.append(
            Subject::task_in(number, task.draft.milestone),
            EventKind::TaskCreated,
            &task.creator,
            session,
            body,
            now_ms,
        );
        if !task.links.is_empty() {
            self.links.insert(number, task.links);
        }
        self.answer_from_decision(number, (forecast.as_ref(), None), now_ms);
        if let Some(request) = task.claim {
            self.grant(number, &request, ClaimDecision::Fresh);
        }

        number
    }

    /// Gives task `number` the claim `request` asks for as `decision`
    /// allows, records it, and returns the hold it replaced.
    fn grant(
        &mut self,
        number: u64,
        request: &ClaimRequest,
        decision: ClaimDecision,
    ) -> Option<Hold> {
        let live = LiveClaim {
            hold: request.hold(),
            id_hash: request.id_hash,
        };
        let replaced = self.claims.insert(number, live).map(|live| live.hold);
        self.append(
            Subject::task(number),
            decision.event_kind(),
            &request.account,
            request.session.clone(),
            None,
            request.staleness.now_ms,
        );

        replaced
    }

    /// Returns the session label of task `number`'s live claim when `proof`
    /// is the hash of its `claim_id`.
    pub(super) fn proven_session(
        &self,
        number: u64,
        proof: &SecretHash,
    ) -> Result<Option<String>, Refusal> {
        let entry = self.entry(number)?;
        let live = self.claims.get(&number);
        claim::check_proof(
            &entry.task,
            live.map(|live| &live.id_hash),
            proof,
            &self.claim_events(number),
        )?;

        Ok(entry.hold.and_then(|hold| hold.session))
    }

    /// Returns the latest [`CLAIM_EVENTS_READ`] events of task `number`'s
    /// claims, oldest first.
    fn claim_events(&self, number: u64) -> Vec<Event> {
        let mut latest: Vec<Event> = self
            .events
            .iter()
            .rev()
            .filter(|event| event.task == Some(number) && is_claim_event(event.kind))
            .take(CLAIM_EVENTS_READ)
            .cloned()
            .collect();
        latest.reverse();

        latest
    }

    /// Returns the open tasks that an automatic release left unclaimed, by
    /// number.
    fn released_tasks(&self) -> BTreeMap<u64, ReleasedTask> {
        let latest: BTreeMap<u64, &Event> = self
            .events
            .iter()
            .filter(|event| is_claim_event(event.kind))
            .filter_map(|event| Some((event.task?, event)))
            .collect();

        self.tasks
            .iter()
            .filter(|task| task.status == TaskStatus::Open)
            .filter_map(|task| {
                let released = ReleasedTask {
                    link: self.latest_link(task.number),
                    release: AutomaticRelease::of(latest.get(&task.number)?)?,
                };

                Some((task.number, released))
            })
            .collect()
    }

    /// Returns the tasks that the open bugs follow up, by number.
    fn followed_tasks(&self) -> BTreeMap<u64, Followed> {
        let numbers: BTreeSet<u64> = self
            .tasks
            .iter()
            .filter(|task| task.status == TaskStatus::Open && task.kind == TaskKind::Bug)
            .filter_map(|task| task.follows_up)
            .collect();

        self.tasks
            .iter()
            .filter(|task| numbers.contains(&task.number))
            .map(|task| (task.number, Followed::from(task)))
            .collect()
    }

    /// Appends `time_box_passed` for task `number` as `actor` at `at_ms`
    /// when [`time_box::due`] says its write found the box passed, and
    /// returns what it found.
    fn note_time_box(
        &mut self,
        number: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Option<Passed>, Refusal> {
        let entry = self.entry(number)?;
        let last = self
            .events
            .iter()
            .filter(|event| event.task == Some(number) && event.kind == EventKind::TimeBoxPassed)
            .map(|event| event.at_ms)
            .max();
        let Some(passed) = time_box::due(&entry, actor.github_id, last, at_ms) else {
            return Ok(None);
        };
        let session = entry.hold.and_then(|hold| hold.session);
        self.append(
            Subject::task(number),
            EventKind::TimeBoxPassed,
            actor,
            session,
            None,
            at_ms,
        );

        Ok(Some(passed))
    }

    /// Returns when Sync last warned that it releases a claim of each held
    /// task, by task number, for the tasks it ever warned on.
    fn claim_warnings(&self) -> BTreeMap<u64, u64> {
        self.events
            .iter()
            .filter(|event| {
                event.kind == EventKind::NoteAdded
                    && event.session.as_deref() == Some(claim::RELEASE_SESSION)
            })
            .filter_map(|event| Some((event.task?, event.at_ms)))
            .filter(|(task, _)| self.claims.contains_key(task))
            .collect()
    }

    /// Counts `at_ms` as the activity of task `number`'s live claim.
    pub(super) fn touch(&mut self, number: u64, at_ms: u64) {
        self.claims
            .entry(number)
            .and_modify(|live| live.hold.last_activity_at_ms = at_ms);
    }

    /// Changes until when task `number`'s live claim is marked held, as `held`
    /// says.
    fn mark_held(&mut self, number: u64, held: HeldChange) {
        let until_ms = match held {
            HeldChange::Keep => return,
            HeldChange::Clear => None,
            HeldChange::Until(until_ms) => Some(until_ms),
        };
        self.claims
            .entry(number)
            .and_modify(|live| live.hold.held_until_ms = until_ms);
    }

    /// Closes task `number` as `status` at `at_ms`, with the outcome of
    /// finished work or the reason of a cancellation, ends its live claim, and
    /// clears its block.
    fn close(
        &mut self,
        number: u64,
        status: TaskStatus,
        finish: &Finish,
        confirmed: bool,
        at_ms: u64,
    ) {
        self.claims.remove(&number);
        self.embeddings.remove(&number);
        for task in self.tasks.iter_mut().filter(|task| task.number == number) {
            task.blocked = None;
            task.closed_at_ms = Some(at_ms);
            task.status = status;
            task.criteria_confirmed = confirmed;
            task.result_url.clone_from(&finish.result_url);
            task.spike_outcome = finish.outcome;
            task.summary = Some(finish.summary.clone());
        }
    }

    /// Makes task `number` name `repository` as `actor` with the `session`
    /// label at `at_ms`, appending `task_repository_set`.
    fn name_repository(
        &mut self,
        number: u64,
        repository: &str,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) {
        let mut body = None;
        for stored in self.tasks.iter_mut().filter(|task| task.number == number) {
            body = Some(repository::set_body(
                repository,
                stored.repository.as_deref(),
            ));
            stored.repository = Some(repository.to_owned());
        }
        self.append(
            Subject::task(number),
            EventKind::TaskRepositorySet,
            actor,
            session,
            body,
            at_ms,
        );
    }

    /// Returns the status and `updated_at_ms` of every notice of the project.
    /// A new kind of notice joins the chain, so that board health counts it.
    fn notice_endings(&self) -> impl Iterator<Item = (NoticeStatus, u64)> {
        endings(&self.notices)
            .chain(endings(&self.closures))
            .chain(endings(&self.stale_notices))
            .chain(endings(&self.wait_notices))
            .chain(endings(&self.digests))
    }

    /// Returns whether the project has a wait notice for task `task` and the
    /// date `check_at_ms`, whoever it tells.
    fn has_wait_notice(&self, task: u64, check_at_ms: u64) -> bool {
        self.wait_notices
            .keys()
            .any(|key| key.task == task && key.check_at_ms == check_at_ms)
    }

    /// Appends the event `kind` naming `subject` as `actor`, marks the task
    /// and the milestone it names changed at `at_ms`, and returns the
    /// event's `seq`.
    pub(super) fn append(
        &mut self,
        subject: Subject,
        kind: EventKind,
        actor: &Account,
        session: Option<String>,
        body: Option<String>,
        at_ms: u64,
    ) -> u64 {
        self.append_by(subject, kind, (&actor.github_login, session), body, at_ms)
    }

    /// Appends the event `kind` naming `subject` as the account whose login
    /// is the first of `actor`, with the session label that is its second,
    /// marks the task and the milestone it names changed at `at_ms`, and
    /// returns the event's `seq`.
    fn append_by(
        &mut self,
        subject: Subject,
        kind: EventKind,
        (actor, session): (&str, Option<String>),
        body: Option<String>,
        at_ms: u64,
    ) -> u64 {
        let Subject { milestone, task } = subject;
        let seq = self.latest_seq() + 1;
        self.events.push(Event {
            actor: actor.to_owned(),
            at_ms,
            body,
            kind,
            milestone,
            seq,
            session,
            task,
        });
        for named in self
            .tasks
            .iter_mut()
            .filter(|named| Some(named.number) == task)
        {
            named.updated_at_ms = at_ms;
        }
        for named in self
            .milestones
            .iter_mut()
            .filter(|named| Some(named.number) == milestone)
        {
            named.updated_at_ms = at_ms;
        }
        self.derive_first_claims();

        seq
    }

    /// Derives every task's and milestone's `first_claimed_at_ms` from the
    /// log and the milestone each task is filed under, as a database store
    /// reads them.
    fn derive_first_claims(&mut self) {
        let mut claimed: HashMap<u64, u64> = HashMap::new();
        for event in &self.events {
            if let (EventKind::TaskClaimed, Some(task)) = (event.kind, event.task) {
                claimed
                    .entry(task)
                    .and_modify(|at| *at = (*at).min(event.at_ms))
                    .or_insert(event.at_ms);
            }
        }
        for task in &mut self.tasks {
            task.first_claimed_at_ms = claimed.get(&task.number).copied();
        }
        for milestone in &mut self.milestones {
            milestone.first_claimed_at_ms = self
                .tasks
                .iter()
                .filter(|task| task.milestone == milestone.number)
                .filter_map(|task| task.first_claimed_at_ms)
                .min();
        }
    }
}

/// How many runs took an idea, and when the latest one did.
#[derive(Clone, Copy, Default)]
pub(super) struct IdeaRun {
    /// When the latest run took the idea.
    pub(super) since_ms: u64,
    /// How many runs took the idea.
    pub(super) taken: u32,
}

impl IdeaRun {
    /// Records a run that took the idea at `at_ms`.
    fn begin(&mut self, at_ms: u64) {
        self.since_ms = at_ms;
        self.taken = self.taken.saturating_add(1);
    }
}

/// A claim that holds a task.
#[derive(Clone)]
pub(super) struct LiveClaim {
    pub(super) hold: Hold,
    pub(super) id_hash: SecretHash,
}

/// Returns the pending notices that `notices` picks from each project's ledger
/// and that are due at `now_ms`, earliest first and then by project and key,
/// at most `limit`.
fn due_in<Key: Copy + Ord>(
    state: &State,
    notices: impl Fn(&Ledger) -> &BTreeMap<Key, Notice<Key>>,
    now_ms: u64,
    limit: usize,
) -> Vec<DueNotice<Key>> {
    let mut due: Vec<DueNotice<Key>> = state
        .projects
        .iter()
        .flat_map(|(project, ledger)| {
            notices(ledger)
                .values()
                .filter(|notice| {
                    notice.status == NoticeStatus::Pending && notice.due_at_ms <= now_ms
                })
                .map(|notice| DueNotice {
                    notice: *notice,
                    project: project.clone(),
                })
        })
        .collect();
    due.sort_by(|left, right| {
        (left.notice.due_at_ms, &left.project.key, left.notice.key).cmp(&(
            right.notice.due_at_ms,
            &right.project.key,
            right.notice.key,
        ))
    });
    due.truncate(limit);

    due
}

/// Returns the status and `updated_at_ms` of each notice of `notices`.
fn endings<Key>(notices: &BTreeMap<Key, Notice<Key>>) -> impl Iterator<Item = (NoticeStatus, u64)> {
    notices
        .values()
        .map(|notice| (notice.status, notice.updated_at_ms))
}

/// Replaces the notice `key` of `notices` with what `change` makes of it, and
/// returns whether it did: it does not when there is no such notice or
/// `change` answers `None`.
fn change_in<Key: Copy + Ord>(
    notices: &mut BTreeMap<Key, Notice<Key>>,
    key: Key,
    change: impl FnOnce(&Notice<Key>) -> Option<Notice<Key>>,
) -> bool {
    let Some(changed) = notices.get(&key).and_then(change) else {
        return false;
    };
    notices.insert(key, changed);

    true
}

/// Returns the counts of `entries` by the state derived at `staleness`, of a
/// project where agents decide when `agents_decide` says so.
fn counts_of(entries: &[TaskEntry], staleness: Staleness, agents_decide: bool) -> Counts {
    let mut counts = Counts::default();
    for entry in entries {
        counts.count_entry(entry, staleness, agents_decide);
    }

    counts
}

/// Returns the last `limit` of `events`, oldest first.
fn latest<'event>(
    events: impl DoubleEndedIterator<Item = &'event Event>,
    limit: usize,
) -> Vec<Event> {
    let mut latest: Vec<Event> = events.rev().take(limit).cloned().collect();
    latest.reverse();

    latest
}

#[cfg(test)]
#[path = "memory_test.rs"]
mod tests;
