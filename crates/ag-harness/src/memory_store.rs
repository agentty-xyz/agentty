//! Process-local session storage with atomic lifecycle and journal mutations.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use tokio::time::Instant;

use crate::call_id::CallIds;
use crate::context::{self, HistoryLimit, HistoryProjection, HistoryTurn, TurnStop};
use crate::model::{ModelMessage, ModelMetadata};
use crate::recovery::{HostRequest, HostTurnRecord, HostTurnStatus};
use crate::reservation::TURN_LEASE_SECONDS;
use crate::session::INTERRUPTED;
use crate::store::{
    Admission, AdmissionState, CompactionBackoff, CompactionSource, LoadedSession, ModelSwitch,
    NewSession, Reservation, ReservedTurn, StoreBackend, StoreIdentity, StoredTurn,
    StoredTurnOptions, TurnAdmission, TurnOwner, WriteRecord, WriteStatus,
};
use crate::transcript::{TurnFailure, TurnRange, TurnStatus};
use crate::usage::TurnUsage;
use crate::write_journal::content_hash;
use crate::{ErrorKind, SessionError, TurnError, TurnOutcome};

/// In-memory session history and write journals, with no restart durability.
///
/// Clones share backing state and identity. Independently constructed stores
/// are isolated, even when their session identifiers match. Inject with
/// [`crate::Harness::store`]; one-shot turns never access this store.
/// Canonical records remain in memory for the backing state's lifetime; the
/// history budget limits replay, not total memory consumption.
#[derive(Clone)]
pub struct MemoryStore {
    identity: StoreIdentity,
    state: Arc<Mutex<State>>,
}

impl MemoryStore {
    /// Creates an empty store with a unique process-local backing identity.
    pub fn new() -> Self {
        Self {
            identity: StoreIdentity::unique(),
            state: Arc::default(),
        }
    }

    fn complete(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
        outcome: Option<&TurnOutcome>,
        projection: HistoryProjection,
    ) -> Result<(), SessionError> {
        self.validate_identity(owner)?;
        let mut state = self.lock();
        let session = state.owned_session(owner)?;
        let turn = session.live_turn(owner)?;
        if turn.request.is_some() && outcome.is_none() {
            return Err(SessionError::InvalidData {
                reason: "host turn completion requires its terminal outcome".into(),
            });
        }
        turn.outcome = outcome.cloned();
        turn.messages.extend_from_slice(messages);
        turn.status = Status::Completed;
        turn.finished_at = Some(SystemTime::now());
        session.configuration.projection = projection;

        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn validate_identity(&self, owner: &TurnOwner) -> Result<(), SessionError> {
        if owner.store_identity() != &self.identity {
            return Err(lost(owner));
        }

        Ok(())
    }
}

impl Default for MemoryStore {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl StoreBackend for MemoryStore {
    async fn load_commands(
        &self,
        session_id: &str,
    ) -> Result<Vec<crate::bash::CommandRecord>, SessionError> {
        self.lock()
            .sessions
            .get(session_id)
            .map(|session| session.commands.clone())
            .ok_or_else(|| SessionError::NotFound {
                id: session_id.into(),
            })
    }

    async fn command_intent(
        &self,
        owner: &TurnOwner,
        intent: &crate::bash::CommandIntent,
    ) -> Result<i64, SessionError> {
        self.validate_identity(owner)?;
        let mut state = self.lock();
        let id = state
            .next_command
            .checked_add(1)
            .ok_or_else(|| lost(owner))?;
        state.next_command = id;
        let session = state.owned_session(owner)?;
        session.live_turn(owner)?;
        session.commands.push(crate::bash::CommandRecord::pending(
            id,
            owner.clone(),
            intent.clone(),
        ));

        Ok(id)
    }

