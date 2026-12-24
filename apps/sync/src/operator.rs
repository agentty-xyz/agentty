//! The operator's commands for projects, their ideas, their standing
//! decisions, their rules, and their review schedules. With no web pages, the
//! operator acts as the owner of a project: the owner is the member of the
//! roster whose project carries the key, so a command names the project and
//! never the owner. Each command finds the project, calls the use cases of the
//! core, and prints the answer; what the core allows for projects, proposals,
//! decisions, and schedules it decides itself.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write;

use ag_sync::BoxError;
use ag_sync::body::{
    AcceptIdea, ApplyReviewPreset, ChangeProjectRepositories, CreateProject, IdeaAccepted,
    InviteMember, ProjectMember, RejectIdea, RelatedReason, SetAgentsDecide, SetReviewSchedule,
    SetRule, SetStandingDecision, TaskAction,
};
use ag_sync::domain::project::{Project, ProjectAccess, ProjectKey};
use ag_sync::domain::refusal::{Refusal, SyncError};
use ag_sync::domain::roster::RosterMember;
use ag_sync::roster::Roster;
use ag_sync::service::SyncService;
use ag_sync_types::decision_record::DecisionRecord;
use ag_sync_types::human_input::Topic;
use ag_sync_types::idea::Idea;
use ag_sync_types::model::{self, Actor, MemberRole, StandingDecision};
use ag_sync_types::proposal::ProposedMilestone;
use ag_sync_types::review::{ReviewSchedule, ScheduleEdit};
use serde::Serialize;

use crate::admin::{Refused, reason};
use crate::config::{
    DecisionCommand, IdeaCommand, ProjectCommand, ProjectMemberCommand, ReviewCommand, RuleCommand,
};

/// What the operator asked for about a project.
pub(crate) enum Action {
    /// A command about decisions.
    Decision(DecisionCommand),
    /// A command about ideas.
    Idea(IdeaCommand),
    /// A command about projects.
    Project(ProjectCommand),
    /// A command about review schedules.
    Review(ReviewCommand),
}

/// A project with the login of its owner, as a command prints it.
#[derive(Serialize)]
struct Listed {
    /// The login of the member that owns it.
    owner: String,
    /// The project.
    #[serde(flatten)]
    project: model::Project,
}

/// A project with its members.
#[derive(Serialize)]
struct Shown {
    /// The members, the owner first.
    members: Vec<Belonging>,
    /// The project and its owner.
    #[serde(flatten)]
    listed: Listed,
}

/// A member of a project, named by its login.
#[derive(Serialize)]
struct Belonging {
    /// When it became a member, in Unix epoch milliseconds.
    added_at_ms: u64,
    /// The identifier the roster issued.
    id: u64,
    /// The login of the roster member, or none for an identifier the roster
    /// does not hold.
    login: Option<String>,
    /// What it may do.
    role: MemberRole,
}

/// A project of the roster's members, and the access its owner has to it.
struct Owned {
    access: ProjectAccess,
    owner: RosterMember,
    project: Project,
}

impl Owned {
    /// Returns the owner as the actor the use cases name.
    fn actor(&self) -> Actor {
        actor(&self.owner)
    }
}

/// Runs `action`, printing its answer on `out` as JSON when `json` is set and
/// as tab-separated lines otherwise.
///
/// # Errors
///
/// Returns [`Refused`] with the service's reason for a request it refuses,
/// and otherwise the failure of the store or of writing the answer.
pub(crate) async fn execute(
    (roster, service): (&Roster, &SyncService),
    action: Action,
    json: bool,
    out: &mut dyn Write,
) -> Result<(), BoxError> {
    let operator = Operator {
        json,
        roster,
        service,
    };
    match action {
        Action::Project(command) => operator.project(command, out).await,
        Action::Idea(command) => operator.idea(command, out).await,
        Action::Decision(command) => operator.decision(command, out).await,
        Action::Review(command) => operator.review(command, out).await,
    }
}

/// The use cases an operator's commands call.
struct Operator<'use_cases> {
    json: bool,
    roster: &'use_cases Roster,
    service: &'use_cases SyncService,
}

