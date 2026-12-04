//! Independent, test-only backend implemented exclusively through public APIs.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ag_harness::model::{ModelMessage, ModelMetadata};
use ag_harness::recovery::{HostTurnRecord, HostTurnStatus};
use ag_harness::store::{
    Admission, AdmissionState, CompactionBackoff, CompactionSource, HistoryProjection,
    LoadedSession, ModelSwitch, NewSession, Reservation, ReservedTurn, SessionCheckpoint,
    StoreBackend, StoreIdentity, TurnAdmission, TurnOwner, WriteRecord, WriteStatus,
};
use ag_harness::{SessionError, TurnError, TurnOutcome};
use async_trait::async_trait;
use sha2::{Digest as _, Sha256};
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::context::{HistoryTurn, TurnStop};
use crate::store_fixture::HistoryTurnFixture as _;

pub(crate) struct ExternalStore {
    pub(crate) renewed: Notify,
    pub(crate) renewals: AtomicUsize,
    identity: StoreIdentity,
    initial_lease: Duration,
    renewal_lease: Duration,
    sessions: Mutex<HashMap<String, Record>>,
}

struct Record {
    loaded: LoadedSession,
    next_turn: i64,
    owner: Option<(TurnOwner, Instant)>,
    pending: Vec<ModelMessage>,
    requests: Vec<HostTurnRecord>,
    writes: Vec<(Vec<u8>, WriteRecord)>,
}

impl Record {
    fn admission_state(&self, host_id: Option<&str>) -> AdmissionState {
        AdmissionState {
            active_turn: self.owner.is_some(),
            latest_options: None,
            model_generation: self.loaded.model_generation,
            request: host_id.and_then(|host_id| self.request(host_id)),
            unresolved_commands: false,
        }
    }

    fn set_status(&mut self, owner: &TurnOwner, status: HostTurnStatus) {
        if let Some(record) = self
            .requests
            .iter_mut()
            .find(|record| record.turn_position == owner.turn_position())
        {
            record.status = status;
        }
    }

    fn request(&self, id: &str) -> Option<HostTurnRecord> {
        let mut record = self
            .requests
            .iter()
            .find(|record| record.request.id() == id)?
            .clone();
        record.writes = self
            .writes
            .iter()
            .filter(|(_, write)| write.turn_position == record.turn_position)
            .map(|(_, write)| write.clone())
            .collect();

        Some(record)
    }

    fn bounded(&self) -> LoadedSession {
        let mut loaded = self.loaded.clone();
        let boundary = loaded
            .checkpoint
            .as_ref()
            .map_or(-1, SessionCheckpoint::covered_through)
            .max(loaded.projection.start().saturating_sub(1));
        loaded.latest_finished_turn = self.latest_finished_turn();
        let mut turns: Vec<(i64, HistoryTurn)> = loaded
            .turns
            .iter()
            .filter(|(position, _)| *position > boundary)
            .cloned()
            .collect();
        while turns
            .iter()
            .flat_map(|(_, turn)| &turn.messages)
            .map(ModelMessage::retained_bytes)
            .sum::<usize>()
            > loaded.max_history_bytes
        {
            turns.remove(0);
        }
        loaded.turns = turns;

        loaded
    }

    fn latest_finished_turn(&self) -> Option<i64> {
        self.loaded
            .turns
            .iter()
            .map(|(position, _)| *position)
            .max()
    }

    /// Returns the oldest uncovered turns, whole, that fit `max_bytes`; the
    /// oldest is always returned.
    fn compaction_source(&self, max_bytes: usize) -> CompactionSource {
        let checkpoint = self.loaded.checkpoint.clone();
        let boundary = checkpoint
            .as_ref()
            .map_or(-1, SessionCheckpoint::covered_through);
        let mut remaining = max_bytes;
        let mut turns = Vec::new();
        for (position, turn) in &self.loaded.turns {
            let bytes = turn
                .messages
                .iter()
                .map(ModelMessage::retained_bytes)
                .sum::<usize>();
            if *position <= boundary {
                continue;
            }
            if bytes > remaining && !turns.is_empty() {
                break;
            }
            remaining = remaining.saturating_sub(bytes);
            turns.push((*position, turn.clone()));
        }

        CompactionSource { checkpoint, turns }
    }