    async fn finish_command(
        &self,
        owner: &TurnOwner,
        id: i64,
        outcome: &crate::bash::CommandOutcome,
    ) -> Result<(), SessionError> {
        self.validate_identity(owner)?;
        let mut state = self.lock();
        let session = state.owned_session(owner)?;
        let command = session
            .commands
            .iter_mut()
            .find(|command| command.id == id && command.owner == *owner)
            .ok_or_else(|| lost(owner))?;
        if command
            .outcome
            .as_ref()
            .is_some_and(|previous| previous != outcome)
        {
            return Err(lost(owner));
        }
        command.outcome = Some(outcome.clone());

        Ok(())
    }

    async fn reconcile_command(&self, owner: &TurnOwner, id: i64) -> Result<(), SessionError> {
        self.validate_identity(owner)?;
        let mut state = self.lock();
        let session = state.owned_session(owner)?;
        session.recover();
        if session
            .turns
            .iter()
            .any(|turn| turn.owner == *owner && turn.status == Status::Running)
        {
            return Err(lost(owner));
        }
        let command = session
            .commands
            .iter_mut()
            .find(|command| command.id == id && command.owner == *owner)
            .ok_or_else(|| lost(owner))?;
        command.reconciled = true;

        Ok(())
    }

    async fn load_transcript(
        &self,
        session_id: &str,
        range: &TurnRange,
    ) -> Result<Vec<StoredTurn>, SessionError> {
        let mut state = self.lock();
        let session = state
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| SessionError::NotFound {
                id: session_id.to_string(),
            })?;
        session.recover();
        let (start, end, newest) = range.stored_bounds();
        let mut turns: Vec<StoredTurn> = session
            .turns
            .iter()
            .rev()
            .filter(|turn| (start..end).contains(&turn.owner.turn_position()))
            .filter_map(TurnRecord::stored)
            .take(usize::try_from(newest).unwrap_or(usize::MAX))
            .collect();
        turns.reverse();

        Ok(turns)
    }

    async fn fork_session(
        &self,
        source: &str,
        through: i64,
        target: &str,
    ) -> Result<(), SessionError> {
        let mut state = self.lock();
        let State {
            next_command,
            next_write,
            sessions,
        } = &mut *state;
        let session = sessions
            .get_mut(source)
            .ok_or_else(|| SessionError::NotFound {
                id: source.to_string(),
            })?;
        session.recover();
        if !session
            .turns
            .iter()
            .any(|turn| turn.owner.turn_position() == through && turn.status != Status::Running)
        {
            return Err(SessionError::TurnNotFound {
                id: source.to_string(),
                turn: through.unsigned_abs(),
            });
        }
        if sessions.contains_key(target) {
            return Err(SessionError::AlreadyExists {
                id: target.to_string(),
            });
        }
        let fork = sessions[source].fork(&self.identity, through, target, next_command, next_write);
        sessions.insert(target.to_string(), fork);

        Ok(())
    }

    async fn record_usage(&self, owner: &TurnOwner, usage: &TurnUsage) -> Result<(), SessionError> {
        self.validate_identity(owner)?;
        let mut state = self.lock();
        state.owned_session(owner)?.live_turn(owner)?.usage = Some(*usage);

        Ok(())
    }

    fn identity(&self) -> &StoreIdentity {
        &self.identity
    }

    async fn create_session(
        &self,
        config: &NewSession,
        metadata: Option<ModelMetadata>,
        max_history_bytes: usize,
    ) -> Result<(), SessionError> {
        if config.id().trim().is_empty() {
            return Err(SessionError::InvalidData {
                reason: "session identifier must not be empty".to_string(),
            });
        }
        let mut state = self.lock();
        if state.sessions.contains_key(config.id()) {
            return Err(SessionError::AlreadyExists {
                id: config.id().to_string(),
            });
        }
        state.sessions.insert(
            config.id().to_string(),
            Record {
                commands: Vec::new(),
                configuration: LoadedSession {
                    checkpoint: None,
                    compaction_backoff: CompactionBackoff::default(),
                    latest_finished_turn: None,
                    model_generation: 0,
                    max_history_bytes,
                    model: metadata.as_ref().map(|value| value.model().to_string()),
                    output: config.output().clone(),
                    projection: HistoryProjection::default(),
                    provider: metadata.as_ref().map(|value| value.provider().to_string()),
                    registration_identity: config.registration_identity().cloned(),
                    system_prompt: config.system_prompt().map(str::to_string),
                    turns: Vec::new(),
                },
                next_turn: 0,
                turns: Vec::new(),
                writes: Vec::new(),
            },
        );

        Ok(())
    }