impl Operator<'_> {
    /// Runs a command about projects.
    async fn project(&self, command: ProjectCommand, out: &mut dyn Write) -> Result<(), BoxError> {
        match command {
            ProjectCommand::Create {
                key,
                name,
                owner,
                repositories,
            } => {
                let owner = self.roster.member(&owner).await.map_err(reason)?;
                let request = CreateProject {
                    actor: actor(&owner),
                    key,
                    name,
                    repositories,
                };
                let project = self
                    .service
                    .create_project(owner.id, &request)
                    .await
                    .map_err(reason)?;

                self.print(out, &listed(&owner.login, project), project_line)
            }
            ProjectCommand::List => {
                let mut projects = Vec::new();
                for owned in self.owned().await? {
                    projects.push(listed(&owned.owner.login, owned.project.to_api()));
                }

                self.print(out, &projects, |out, projects| {
                    projects
                        .iter()
                        .try_for_each(|project| project_line(out, project))
                })
            }
            ProjectCommand::Show { key } => {
                let owned = self.find(&key).await?;
                let shown = Shown {
                    members: self.members(&owned).await?,
                    listed: listed(&owned.owner.login, owned.project.to_api()),
                };

                self.print(out, &shown, |out, shown| {
                    let project = &shown.listed.project;
                    writeln!(out, "key\t{}", project.key)?;
                    writeln!(out, "name\t{}", one_line(&project.name))?;
                    writeln!(out, "owner\t{}", shown.listed.owner)?;
                    writeln!(out, "repositories\t{}", project.repositories.join(","))?;
                    agents_decide_line(out, project)?;
                    shown
                        .members
                        .iter()
                        .try_for_each(|member| writeln!(out, "member\t{}", member_line(member)))
                })
            }
            ProjectCommand::Repositories { key, add, remove } => {
                let owned = self.find(&key).await?;
                let request = ChangeProjectRepositories {
                    actor: owned.actor(),
                    add,
                    remove,
                    session: None,
                };
                let project = self
                    .service
                    .change_repositories_for(&owned.access, &request)
                    .await
                    .map_err(reason)?;

                self.print(out, &listed(&owned.owner.login, project), project_line)
            }
            ProjectCommand::AgentsDecide { key, on } => {
                let owned = self.find(&key).await?;
                let request = SetAgentsDecide {
                    actor: owned.actor(),
                    agents_decide: on,
                };
                let project = self
                    .service
                    .set_agents_decide(&owned.access, &request)
                    .await
                    .map_err(reason)?;

                self.print(out, &listed(&owned.owner.login, project), |out, listed| {
                    agents_decide_line(out, &listed.project)
                })
            }
            ProjectCommand::Member { command } => self.member(command, out).await,
        }
    }

    /// Runs a command about the members of a project.
    async fn member(
        &self,
        command: ProjectMemberCommand,
        out: &mut dyn Write,
    ) -> Result<(), BoxError> {
        match command {
            ProjectMemberCommand::Add { key, login } => {
                let owned = self.find(&key).await?;
                let invitee = self.roster.member(&login).await.map_err(reason)?;
                let invitation = self
                    .service
                    .invite(
                        &owned.access,
                        &InviteMember {
                            github_id: invitee.id,
                        },
                    )
                    .await
                    .map_err(reason)?;
                self.service
                    .accept_invitation(invitee.id, &invitation.id)
                    .await
                    .map_err(reason)?;
                self.confirm(&owned, &invitee).await?;

                self.print_members(&owned, out).await
            }
            ProjectMemberCommand::List { key } => {
                let owned = self.find(&key).await?;

                self.print_members(&owned, out).await
            }
            ProjectMemberCommand::Remove { key, login } => {
                let owned = self.find(&key).await?;
                let leaving = self.roster.member(&login).await.map_err(reason)?;

                self.service
                    .remove_member(
                        &owned.access,
                        &leaving.id.to_string(),
                        &TaskAction {
                            actor: owned.actor(),
                        },
                    )
                    .await
                    .map_err(|error| match error {
                        SyncError::Refused(Refusal::MemberNotFound) => Box::new(Refused(
                            "that member does not belong to the project".to_owned(),
                        ))
                            as BoxError,
                        other => reason(other),
                    })
            }
        }
    }

    /// Runs a command about the ideas of a project.
    async fn idea(&self, command: IdeaCommand, out: &mut dyn Write) -> Result<(), BoxError> {
        match command {
            IdeaCommand::List { project } => {
                let owned = self.find(&project).await?;
                let ideas = self.service.ideas(&owned.access).await.map_err(reason)?;

                self.print(out, &ideas.ideas, |out, ideas| {
                    ideas.iter().try_for_each(|idea| {
                        writeln!(
                            out,
                            "{}\t{}\t{}\t{}",
                            idea.id,
                            idea.state.as_str(),
                            idea.submitter,
                            one_line(&idea.text)
                        )
                    })
                })
            }
            IdeaCommand::Show { project, id } => {
                let owned = self.find(&project).await?;
                let idea = self
                    .service
                    .idea(&owned.access, &id)
                    .await
                    .map_err(reason)?;

                self.print(out, &idea, idea_lines)
            }
            IdeaCommand::Accept { project, id } => {
                let owned = self.find(&project).await?;
                let accepted = self
                    .service
                    .accept_idea_for(
                        &owned.access,
                        &id,
                        &AcceptIdea {
                            actor: owned.actor(),
                            proposal: None,
                        },
                    )
                    .await
                    .map_err(reason)?;

                self.print(out, &accepted, accepted_line)
            }
            IdeaCommand::Reject {
                project,
                id,
                reason: why,
            } => {
                let owned = self.find(&project).await?;
                let rejected = self
                    .service
                    .reject_idea_for(
                        &owned.access,
                        &id,
                        &RejectIdea {
                            actor: owned.actor(),
                            reason: why,
                        },
                    )
                    .await
                    .map_err(reason)?;

                self.print(out, &rejected, |out, idea| {
                    writeln!(out, "{}\t{}", idea.id, idea.state.as_str())
                })
            }
        }
    }

    /// Runs a command about the decisions of a project.
    async fn decision(
        &self,
        command: DecisionCommand,
        out: &mut dyn Write,
    ) -> Result<(), BoxError> {
        match command {
            DecisionCommand::Recorded { project } => {
                let owned = self.find(&project).await?;
                let recorded = self
                    .service
                    .recorded_decisions(&owned.access)
                    .await
                    .map_err(reason)?;

                self.print(out, &recorded.decisions, |out, decisions| {
                    decisions
                        .iter()
                        .try_for_each(|decision| recorded_line(out, decision))
                })
            }
            DecisionCommand::Rule { command } => self.rule(command, out).await,
            DecisionCommand::List { project } => {
                let owned = self.find(&project).await?;
                let decisions = self
                    .service
                    .decisions(&owned.access)
                    .await
                    .map_err(reason)?;

                self.print(out, &decisions.decisions, |out, decisions| {
                    decisions
                        .iter()
                        .try_for_each(|decision| decision_line(out, decision))
                })
            }
            DecisionCommand::Set {
                project,
                topic,
                text,
            } => {
                let owned = self.find(&project).await?;
                let decision = self
                    .service
                    .set_decision(
                        &owned.access,
                        &topic,
                        &SetStandingDecision {
                            actor: owned.actor(),
                            text,
                        },
                    )
                    .await
                    .map_err(reason)?;

                self.print(out, &decision, decision_line)
            }
            DecisionCommand::Revoke { project, topic } => {
                let owned = self.find(&project).await?;

                self.service
                    .revoke_decision(
                        &owned.access,
                        &topic,
                        &TaskAction {
                            actor: owned.actor(),
                        },
                    )
                    .await
                    .map_err(reason)
            }
        }
    }

    /// Runs a command about the rules of a project.
    async fn rule(&self, command: RuleCommand, out: &mut dyn Write) -> Result<(), BoxError> {
        let (project, replaces, rule) = match command {
            RuleCommand::Approve { project, rule } => (project, None, rule),
            RuleCommand::Replace { project, seq, rule } => (project, Some(seq), rule),
            RuleCommand::List { project } => {
                let owned = self.find(&project).await?;
                let kept = self.service.rules(&owned.access).await.map_err(reason)?;

                return self.print(out, &kept.rules, |out, rules| {
                    rules.iter().try_for_each(|rule| rule_line(out, rule))
                });
            }
            RuleCommand::Revoke { project, seq } => {
                let owned = self.find(&project).await?;
                let request = TaskAction {
                    actor: owned.actor(),
                };

                return self
                    .service
                    .revoke_rule(&owned.access, seq, &request)
                    .await
                    .map(drop)
                    .map_err(reason);
            }
        };
        let owned = self.find(&project).await?;
        let request = SetRule {
            actor: owned.actor(),
            question: rule.question,
            replaces,
            source: rule.source,
            text: rule.text,
        };
        let approved = self
            .service
            .set_rule(&owned.access, &request)
            .await
            .map_err(reason)?;

        self.print(out, &approved, |out, approved| {
            rule_line(out, &approved.rule)?;
            let Some(topic) = approved.standing_topic else {
                return Ok(());
            };

            writeln!(
                out,
                "standing decision\t{0}\tthe rule only guides agents; decision set {project} {0} \
                 TEXT answers every question about {0}",
                topic.as_str()
            )
        })
    }

    /// Runs a command about the review schedules of a project.
    async fn review(&self, command: ReviewCommand, out: &mut dyn Write) -> Result<(), BoxError> {
        match command {
            ReviewCommand::List { project } => {
                let owned = self.find(&project).await?;
                let listed = self
                    .service
                    .review_schedules(&owned.access)
                    .await
                    .map_err(reason)?;

                self.print(out, &listed.schedules, |out, schedules| {
                    schedules
                        .iter()
                        .try_for_each(|schedule| schedule_line(out, schedule))
                })
            }
            ReviewCommand::Set {
                project,
                lens,
                enabled,
                every_days,
                milestone,
                on_dependency_change,
                scope,
                time_box_hours,
            } => {
                let owned = self.find(&project).await?;
                let schedule = self
                    .service
                    .set_review_schedule(
                        &owned.access,
                        &lens,
                        &SetReviewSchedule {
                            actor: owned.actor(),
                            edit: ScheduleEdit {
                                enabled,
                                every_days,
                                milestone,
                                on_dependency_change,
                                scope,
                                time_box_hours,
                            },
                        },
                    )
                    .await
                    .map_err(reason)?;

                self.print(out, &schedule, schedule_line)
            }
            ReviewCommand::Remove { project, lens } => {
                let owned = self.find(&project).await?;

                self.service
                    .remove_review_schedule(
                        &owned.access,
                        &lens,
                        &TaskAction {
                            actor: owned.actor(),
                        },
                    )
                    .await
                    .map_err(reason)
            }
            ReviewCommand::Preset { project, milestone } => {
                let owned = self.find(&project).await?;
                let kept = self
                    .service
                    .apply_review_preset(
                        &owned.access,
                        &ApplyReviewPreset {
                            actor: owned.actor(),
                            milestone,
                        },
                    )
                    .await
                    .map_err(reason)?;

                self.print(out, &kept.schedules, |out, schedules| {
                    schedules
                        .iter()
                        .try_for_each(|schedule| schedule_line(out, schedule))
                })
            }
        }
    }

    /// Takes `invitee`, which just joined the project `owned`, out of it
    /// again when it left the roster meanwhile: the roster refuses to remove
    /// a member that belongs to a project, but not one that is about to join.
    /// A roster that cannot be read leaves the member in the project.
    async fn confirm(&self, owned: &Owned, invitee: &RosterMember) -> Result<(), BoxError> {
        match self.roster.member(&invitee.login).await {
            Ok(found) if found.id == invitee.id => return Ok(()),
            Err(SyncError::Internal(failure)) => return Err(failure),
            _ => {}
        }
        self.service
            .remove_member(
                &owned.access,
                &invitee.id.to_string(),
                &TaskAction {
                    actor: owned.actor(),
                },
            )
            .await
            .map_err(reason)?;

        Err(Box::new(Refused(
            "that member left the roster while it joined, so it was taken out of the project again"
                .to_owned(),
        )))
    }

    /// Returns the members of the project `owned`, its owner first.
    async fn members(&self, owned: &Owned) -> Result<Vec<Belonging>, BoxError> {
        let members = self.service.members(&owned.access).await.map_err(reason)?;
        let roster = self.roster.list().await.map_err(reason)?;

        Ok(members
            .members
            .iter()
            .map(|member| belonging(&roster, member))
            .collect())
    }

    /// Prints the members of the project `owned`.
    async fn print_members(&self, owned: &Owned, out: &mut dyn Write) -> Result<(), BoxError> {
        let members = self.members(owned).await?;

        self.print(out, &members, |out, members| {
            members
                .iter()
                .try_for_each(|member| writeln!(out, "{}", member_line(member)))
        })
    }

    /// Returns every project of the roster's members with its owner, ordered
    /// by key.
    async fn owned(&self) -> Result<Vec<Owned>, BoxError> {
        let mut owned = BTreeMap::new();
        for owner in self.roster.list().await.map_err(reason)? {
            for project in self
                .service
                .member_projects(owner.id)
                .await
                .map_err(reason)?
            {
                if project.id.owner == owner.id {
                    owned.insert(
                        project.id.key.clone(),
                        Owned {
                            access: ProjectAccess {
                                member: owner.id,
                                project: project.id.clone(),
                            },
                            owner: owner.clone(),
                            project,
                        },
                    );
                }
            }
        }

        Ok(owned.into_values().collect())
    }

    /// Returns the project the key `key` names with the member that owns it.
    async fn find(&self, key: &str) -> Result<Owned, BoxError> {
        let key = ProjectKey::parse(key).map_err(|refusal| reason(refusal.into()))?;

        self.owned()
            .await?
            .into_iter()
            .find(|owned| owned.project.id.key == key)
            .ok_or_else(|| {
                Box::new(Refused("no project of a member has that key".to_owned())) as BoxError
            })
    }

    /// Prints `value` as JSON, or as the lines `lines` writes.
    fn print<Value: Serialize + ?Sized>(
        &self,
        out: &mut dyn Write,
        value: &Value,
        lines: impl FnOnce(&mut dyn Write, &Value) -> std::io::Result<()>,
    ) -> Result<(), BoxError> {
        if self.json {
            serde_json::to_writer(&mut *out, value)?;
            writeln!(out)?;
        } else {
            lines(out, value)?;
        }

        Ok(())
    }
}