    /// Ends the active turn with its persisted messages and, for a stopped
    /// turn, its stop record.
    fn finish(&mut self, owner: &TurnOwner, stop: Option<TurnStop>) {
        let stop = stop.map(|stop| TurnStop {
            unfinished_writes: self
                .writes
                .iter()
                .filter(|(_, write)| {
                    write.turn_position == owner.turn_position()
                        && write.status == WriteStatus::Pending
                })
                .map(|(_, write)| write.path.clone())
                .collect(),
            ..stop
        });
        // A switch needs an idle session, so the selection is the one the
        // turn was reserved under.
        let turn = HistoryTurn::new(std::mem::take(&mut self.pending))
            .with_model(self.loaded.recorded_model());
        let turn = match stop {
            Some(stop) => turn.with_stop(stop),
            None => turn,
        };
        self.loaded.turns.push((owner.turn_position(), turn));
        self.owner = None;
    }

    fn recover(&mut self) {
        if let Some((owner, deadline)) = self.owner.clone()
            && deadline <= Instant::now()
        {
            self.set_status(&owner, HostTurnStatus::Interrupted { kind: None });
            self.finish(&owner, Some(TurnStop::default()));
        }
    }

    fn validate(&self, owner: &TurnOwner) -> Result<(), SessionError> {
        if self
            .owner
            .as_ref()
            .is_some_and(|(active, deadline)| active == owner && *deadline > Instant::now())
        {
            return Ok(());
        }

        Err(SessionError::OwnershipLost {
            id: owner.session_id().to_string(),
            turn_position: owner.turn_position(),
        })
    }
}

impl ExternalStore {
    fn complete(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
        outcome: Option<&TurnOutcome>,
        projection: HistoryProjection,
    ) -> Result<(), SessionError> {
        let mut sessions = self.sessions.lock().expect("sessions");
        let session = sessions.get_mut(owner.session_id()).expect("session");
        session.validate(owner)?;
        session.pending.extend_from_slice(messages);
        if let Some(outcome) = outcome {
            session.set_status(owner, HostTurnStatus::Completed(Box::new(outcome.clone())));
        }
        session.finish(owner, None);
        session.loaded.projection = projection;

        Ok(())
    }

    pub(crate) fn new() -> Self {
        Self::with_leases(Duration::from_secs(300), Duration::from_secs(300))
    }

    pub(crate) fn with_leases(initial_lease: Duration, renewal_lease: Duration) -> Self {
        Self {
            renewed: Notify::new(),
            renewals: AtomicUsize::new(0),
            identity: StoreIdentity::unique(),
            initial_lease,
            renewal_lease,
            sessions: Mutex::default(),
        }
    }
}

#[async_trait]
impl StoreBackend for ExternalStore {
    fn identity(&self) -> &StoreIdentity {
        &self.identity
    }