    async fn load_session(&self, id: &str) -> Result<LoadedSession, SessionError> {
        let mut state = self.lock();
        let session = state
            .sessions
            .get_mut(id)
            .ok_or_else(|| SessionError::NotFound { id: id.to_string() })?;
        session.recover();
        let mut loaded = session.configuration.clone();
        loaded.latest_finished_turn = session.latest_finished_turn();
        (loaded.turns, loaded.projection) = session.history();

        Ok(loaded)
    }

    async fn load_compaction_source(
        &self,
        session_id: &str,
        max_history_bytes: usize,
    ) -> Result<CompactionSource, SessionError> {
        let mut state = self.lock();
        let Some(session) = state.sessions.get_mut(session_id) else {
            return Ok(CompactionSource::default());
        };
        session.recover();

        Ok(session.compaction_source(max_history_bytes))
    }

    async fn load_call_ids(&self, session_id: &str) -> Result<HashSet<String>, SessionError> {
        let state = self.lock();

        Ok(state
            .sessions
            .get(session_id)
            .into_iter()
            .flat_map(|session| &session.turns)
            .flat_map(|turn| CallIds::of(&turn.messages))
            .map(str::to_string)
            .collect())
    }

    async fn publish_checkpoint(
        &self,
        session_id: &str,
        checkpoint: &crate::store::SessionCheckpoint,
    ) -> Result<(), SessionError> {
        let mut state = self.lock();
        let session = state
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| SessionError::NotFound {
                id: session_id.to_string(),
            })?;
        session.recover();
        let outdated = session.configuration.model_generation != checkpoint.model_generation()
            || session
                .latest_finished_turn()
                .is_none_or(|finished| checkpoint.covered_through() > finished)
            || session
                .configuration
                .checkpoint
                .as_ref()
                .is_some_and(|existing| existing.covered_through() > checkpoint.covered_through());
        if outdated {
            return Err(SessionError::CheckpointStale {
                id: session_id.to_string(),
            });
        }
        session.configuration.checkpoint = Some(checkpoint.clone());

        Ok(())
    }

    async fn record_compaction_backoff(
        &self,
        session_id: &str,
        backoff: CompactionBackoff,
    ) -> Result<(), SessionError> {
        let mut state = self.lock();
        state
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| SessionError::NotFound {
                id: session_id.to_string(),
            })?
            .configuration
            .compaction_backoff = backoff;