/// Returns `member` as the actor the use cases name.
fn actor(member: &RosterMember) -> Actor {
    Actor {
        github_id: member.id,
        github_login: member.login.clone(),
    }
}

/// Returns `project` with the login of its owner.
fn listed(owner: &str, project: model::Project) -> Listed {
    Listed {
        owner: owner.to_owned(),
        project,
    }
}

/// Returns `member` of a project named by its login on `roster`.
fn belonging(roster: &[RosterMember], member: &ProjectMember) -> Belonging {
    Belonging {
        added_at_ms: member.added_at_ms,
        id: member.github_id,
        login: roster
            .iter()
            .find(|held| held.id == member.github_id)
            .map(|held| held.login.clone()),
        role: member.role,
    }
}

/// Writes the line of a project: key, name, owner, and repositories.
fn project_line(out: &mut dyn Write, project: &Listed) -> std::io::Result<()> {
    writeln!(
        out,
        "{}\t{}\t{}\t{}",
        project.project.key,
        one_line(&project.project.name),
        project.owner,
        project.project.repositories.join(",")
    )
}

/// Writes the line that says whether agents decide in `project`.
fn agents_decide_line(out: &mut dyn Write, project: &model::Project) -> std::io::Result<()> {
    let answer = if project.agents_decide { "on" } else { "off" };

    writeln!(out, "agents decide\t{answer}")
}