    async fn create_session(
        &self,
        config: &NewSession,
        metadata: Option<ModelMetadata>,
        max_history_bytes: usize,
    ) -> Result<(), SessionError> {
        let mut sessions = self.sessions.lock().expect("sessions");
        if sessions.contains_key(config.id()) {
            return Err(SessionError::AlreadyExists {
                id: config.id().to_string(),
            });
        }
        sessions.insert(
            config.id().to_string(),
            Record {
                loaded: LoadedSession {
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
                owner: None,
                pending: Vec::new(),
                requests: Vec::new(),
                writes: Vec::new(),
            },
        );

        Ok(())
    }

    async fn load_session(&self, id: &str) -> Result<LoadedSession, SessionError> {
        let mut sessions = self.sessions.lock().expect("sessions");
        let session = sessions
            .get_mut(id)
            .ok_or_else(|| SessionError::NotFound { id: id.to_string() })?;
        session.recover();

        Ok(session.bounded())
    }

    async fn switch_model(&self, id: &str, switch: &ModelSwitch) -> Result<i64, SessionError> {
        let mut sessions = self.sessions.lock().expect("sessions");
        let session = sessions
            .get_mut(id)
            .ok_or_else(|| SessionError::NotFound { id: id.to_string() })?;
        session.recover();
        switch.check_history(
            session
                .loaded
                .turns
                .iter()
                .flat_map(|(_, turn)| &turn.messages),
        )?;
        let next = switch.admit(id, &session.admission_state(None))?;
        session.loaded.model_generation = next;
        session.loaded.projection = HistoryProjection::default();
        session.loaded.compaction_backoff = CompactionBackoff::default();
        session.loaded.registration_identity = Some(switch.identity().clone());
        session.loaded.provider = switch.metadata().map(|value| value.provider().to_string());
        session.loaded.model = switch.metadata().map(|value| value.model().to_string());
        Ok(next)
    }

    async fn reserve_turn(
        &self,
        id: &str,
        admission: &TurnAdmission,
    ) -> Result<Reservation, SessionError> {
        let mut sessions = self.sessions.lock().expect("sessions");
        let session = sessions
            .get_mut(id)
            .ok_or_else(|| SessionError::NotFound { id: id.to_string() })?;
        session.recover();
        let turn = match admission.admit(id, session.admission_state(admission.host_id()))? {
            Admission::Recorded(record) => return Ok(Reservation::Recorded(record)),
            Admission::Reserve(turn) => turn,
        };
        let position = session.next_turn;
        let owner = TurnOwner::new(
            self.identity.clone(),
            id.to_string(),
            position,
            position.to_le_bytes().to_vec(),
        );
        let deadline = Instant::now() + self.initial_lease;
        if let Some(request) = turn.request() {
            session.requests.push(HostTurnRecord {
                commands: Vec::new(),
                model: Some(session.loaded.recorded_model()),
                request: request.clone(),
                status: HostTurnStatus::InProgress,
                turn_position: position,
                writes: Vec::new(),
            });
        }
        let bounded = session.bounded();
        session.next_turn += 1;
        session.owner = Some((owner.clone(), deadline));
        session.pending = vec![turn.message().clone()];

        Ok(Reservation::Reserved(
            ReservedTurn::new(owner, deadline, bounded.turns)
                .with_checkpoint(bounded.checkpoint)
                .with_projection(bounded.projection),
        ))
    }

    async fn load_compaction_source(
        &self,
        session_id: &str,
        max_history_bytes: usize,
    ) -> Result<CompactionSource, SessionError> {
        let mut sessions = self.sessions.lock().expect("sessions");
        let Some(session) = sessions.get_mut(session_id) else {
            return Ok(CompactionSource::default());
        };
        session.recover();

        Ok(session.compaction_source(max_history_bytes))
    }

    async fn load_call_ids(&self, session_id: &str) -> Result<HashSet<String>, SessionError> {
        let sessions = self.sessions.lock().expect("sessions");
        let Some(session) = sessions.get(session_id) else {
            return Ok(HashSet::new());
        };
        let call_ids = session
            .loaded
            .turns
            .iter()
            .flat_map(|(_, turn)| &turn.messages)
            .chain(&session.pending)
            .flat_map(|message| match message {
                ModelMessage::AssistantToolCall(call) => std::slice::from_ref(call),
                ModelMessage::AssistantToolCalls(calls) => calls,
                _ => &[],
            })
            .map(|call| call.id().to_string())
            .collect();

        Ok(call_ids)
    }

    async fn publish_checkpoint(
        &self,
        session_id: &str,
        checkpoint: &SessionCheckpoint,
    ) -> Result<(), SessionError> {
        let mut sessions = self.sessions.lock().expect("sessions");
        let session = sessions
            .get_mut(session_id)
            .ok_or_else(|| SessionError::NotFound {
                id: session_id.to_string(),
            })?;
        session.recover();
        let latest_finished = session.latest_finished_turn();
        let stale =
            session.loaded.model_generation != checkpoint.model_generation()
                || latest_finished
                    .is_none_or(|latest_finished| checkpoint.covered_through() > latest_finished)
                || session.loaded.checkpoint.as_ref().is_some_and(|existing| {
                    existing.covered_through() > checkpoint.covered_through()
                });
        if stale {
            return Err(SessionError::CheckpointStale {
                id: session_id.to_string(),
            });
        }
        session.loaded.checkpoint = Some(checkpoint.clone());

        Ok(())
    }

    async fn record_compaction_backoff(
        &self,
        session_id: &str,
        backoff: CompactionBackoff,
    ) -> Result<(), SessionError> {
        self.sessions
            .lock()
            .expect("sessions")
            .get_mut(session_id)
            .ok_or_else(|| SessionError::NotFound {
                id: session_id.to_string(),
            })?
            .loaded
            .compaction_backoff = backoff;

        Ok(())
    }

    async fn load_request(
        &self,
        id: &str,
        host_id: &str,
    ) -> Result<Option<HostTurnRecord>, SessionError> {
        let mut sessions = self.sessions.lock().expect("sessions");
        let session = sessions
            .get_mut(id)
            .ok_or_else(|| SessionError::NotFound { id: id.into() })?;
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
        let mut sessions = self.sessions.lock().expect("sessions");
        let session = sessions.get_mut(owner.session_id()).expect("session");
        session.validate(owner)?;
        let deadline = Instant::now() + self.renewal_lease;
        session.owner = Some((owner.clone(), deadline));
        self.renewals.fetch_add(1, Ordering::SeqCst);
        self.renewed.notify_one();

        Ok(deadline)
    }

    async fn append_messages(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
    ) -> Result<(), SessionError> {
        let mut sessions = self.sessions.lock().expect("sessions");
        let session = sessions.get_mut(owner.session_id()).expect("session");
        session.validate(owner)?;
        session.pending.extend_from_slice(messages);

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
        let mut sessions = self.sessions.lock().expect("sessions");
        let session = sessions.get_mut(owner.session_id()).expect("session");
        session.validate(owner)?;
        let kind = error.kind();
        session.set_status(owner, HostTurnStatus::Failed { kind });
        session.finish(
            owner,
            Some(TurnStop {
                failed: true,
                kind: Some(kind),
                ..TurnStop::default()
            }),
        );

        Ok(())
    }

    async fn interrupt(&self, owner: &TurnOwner) -> Result<(), SessionError> {
        let mut sessions = self.sessions.lock().expect("sessions");
        if let Some(session) = sessions.get_mut(owner.session_id())
            && session
                .owner
                .as_ref()
                .is_some_and(|(active, _)| active == owner)
        {
            let kind = owner.interruption;
            session.set_status(owner, HostTurnStatus::Interrupted { kind });
            session.finish(
                owner,
                Some(TurnStop {
                    kind,
                    ..TurnStop::default()
                }),
            );
        }

        Ok(())
    }

    async fn load_writes(&self, id: &str) -> Result<Vec<WriteRecord>, SessionError> {
        let sessions = self.sessions.lock().expect("sessions");

        Ok(sessions
            .get(id)
            .expect("session")
            .writes
            .iter()
            .map(|(_, record)| record.clone())
            .collect())
    }

    async fn write_intent(
        &self,
        owner: &TurnOwner,
        call: &str,
        root: &Path,
        path: &str,
        expected: Option<&[u8]>,
        resulting: &[u8],
    ) -> Result<i64, SessionError> {
        let mut sessions = self.sessions.lock().expect("sessions");
        let session = sessions.get_mut(owner.session_id()).expect("session");
        session.validate(owner)?;
        let id = i64::try_from(session.writes.len()).expect("id");
        session.writes.push((
            owner.token().to_vec(),
            WriteRecord {
                id,
                call_id: call.to_string(),
                expected_hash: expected.map(|bytes| hex::encode(Sha256::digest(bytes))),
                resulting_hash: hex::encode(Sha256::digest(resulting)),
                path: path.to_string(),
                repository_root: root.to_path_buf(),
                status: WriteStatus::Pending,
                turn_position: owner.turn_position(),
            },
        ));

        Ok(id)
    }

    async fn finish_write(
        &self,
        owner: &TurnOwner,
        id: i64,
        applied: bool,
    ) -> Result<(), SessionError> {
        let mut sessions = self.sessions.lock().expect("sessions");
        let session = sessions.get_mut(owner.session_id()).expect("session");
        let status = if applied {
            WriteStatus::Applied
        } else {
            WriteStatus::Failed
        };
        let record = session
            .writes
            .iter_mut()
            .find(|(token, record)| {
                token == owner.token()
                    && record.id == id
                    && record.turn_position == owner.turn_position()
                    && owner.store_identity() == &self.identity
                    && (record.status == WriteStatus::Pending || record.status == status)
            })
            .ok_or_else(|| SessionError::OwnershipLost {
                id: owner.session_id().to_string(),
                turn_position: owner.turn_position(),
            })?;
        record.1.status = status;

        Ok(())
    }
}