        Ok(())
    }

    async fn switch_model(&self, id: &str, switch: &ModelSwitch) -> Result<i64, SessionError> {
        let mut state = self.lock();
        let session = state
            .sessions
            .get_mut(id)
            .ok_or_else(|| SessionError::NotFound { id: id.to_string() })?;
        session.recover();
        switch.check_history(
            session
                .turns
                .iter()
                .filter(|turn| turn.status != Status::Running)
                .flat_map(|turn| turn.messages.iter()),
        )?;
        let next = switch.admit(id, &session.admission_state(None))?;
        session.configuration.model_generation = next;
        session.configuration.projection = HistoryProjection::default();
        session.configuration.compaction_backoff = CompactionBackoff::default();
        session.configuration.registration_identity = Some(switch.identity().clone());
        session.configuration.provider =
            switch.metadata().map(|value| value.provider().to_string());
        session.configuration.model = switch.metadata().map(|value| value.model().to_string());

        Ok(next)
    }

    async fn reserve_turn(
        &self,
        session_id: &str,
        admission: &TurnAdmission,
    ) -> Result<Reservation, SessionError> {
        let mut state = self.lock();
        let session = state
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| SessionError::NotFound {
                id: session_id.to_string(),
            })?;
        session.recover();
        let turn =
            match admission.admit(session_id, session.admission_state(admission.host_id()))? {
                Admission::Recorded(record) => return Ok(Reservation::Recorded(record)),
                Admission::Reserve(turn) => turn,
            };
        let text_output = StoredTurnOptions::decode(turn.options())?.text_output();
        let position = session.next_turn;
        let next_position = position
            .checked_add(1)
            .ok_or_else(|| SessionError::InvalidData {
                reason: "session turn position exceeds integer range".to_string(),
            })?;
        let owner = TurnOwner::new(
            self.identity.clone(),
            session_id.to_string(),
            position,
            position.to_le_bytes().to_vec(),
        );
        let deadline = Instant::now() + Duration::from_secs(TURN_LEASE_SECONDS.unsigned_abs());
        let (history, projection) = session.history();
        session.turns.push(TurnRecord {
            model: session.configuration.recorded_model(),
            deadline,
            error_attempts: None,
            error_retry_wait: None,
            error_type: None,
            finished_at: None,
            messages: vec![turn.message().clone()],
            outcome: None,
            owner: owner.clone(),
            request: turn.request().cloned(),
            started_at: SystemTime::now(),
            status: Status::Running,
            text_output,
            usage: None,
        });
        session.next_turn = next_position;

        Ok(Reservation::Reserved(
            ReservedTurn::new(owner, deadline, history)
                .with_checkpoint(session.configuration.checkpoint.clone())
                .with_projection(projection),
        ))
    }

    async fn load_request(
        &self,
        session_id: &str,
        host_id: &str,
    ) -> Result<Option<HostTurnRecord>, SessionError> {
        let mut state = self.lock();
        let session = state
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| SessionError::NotFound {
                id: session_id.to_string(),
            })?;
        session.recover();

        Ok(session.request(host_id))
    }

    async fn complete_request(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
        outcome: &TurnOutcome,
        projection: HistoryProjection,
    ) -> Result<(), SessionError> {
        self.complete(owner, messages, Some(outcome), projection)
    }

    async fn renew(&self, owner: &TurnOwner) -> Result<Instant, SessionError> {
        self.validate_identity(owner)?;
        let mut state = self.lock();
        let turn = state.owned_session(owner)?.live_turn(owner)?;
        turn.deadline = Instant::now() + Duration::from_secs(TURN_LEASE_SECONDS.unsigned_abs());

        Ok(turn.deadline)
    }

    async fn append_messages(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
    ) -> Result<(), SessionError> {
        self.validate_identity(owner)?;
        let mut state = self.lock();
        state
            .owned_session(owner)?
            .live_turn(owner)?
            .messages
            .extend_from_slice(messages);

        Ok(())
    }

    async fn complete_turn(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
        projection: HistoryProjection,
    ) -> Result<(), SessionError> {
        self.complete(owner, messages, None, projection)
    }

    async fn fail_turn(&self, owner: &TurnOwner, error: &TurnError) -> Result<(), SessionError> {
        self.validate_identity(owner)?;
        let mut state = self.lock();
        let session = state.owned_session(owner)?;
        let turn = session.live_turn(owner)?;
        let failure = TurnFailure::of(error);
        turn.status = Status::Failed;
        turn.error_attempts = failure.attempts;
        turn.error_retry_wait = failure.retry_wait;
        turn.error_type = Some(failure.kind.stored_name());
        turn.finished_at = Some(SystemTime::now());

        Ok(())
    }

    async fn interrupt(&self, owner: &TurnOwner) -> Result<(), SessionError> {
        self.validate_identity(owner)?;
        let mut state = self.lock();
        if let Some(session) = state.sessions.get_mut(owner.session_id())
            && let Some(turn) = session.turns.last_mut()
            && turn.owner == *owner
            && turn.status == Status::Running
        {
            turn.status = Status::Interrupted;
            turn.error_type = Some(owner.interruption_error_type());
            turn.finished_at = Some(SystemTime::now());
        }

        Ok(())
    }

    async fn load_writes(&self, session_id: &str) -> Result<Vec<WriteRecord>, SessionError> {
        Ok(self
            .lock()
            .sessions
            .get(session_id)
            .map_or_else(Vec::new, |session| session.writes.clone()))
    }

    async fn write_intent(
        &self,
        owner: &TurnOwner,
        call_id: &str,
        root: &Path,
        path: &str,
        expected: Option<&[u8]>,
        resulting: &[u8],
    ) -> Result<i64, SessionError> {
        self.validate_identity(owner)?;
        let mut state = self.lock();
        let id = state
            .next_write
            .checked_add(1)
            .ok_or_else(|| SessionError::InvalidData {
                reason: "write identifier exceeds integer range".to_string(),
            })?;
        let session = state.owned_session(owner)?;
        session.live_turn(owner)?;
        session.writes.push(WriteRecord {
            call_id: call_id.to_string(),
            expected_hash: expected.map(content_hash),
            id,
            path: path.to_string(),
            repository_root: root.to_path_buf(),
            resulting_hash: content_hash(resulting),
            status: WriteStatus::Pending,
            turn_position: owner.turn_position(),
        });
        state.next_write = id;

        Ok(id)
    }

    async fn finish_write(
        &self,
        owner: &TurnOwner,
        id: i64,
        applied: bool,
    ) -> Result<(), SessionError> {
        self.validate_identity(owner)?;
        let mut state = self.lock();
        let session = state.owned_session(owner)?;
        if !session.turns.iter().any(|turn| turn.owner == *owner) {
            return Err(lost(owner));
        }
        let status = if applied {
            WriteStatus::Applied
        } else {
            WriteStatus::Failed
        };
        let record = session
            .writes
            .iter_mut()
            .find(|record| {
                record.id == id
                    && record.turn_position == owner.turn_position()
                    && (record.status == WriteStatus::Pending || record.status == status)
            })
            .ok_or_else(|| lost(owner))?;
        record.status = status;

        Ok(())
    }
}