/// Returns the line of a member of a project: identifier, login, and role.
fn member_line(member: &Belonging) -> String {
    format!(
        "{}\t{}\t{}",
        member.id,
        member.login.as_deref().unwrap_or("-"),
        member.role.as_str()
    )
}

/// Writes the line of a standing decision: topic, who set it, and its text.
fn decision_line(out: &mut dyn Write, decision: &StandingDecision) -> std::io::Result<()> {
    writeln!(
        out,
        "{}\t{}\t{}",
        decision.topic.as_str(),
        one_line(&decision.set_by),
        one_line(&decision.text)
    )
}

/// Writes the line of a rule: its `seq`, who approved it, its question, and its
/// text.
fn rule_line(out: &mut dyn Write, rule: &DecisionRecord) -> std::io::Result<()> {
    writeln!(
        out,
        "{}\t{}\t{}\t{}",
        rule.seq,
        one_line(&rule.by_login),
        one_line(&rule.question),
        one_line(&rule.choice)
    )
}

/// Writes the line of a decision of a person or an agent: its `seq`, its
/// basis, its task, its topic or `-`, its question, and its choice.
fn recorded_line(out: &mut dyn Write, decision: &DecisionRecord) -> std::io::Result<()> {
    writeln!(
        out,
        "{}\t{}\t#{}\t{}\t{}\t{}",
        decision.seq,
        decision.basis.as_str(),
        decision.task.unwrap_or_default(),
        decision.topic.map_or("-", Topic::as_str),
        one_line(&decision.question),
        one_line(&decision.choice)
    )
}