#[derive(Default)]
struct State {
    next_command: i64,
    next_write: i64,
    sessions: HashMap<String, Record>,
}

impl State {
    fn owned_session(&mut self, owner: &TurnOwner) -> Result<&mut Record, SessionError> {
        self.sessions
            .get_mut(owner.session_id())
            .ok_or_else(|| lost(owner))
    }
}

struct Record {
    commands: Vec<crate::bash::CommandRecord>,
    configuration: LoadedSession,
    next_turn: i64,
    turns: Vec<TurnRecord>,
    writes: Vec<WriteRecord>,
}

impl Record {
    fn admission_state(&self, host_id: Option<&str>) -> AdmissionState {
        AdmissionState {
            active_turn: self
                .turns
                .last()
                .is_some_and(|turn| turn.status == Status::Running),
            latest_options: None,
            model_generation: self.configuration.model_generation,
            request: host_id.and_then(|host_id| self.request(host_id)),
            unresolved_commands: self
                .commands
                .iter()
                .any(crate::bash::CommandRecord::blocks_admission),
        }
    }

    fn request(&self, host_id: &str) -> Option<HostTurnRecord> {
        let turn = self.turns.iter().find(|turn| {
            turn.request
                .as_ref()
                .is_some_and(|request| request.id() == host_id)
        })?;
        let request = turn.request.clone()?;
        let status = match turn.status {
            Status::Running => HostTurnStatus::InProgress,
            Status::Completed => HostTurnStatus::Completed(Box::new(turn.outcome.clone()?)),
            Status::Failed => HostTurnStatus::failed(turn.error_type.as_deref()),
            Status::Interrupted => HostTurnStatus::interrupted(turn.error_type.as_deref()),
        };
        let turn_position = turn.owner.turn_position();

        Some(HostTurnRecord {
            commands: self
                .commands
                .iter()
                .filter(|command| command.owner.turn_position() == turn_position)
                .cloned()
                .collect(),
            model: Some(turn.model.clone()),
            request,
            status,
            turn_position,
            writes: self
                .writes
                .iter()
                .filter(|write| write.turn_position == turn_position)
                .cloned()
                .collect(),
        })
    }