/// Writes the line of a review schedule: lens, `on` or `off`, days between
/// reviews, time box in hours, home milestone, when the next review is due
/// (`-` before the first), and its scope.
fn schedule_line(out: &mut dyn Write, kept: &ReviewSchedule) -> std::io::Result<()> {
    let schedule = &kept.schedule;
    let due = schedule
        .next_due_at_ms
        .map_or_else(|| "-".to_owned(), |due| due.to_string());

    writeln!(
        out,
        "{}\t{}\t{}\t{}\tM{}\t{}\t{}",
        schedule.lens.as_str(),
        if schedule.enabled { "on" } else { "off" },
        schedule.every_days,
        schedule.time_box_hours,
        schedule.milestone,
        due,
        one_line(&schedule.scope)
    )
}

/// Writes the line of an accepted idea: its identifier, the milestone the
/// tasks were filed under, and their numbers. Then, for each new task, a
/// `related` line for each open task that may conflict with it, with the
/// reason and title, and an `unchecked` line with how many open tasks were
/// compared with it by title alone, when some were.
fn accepted_line(out: &mut dyn Write, accepted: &IdeaAccepted) -> std::io::Result<()> {
    let tasks: Vec<String> = accepted
        .tasks
        .iter()
        .map(|number| format!("#{number}"))
        .collect();
    let mut text = format!(
        "{}\tM{}\t{}\n",
        accepted.idea.id,
        accepted.milestone,
        tasks.join(",")
    );
    for listed in &accepted.related {
        for task in &listed.related {
            let _ = writeln!(
                text,
                "related\t#{}\t#{}\t{}\t{}",
                listed.task,
                task.number,
                reason_text(&task.reason),
                one_line(&task.title)
            );
        }
        if listed.unchecked > 0 {
            let _ = writeln!(text, "unchecked\t#{}\t{}", listed.task, listed.unchecked);
        }
    }

    out.write_all(text.as_bytes())
}