    /// Returns session `target`, a copy of this session's configuration and
    /// of its turns through position `through` with their command and write
    /// records, under owners of `target` and newly assigned record IDs.
    fn fork(
        &self,
        identity: &StoreIdentity,
        through: i64,
        target: &str,
        next_command: &mut i64,
        next_write: &mut i64,
    ) -> Self {
        let owner = |owner: &TurnOwner| {
            TurnOwner::new(
                identity.clone(),
                target.to_string(),
                owner.turn_position(),
                owner.token().to_vec(),
            )
        };
        let mut configuration = self.configuration.clone();
        configuration
            .checkpoint
            .take_if(|checkpoint| checkpoint.covered_through() > through);
        configuration.projection = HistoryProjection::default();
        configuration.compaction_backoff = CompactionBackoff::default();
        let commands = self
            .commands
            .iter()
            .filter(|command| command.owner.turn_position() <= through)
            .map(|command| {
                *next_command = next_command.saturating_add(1);
                let mut copy = command.clone();
                copy.id = *next_command;
                copy.owner = owner(&command.owner);

                copy
            })
            .collect();
        let turns = self
            .turns
            .iter()
            .filter(|turn| turn.owner.turn_position() <= through)
            .map(|turn| TurnRecord {
                owner: owner(&turn.owner),
                ..turn.clone()
            })
            .collect();
        let writes = self
            .writes
            .iter()
            .filter(|write| write.turn_position <= through)
            .map(|write| {
                *next_write = next_write.saturating_add(1);

                WriteRecord {
                    id: *next_write,
                    ..write.clone()
                }
            })
            .collect();

        Self {
            commands,
            configuration,
            next_turn: through.saturating_add(1),
            turns,
            writes,
        }
    }

    fn recover(&mut self) {
        if let Some(turn) = self.turns.last_mut()
            && turn.status == Status::Running
            && turn.deadline <= Instant::now()
        {
            turn.status = Status::Interrupted;
            turn.error_type = Some(INTERRUPTED.to_string());
            turn.finished_at = Some(SystemTime::now());
        }
    }

    fn latest_finished_turn(&self) -> Option<i64> {
        self.turns
            .iter()
            .filter(|turn| turn.status != Status::Running)
            .map(|turn| turn.owner.turn_position())
            .max()
    }

    /// Returns the finished turns the stored projection replays within the
    /// byte budget, oldest first with their positions, and the projection
    /// they follow.
    fn history(&self) -> (Vec<(i64, HistoryTurn)>, HistoryProjection) {
        let projection = self.configuration.projection;
        let boundary = self
            .configuration
            .checkpoint
            .as_ref()
            .map_or(-1, crate::store::SessionCheckpoint::covered_through)
            .max(projection.start().saturating_sub(1));
        let turns = self
            .turns
            .iter()
            .filter(|turn| turn.status != Status::Running && turn.owner.turn_position() > boundary)
            .map(|turn| {
                (
                    turn.owner.turn_position(),
                    HistoryTurn {
                        messages: turn.messages.clone(),
                        model: Some(turn.model.clone()),
                        stop: self.stop(turn),
                    },
                )
            })
            .collect::<Vec<_>>();

        context::project_history(
            &turns,
            projection,
            &HistoryLimit::bytes(self.configuration.max_history_bytes),
        )
    }

    fn compaction_source(&self, max_history_bytes: usize) -> CompactionSource {
        let checkpoint = self.configuration.checkpoint.clone();
        let boundary = checkpoint
            .as_ref()
            .map_or(-1, crate::store::SessionCheckpoint::covered_through);
        let oldest_first = self
            .turns
            .iter()
            .filter(|turn| turn.status != Status::Running && turn.owner.turn_position() > boundary)
            .map(|turn| {
                (
                    turn.owner.turn_position(),
                    HistoryTurn {
                        messages: turn.messages.clone(),
                        model: Some(turn.model.clone()),
                        stop: self.stop(turn),
                    },
                )
            });

        CompactionSource {
            checkpoint,
            turns: context::fit_oldest_history_bytes(oldest_first, max_history_bytes),
        }
    }

    /// Describes a stopped turn and its effects without a recorded outcome.
    fn stop(&self, turn: &TurnRecord) -> Option<TurnStop> {
        if turn.status == Status::Completed {
            return None;
        }
        let position = turn.owner.turn_position();

        Some(TurnStop {
            failed: turn.status == Status::Failed,
            kind: turn
                .error_type
                .as_deref()
                .and_then(ErrorKind::from_stored_name),
            unfinished_commands: self
                .commands
                .iter()
                .filter(|command| {
                    command.owner.turn_position() == position && command.outcome.is_none()
                })
                .map(|command| command.intent.command.clone())
                .collect(),
            unfinished_writes: self
                .writes
                .iter()
                .filter(|write| {
                    write.turn_position == position && write.status == WriteStatus::Pending
                })
                .map(|write| write.path.clone())
                .collect(),
        })
    }

    fn live_turn(&mut self, owner: &TurnOwner) -> Result<&mut TurnRecord, SessionError> {
        self.turns
            .last_mut()
            .filter(|turn| {
                turn.owner == *owner
                    && turn.status == Status::Running
                    && turn.deadline > Instant::now()
            })
            .ok_or_else(|| lost(owner))
    }
}

#[derive(Clone)]
struct TurnRecord {
    deadline: Instant,
    error_attempts: Option<u32>,
    error_retry_wait: Option<Duration>,
    error_type: Option<String>,
    finished_at: Option<SystemTime>,
    messages: Vec<ModelMessage>,
    model: crate::store::RecordedModel,
    outcome: Option<TurnOutcome>,
    owner: TurnOwner,
    request: Option<HostRequest>,
    started_at: SystemTime,
    status: Status,
    text_output: bool,
    usage: Option<TurnUsage>,
}

impl TurnRecord {
    /// Returns the transcript record of this turn, or `None` while it runs.
    fn stored(&self) -> Option<StoredTurn> {
        let status = match self.status {
            Status::Running => return None,
            Status::Completed => TurnStatus::Completed,
            Status::Failed => TurnStatus::Failed,
            Status::Interrupted => TurnStatus::Interrupted,
        };

        Some(
            StoredTurn::new(
                self.owner.turn_position(),
                status,
                self.started_at,
                self.finished_at.unwrap_or(self.started_at),
                self.messages.clone(),
            )
            .with_error_type(self.error_type.clone())
            .with_error_delivery(self.error_attempts, self.error_retry_wait)
            .with_outcome(self.outcome.clone())
            .with_text_output(self.text_output)
            .with_usage(self.usage),
        )
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Status {
    Running,
    Completed,
    Failed,
    Interrupted,
}

fn lost(owner: &TurnOwner) -> SessionError {
    SessionError::OwnershipLost {
        id: owner.session_id().to_string(),
        turn_position: owner.turn_position(),
    }
}

#[cfg(test)]
#[path = "memory_store_test.rs"]
mod tests;