/// Returns why an open task is listed as possibly conflicting, as a
/// `related` line says it.
fn reason_text(reason: &RelatedReason) -> String {
    match reason {
        RelatedReason::CloseInMeaning => "close in meaning".to_owned(),
        RelatedReason::SharesWords(words) => {
            format!("shares the title words {}", words.join(", "))
        }
    }
}

/// Writes an idea and the proposal it holds, one fact to a line.
fn idea_lines(out: &mut dyn Write, idea: &Idea) -> std::io::Result<()> {
    writeln!(out, "id\t{}", idea.id)?;
    writeln!(out, "state\t{}", idea.state.as_str())?;
    writeln!(out, "submitter\t{}", one_line(&idea.submitter))?;
    writeln!(out, "text\t{}", one_line(&idea.text))?;
    if let Some(failure) = &idea.failure {
        writeln!(out, "failure\t{}", one_line(failure))?;
    }
    let Some(proposal) = &idea.proposal else {
        return Ok(());
    };
    match &proposal.milestone {
        ProposedMilestone::Existing(number) => {
            writeln!(out, "milestone\tM{number}")?;
        }
        ProposedMilestone::New(new) => {
            writeln!(out, "milestone\tnew\t{}", one_line(&new.title))?;
        }
    }
    for question in &proposal.questions {
        writeln!(out, "question\t{}", one_line(question))?;
    }

    proposal
        .tasks
        .iter()
        .try_for_each(|task| writeln!(out, "task\t{}", one_line(&task.title)))
}

/// Returns `text` on one line: its words, one space apart.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
#[path = "operator_test.rs"]
mod tests;
