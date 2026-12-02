//! `Harness` entry point for one-shot model turns and durable sessions, with
//! session builders, turn handles, and history.

use std::future::{Future, IntoFuture};
#[cfg(any(not(feature = "sqlite"), not(feature = "native-sandbox")))]
use std::future::{Ready, ready};
use std::hash::{BuildHasher, RandomState};
use std::num::NonZeroUsize;
#[cfg(feature = "sqlite")]
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::json;
use sha2::{Digest, Sha256};
use thiserror::Error;
#[cfg(feature = "sqlite")]
use tokio::sync::OnceCell;
use tokio::sync::Semaphore;

use crate::approval::{Approval, ApprovalHandler, DEFAULT_APPROVAL_TIMEOUT};
use crate::auxiliary_model::{AuxiliaryModel, SizingOverrides};
use crate::budget::{BudgetLedger, Unlimited};
use crate::calibration::ContextCalibration;
use crate::cancellation::{ControlledTurn, TurnControl};
use crate::catalog::{
    CatalogError, ModelCatalog, ModelHandle, ModelId, ModelSelector, Pricing, Role,
};
use crate::compaction::{
    self, CompactionBackoff, CompactionSource, MAX_SUMMARY_BYTES, SessionCheckpoint,
};
use crate::context::{
    self, ContextBudget, ContextBudgetError, ContextEstimator, ContextPolicy, ContextSummaryPolicy,
    HeuristicContextEstimator, HistoryLimit, HistoryProjection, HistoryTurn, ReplayedHistory,
};
use crate::delegation::DelegateModelWarning;
use crate::effect::Effects;
use crate::engine::{Engine, EngineFailure, FinishedTurn, PriorRequests, TurnBash};
use crate::error::{HarnessError, RunError};
use crate::event::{
    CompactionOutcome, CompactionReport, RunEventKind, RunFailure, SessionId, TurnIndex,
};
use crate::file_system::{FileSystem, LocalFileSystem};
use crate::input::{InputBlock, TurnInput};
use crate::instruction::InstructionFiles;
use crate::lifecycle::{
    LifecycleEmitter, LifecycleId, LifecycleObserver, TurnErrorType, TurnLifecycle,
};
use crate::limit::{LimitKind, RunLimits};
use crate::memory_store::MemoryStore;
use crate::model::{Model, ModelError, ModelMessage, ModelRequest, ReasoningEffort};
use crate::model_profile::ModelProfile;
use crate::model_registry::{ModelRegistration, ModelRegistry, ModelRegistryError};
#[cfg(any(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
use crate::provider::ModelProvider;
use crate::recovery::{ExecutionIdentity, HostRequest, HostTurnAcquisition, HostTurnRecord};
use crate::repository::Repository;
use crate::request_option::OutputMode;
use crate::reservation::TurnGuard;
use crate::run::{Run, RunJournal, RunRequest, Usage};
#[cfg(feature = "native-sandbox")]
use crate::sandbox::{Sandbox, SandboxGate};
use crate::schema_contract::{self, OutputSchema};
use crate::session::{LoadedSession, ModelSelectionError, NewSession, SessionError};
use crate::session_model::ReplayTarget;
#[cfg(feature = "sqlite")]
use crate::sqlite_store::Database;
use crate::store::{AcquiredTurn, SessionStore};
#[cfg(feature = "native-sandbox")]
use crate::tool::Builtin;
use crate::tool::ToolSet;
use crate::tool_handler::ToolSelection;
use crate::transcript::{TurnRange, TurnRecord};
use crate::turn::{
    HistoryActivity, ModelRequestActivity, ModelRequestPurpose, TurnError, TurnOptions,
    TurnOutcome, TurnReport,
};
use crate::usage::{Cost, TurnUsage, UsageTotals};
use crate::write_journal::WriteRecord;
use crate::{reservation, session_model};

/// Retained history bytes of a new session whose model declares no context
/// window, whose window leaves no room for history, or whose estimator
/// cannot convert weight into bytes; also the safety cap of every budget
/// derived from a context window.
const DEFAULT_MAX_HISTORY_BYTES: usize = 256 * 1024;
/// Former default per-turn tool-call limit, still hashed into host-request
/// fingerprints so requests recorded before its removal stay recognizable.
const LEGACY_FINGERPRINT_MAX_TOOL_CALLS: usize = 8;

/// Durable, resumable sequence of model turns.
///
/// Owns its runtime resources and captured defaults, so it can outlive the
/// creating harness and move into a spawned task.
pub struct Session {
    checkpoint: Option<SessionCheckpoint>,
    /// Shared with the copies that run this handle's streamed turns.
    compaction_backoff: Arc<Mutex<CompactionBackoff>>,
    database: Arc<dyn SessionStore>,
    harness: Harness,
    history: SessionHistory,
    id: String,
    model_generation: i64,
    output: OutputMode,
    system_prompt: Option<String>,
}

impl Session {
    /// Selects a registered model for subsequent turns of an idle session.
    ///
    /// Adopts the registration's context budget and estimator, replacing any
    /// estimator set with [`Harness::context_estimator`], discards the
    /// in-memory calibration of the previous model's estimates, and fences
    /// older handles, including when switching back to a previous
    /// registration. Stored history stays as each model wrote it: when a
    /// later request goes to a model of another reasoning family (all
    /// `OpenAI` Responses models form one family, each OpenAI-compatible
    /// server model its own, and every other provider one), turns an earlier
    /// family produced replay their reasoning as short notes, and switching
    /// back replays that reasoning natively again. Every switch, including
    /// one within a provider, restarts the history projection, so the new
    /// model's first request shares no cached prompt prefix with the old
    /// one.
    /// A model registered with [`ModelRegistry::register`] or
    /// [`ModelRegistry::register_shared`] has no prices, so later runs
    /// report no [`crate::Cost`] and their turns count as unpriced, no
    /// catalog concurrency cap, so later requests no longer take its
    /// permits, and no cataloged maximum output for budget estimates; one
    /// registered with [`ModelRegistry::register_catalog_entry`] brings its
    /// catalog entry's prices, concurrency cap, and maximum output instead.
    /// The switch also drops the catalog and its summary model, so
    /// compaction and round summaries run on the registered model, and
    /// clears the automatic-compaction backoff, so the next due turn
    /// compacts again.
    /// A model named for delegated children (see
    /// [`Harness::set_delegate_model`]) is checked against the registered
    /// model like a new choice: it stays, sized and calibrated afresh,
    /// while that model's server answers it, also when the registered
    /// model has no catalog entry, and is dropped otherwise, so children
    /// run on the registered model and [`Self::delegate_model`] returns
    /// `None`. The switch never fails for it; the next turn of this handle
    /// reports the drop once, as its
    /// [`TurnReport::delegate_model_warning`] and a streamed run's
    /// [`crate::RunEventKind::DelegateModelDropped`], unless
    /// [`Self::set_delegate_model`] names a model first.
    /// Ordinary completed messages and tool groups remain intact. Recovery
    /// lookup remains usable on stale handles; new execution requires a fresh
    /// handle. The session keeps its stored history byte budget (see
    /// [`Harness::max_history_bytes`]); it is not re-derived from the new
    /// model's context window, while per-request weight fitting follows the
    /// new budget.
    ///
    /// # Errors
    /// Returns an error for an unknown key, active turn or unsettled effect,
    /// stale handle, unsupported history, or persistence failure. A dropped
    /// waiter can still commit the switch; resume to observe its result.
    pub async fn switch_model(
        &mut self,
        registry: &ModelRegistry,
        key: &str,
    ) -> Result<(), SessionError> {
        let registration = registry.resolve(key)?.clone();
        self.output
            .check_model(registration.model().as_ref())
            .map_err(TurnError::from)?;
        let generation = reservation::switch_model(
            Arc::clone(&self.database),
            self.id.clone(),
            self.model_generation,
            registration.clone(),
        )
        .await?;
        let config = self.harness.config_mut();
        config.adopt_catalog_entry(registration.catalog_entry());
        config.model = registration.model();
        config.context_budget = registration.context_budget();
        config.context_calibration = ContextCalibration::default();
        config.context_estimator = Arc::new(registration.capabilities().profile.estimator());
        // The registration replaces the cataloged model, so summaries and
        // compaction follow it instead of the catalog.
        config.catalog = None;
        config.summary_model = None;
        config.sizing_overrides = SizingOverrides::default();
        config.recheck_delegate_model();
        if config.execution_identity.is_none()
            || config.model_registration.as_ref().is_some_and(|previous| {
                config.execution_identity.as_ref() == Some(previous.identity())
            })
        {
            config.execution_identity = Some(registration.identity().clone());
        }
        config.model_registration = Some(registration);
        self.model_generation = generation;
        // The store cleared the backoff with the switch, so the new model is
        // not kept waiting for the old one's failures.
        *self.backoff() = CompactionBackoff::default();

        Ok(())
    }

    /// Loads all command intents and outcomes, including interrupted turns.
    ///
    /// # Errors
    /// Returns a store failure if command records cannot be loaded.
    pub async fn commands(&self) -> Result<Vec<crate::bash::CommandRecord>, SessionError> {
        self.database.load_commands(&self.id).await
    }

    /// Explicitly asserts that a stopped turn's command no longer prevents safe
    /// execution. The host must first stop or otherwise account for its
    /// effects. This never runs a command, erases its unknown outcome, or
    /// rolls back writes. Prefer retained `TurnControl::retry_settlement`
    /// while a control is available.
    ///
    /// # Errors
    /// Rejects another session/store/owner or a still-live turn.
    pub async fn reconcile_command(
        &self,
        record: &crate::bash::CommandRecord,
    ) -> Result<(), SessionError> {
        if record.owner().session_id() != self.id
            || record.owner().store_identity() != self.database.identity()
        {
            return Err(SessionError::InvalidData {
                reason: "command belongs to another session".into(),
            });
        }
        self.database
            .reconcile_command(record.owner(), record.id)
            .await?;
        crate::command_settlement::Commands::reconcile(record);

        Ok(())
    }

    /// Generates and publishes a compaction checkpoint covering the oldest
    /// uncovered finished turns, replacing covered turns with a structured
    /// summary in later outgoing requests.
    ///
    /// Generation runs the harness's summary model (see
    /// [`HarnessBuilder::summary_model_selector`]), or the session's current
    /// model when none resolved; [`Self::compact_with`] selects the model
    /// explicitly. The checkpoint records the generating model as its
    /// provenance, or none when that model reports no metadata, and the
    /// lifecycle attributes the generation requests to it. Generation runs
    /// through the shared engine with every tool denied, outside store
    /// writer transactions, and bounded by that model's effective context
    /// budget: the previous checkpoint's summary and the oldest uncovered
    /// turns that fit render, as JSON, into its source. The checkpoint
    /// covers exactly the rendered turns, so turns left out for size stay
    /// uncovered until a later call summarizes them. Dropping the returned
    /// future cancels generation before anything is published. Publication
    /// is atomic and only succeeds while the model selection and existing
    /// coverage are still current. On any failure the previous checkpoint
    /// stays usable and projection falls back to bounded recent history.
    /// Canonical messages, host requests, model provenance, and write
    /// journals always remain intact.
    ///
    /// Returns `None` without a model call when no finished turn is
    /// uncovered.
    ///
    /// # Errors
    /// Returns [`SessionError`] for a stale handle, model or validation
    /// failure, a summary violating the bounded checkpoint schema or no
    /// smaller than its source, or a publication rejected as
    /// [`SessionError::CheckpointStale`].
    pub async fn compact(&mut self) -> Result<Option<SessionCheckpoint>, SessionError> {
        let summary_model = self.harness.inner.summary_model.clone();

        self.compact_using(summary_model).await
    }

    /// Generates and publishes a compaction checkpoint like
    /// [`Self::compact`], but on the model `selector` resolves from the
    /// harness's catalog in place of the summary model. The session's
    /// model, or the configured summary model, keeps its own calibration;
    /// any other model is sized like a summary model and calibrated afresh
    /// for this call.
    ///
    /// # Errors
    /// Returns [`SessionError::ModelSelection`] before any model call when
    /// the harness's model did not come from a catalog, the catalog cannot
    /// resolve `selector`, or the selected model lacks structured output or
    /// rejects the checkpoint schema, and otherwise the errors of
    /// [`Self::compact`].
    pub async fn compact_with(
        &mut self,
        selector: impl Into<ModelSelector>,
    ) -> Result<Option<SessionCheckpoint>, SessionError> {
        let summary_model = self
            .harness
            .inner
            .resolve_summary_model(&selector.into())
            .map_err(SessionError::ModelSelection)?;

        self.compact_using(summary_model).await
    }

    /// Returns the checkpoint this handle currently projects ahead of recent
    /// turns. Acquisition refreshes it together with replayed history.
    pub fn checkpoint(&self) -> Option<&SessionCheckpoint> {
        self.checkpoint.as_ref()
    }

    /// Chooses the cataloged model `summary` to write this handle's
    /// compaction checkpoints and round summaries, like
    /// [`Harness::set_summary_model`], such as after
    /// [`Self::switch_model`] dropped the previous choice. It applies to
    /// turns this handle starts afterwards and is never recorded.
    ///
    /// # Errors
    /// Returns the errors of [`Harness::set_summary_model`], keeping the
    /// previous summary model.
    pub fn set_summary_model(&mut self, summary: &ModelHandle) -> Result<(), HarnessError> {
        self.harness.set_summary_model(summary)
    }

    /// Returns the catalog identifier of the model that writes this handle's
    /// compaction checkpoints, like [`Harness::summary_model`].
    pub fn summary_model(&self) -> Option<&ModelId> {
        self.harness.summary_model()
    }

    /// Names the cataloged model `delegate` to answer the children of this
    /// handle's `delegate` calls, like [`Harness::set_delegate_model`],
    /// such as after [`Self::switch_model`] dropped the previous choice. It
    /// applies to turns this handle starts afterwards and is never
    /// recorded.
    ///
    /// # Errors
    /// Returns the errors of [`Harness::set_delegate_model`], keeping the
    /// previous choice.
    pub fn set_delegate_model(&mut self, delegate: &ModelHandle) -> Result<(), HarnessError> {
        self.harness.set_delegate_model(delegate)
    }

    /// Returns the catalog identifier of the model that answers the
    /// children of this handle's `delegate` calls, like
    /// [`Harness::delegate_model`].
    pub fn delegate_model(&self) -> Option<&ModelId> {
        self.harness.delegate_model()
    }

    /// Generates and publishes a compaction checkpoint with
    /// `summary_model`, or the session's model when `None`.
    async fn compact_using(
        &mut self,
        summary_model: Option<AuxiliaryModel>,
    ) -> Result<Option<SessionCheckpoint>, SessionError> {
        let mut requests = CompactionRequests::default();

        self.compact_reporting(summary_model.as_ref(), None, &mut requests)
            .await
    }

    /// Under [`ContextPolicy::AutoCompact`], publishes a checkpoint on the
    /// harness's summary model inside the admitted turn at `turn_position`
    /// when its uncovered history weighs more than the policy's threshold
    /// of `available_history_weight` after the current checkpoint, or when
    /// the replayed history already leaves out turns no checkpoint covers,
    /// unless a recent failure backs it off, and drops the turns the session's
    /// checkpoint then covers from the loaded history. The generation may
    /// spend only the share of the turn's limits that
    /// [`RunLimits::compaction_share`] leaves it, and is skipped when the
    /// limits leave it none. Appends the requests it completes to
    /// `requests`. Returns `None` when no compaction ran, and otherwise its
    /// outcome.
    ///
    /// # Errors
    ///
    /// Returns a failure of the turn's run rather than of compaction: the
    /// run's budget ledger refusing a request, its wall-clock limit, or a
    /// store failure. Those neither fall back to eviction nor back off.
    async fn auto_compact(
        &mut self,
        enclosing: EnclosingTurn<'_>,
        turn_position: i64,
        available_history_weight: u64,
        requests: &mut CompactionRequests,
    ) -> Result<Option<CompactionOutcome>, SessionError> {
        if turn_position < self.backoff().retry_at {
            return Ok(None);
        }
        let estimator = self.harness.inner.context_estimator.as_ref();
        let (_, remaining_weight) = self.checkpoint_room(available_history_weight);
        let Some(threshold) = self
            .harness
            .inner
            .context_policy
            .compaction_threshold(remaining_weight)
        else {
            return Ok(None);
        };
        let history_weight = context::projected_history_weight(
            self.history.turns(),
            self.history.projection,
            estimator,
        );
        // The replayed history can already leave out turns no checkpoint
        // covers, because the byte budget, re-projection, or an earlier
        // request's fitting dropped them before the rest reached the
        // threshold. The compaction source loads those turns from the
        // store, so they are summarized instead of lost.
        let first_uncovered = self.checkpoint.as_ref().map_or(0, |checkpoint| {
            checkpoint.covered_through().saturating_add(1)
        });
        let dropped_uncovered = self.history.projection.start() > first_uncovered;
        if history_weight <= threshold && !dropped_uncovered {
            return Ok(None);
        }
        let Some(limits) = enclosing.limits.compaction_share() else {
            return Ok(None);
        };
        let summary_model = self.harness.inner.summary_model.clone();
        let model = summary_model
            .as_ref()
            .map_or(self.harness.inner.model_id.clone(), |summary| {
                Some(summary.id.clone())
            });
        let enclosing = EnclosingTurn {
            limits,
            ..enclosing
        };
        let result = self
            .compact_reporting(summary_model.as_ref(), Some(enclosing), requests)
            .await;
        if let Some(covered_through) = self
            .checkpoint
            .as_ref()
            .map(SessionCheckpoint::covered_through)
        {
            self.history
                .turns
                .retain(|(position, _)| *position > covered_through);
        }
        let outcome = match result {
            Ok(checkpoint) => {
                self.store_backoff(CompactionBackoff::default()).await;

                checkpoint.map_or(CompactionOutcome::NothingToCover, |checkpoint| {
                    CompactionOutcome::Compacted {
                        covered_through: TurnIndex::from_position(checkpoint.covered_through()),
                        model,
                    }
                })
            }
            Err(error) if Self::fails_enclosing_turn(&error) => return Err(error),
            Err(error) => {
                let backoff = self.backoff().after_failure(turn_position);
                self.store_backoff(backoff).await;

                CompactionOutcome::Failed(RunFailure::from(&RunError::from(error)))
            }
        };

        Ok(Some(outcome))
    }

    /// Returns whether a failed automatic compaction fails its turn too
    /// because the turn's own requests would meet the same failure: the
    /// run's budget ledger refused a request, its wall-clock limit passed,
    /// or the store failed. A failed or rejected summary, or one that
    /// reached the compaction's own share of the run's request or token
    /// limit, fails only the compaction.
    fn fails_enclosing_turn(error: &SessionError) -> bool {
        match error {
            SessionError::Turn(error) => matches!(
                error,
                TurnError::BudgetRefused { .. }
                    | TurnError::LimitReached {
                        limit: LimitKind::WallTime
                    }
            ),
            SessionError::Checkpoint(_) | SessionError::CheckpointStale { .. } => false,
            _ => true,
        }
    }

    /// Locks the automatic compaction backoff this handle shares with its
    /// streamed turns.
    fn backoff(&self) -> MutexGuard<'_, CompactionBackoff> {
        self.compaction_backoff
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Replaces the handle's compaction backoff with `backoff` and, when it
    /// changed, stores it with the session, so a handle resumed for a later
    /// turn honours it. A store that refuses the write leaves only this
    /// handle's copy; the turn goes on.
    async fn store_backoff(&self, backoff: CompactionBackoff) {
        let changed = std::mem::replace(&mut *self.backoff(), backoff) != backoff;
        if changed {
            let _ = self
                .database
                .record_compaction_backoff(&self.id, backoff)
                .await;
        }
    }

    /// Generates and publishes a compaction checkpoint with `summary_model`,
    /// or the session's model when `None`, and appends the generation's
    /// completed model requests to `requests`. Inside an `enclosing` turn,
    /// the generation shares that turn's lifecycle turn and control and
    /// leaves the newest loaded turn uncovered when the source reaches it
    /// and another turn is uncovered.
    async fn compact_reporting(
        &mut self,
        summary_model: Option<&AuxiliaryModel>,
        enclosing: Option<EnclosingTurn<'_>>,
        requests: &mut CompactionRequests,
    ) -> Result<Option<SessionCheckpoint>, SessionError> {
        let loaded = self.database.load_session(&self.id).await?;
        crate::session_model::check_generation(
            &self.id,
            loaded.model_generation,
            self.model_generation,
        )?;
        let mut source = self
            .database
            .load_compaction_source(&self.id, loaded.max_history_bytes)
            .await?;
        if source.turns.is_empty() {
            self.checkpoint = source.checkpoint;

            return Ok(None);
        }
        let newest_loaded = self.history.turns().last().map(|(position, _)| *position);
        if enclosing.is_some()
            && source.turns.len() > 1
            && source.turns.last().map(|(position, _)| *position) == newest_loaded
        {
            source.turns.pop();
        }
        let schema = compaction::summary_schema().map_err(SessionError::Schema)?;
        // Selection already checked that a summary model serves the schema.
        // Inside a turn, compaction requests count toward its share of the
        // turn's limits.
        let options = TurnOptions::from_output(schema)
            .with_limits(enclosing.map_or_else(RunLimits::default, |enclosing| enclosing.limits));
        let (input, covered_through, source_bytes) =
            self.compaction_input(summary_model, &source, &options)?;
        let outcome = self
            .harness
            .run_compaction(summary_model, input, &options, enclosing, requests)
            .await?;
        compaction::accept_summary(outcome.output(), MAX_SUMMARY_BYTES, source_bytes)?;
        // Provenance names the generating model; one reporting no metadata
        // is unknown rather than the session's model.
        let (provider, model) = match summary_model {
            Some(summary) => summary.model.metadata().map_or((None, None), |metadata| {
                (
                    Some(metadata.provider().to_string()),
                    Some(metadata.model().to_string()),
                )
            }),
            None => (loaded.provider, loaded.model),
        };
        let checkpoint = SessionCheckpoint::new(
            covered_through,
            self.model_generation,
            provider,
            model,
            outcome.output().clone(),
        )?;
        self.database
            .publish_checkpoint(&self.id, &checkpoint)
            .await?;
        self.checkpoint = Some(checkpoint.clone());

        Ok(Some(checkpoint))
    }

    /// Renders the bounded generation source: the previous summary plus the
    /// oldest uncovered turns that fit the effective context budget of
    /// `summary_model`, or else the session's model, dropping the newest
    /// while the source does not fit. Returns the source with the position
    /// of the newest rendered turn, which the checkpoint covers through,
    /// and the source's rendered bytes.
    fn compaction_input(
        &self,
        summary_model: Option<&AuxiliaryModel>,
        source: &CompactionSource,
        options: &TurnOptions,
    ) -> Result<(TurnInput, i64, usize), SessionError> {
        let previous = source.checkpoint.as_ref().map(SessionCheckpoint::summary);
        let mut turns: Vec<(i64, Vec<ModelMessage>)> = source
            .turns
            .iter()
            .map(|(position, turn)| (*position, turn.replay()))
            .collect();

        loop {
            let rendered = compaction::render_source(previous, &turns);
            let source_bytes = rendered.len();
            let input = TurnInput::text(rendered);
            match self.harness.admit_mandatory_content(
                summary_model,
                Some(compaction::GENERATION_INSTRUCTIONS),
                &input,
                options,
            ) {
                Ok(_) => {
                    let covered_through = turns.last().map_or(-1, |(position, _)| *position);

                    return Ok((input, covered_through, source_bytes));
                }
                Err(_) if turns.len() > 1 => {
                    turns.pop();
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Returns the stable application-provided session identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns durable write intents and recorded outcomes, including failed
    /// turns.
    ///
    /// Records survive history eviction and reopening. This reads stored
    /// outcomes without inspecting or modifying the repository's current
    /// files.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] if journal loading fails.
    pub async fn writes(&self) -> Result<Vec<WriteRecord>, SessionError> {
        self.database.load_writes(&self.id).await
    }

    /// Returns the range of the settled turns this handle loaded for replay:
    /// those after its compaction checkpoint that fit its history budget,
    /// or an empty span, whose bounds carry no meaning, when it loaded none.
    ///
    /// Like [`Self::checkpoint`], it is a snapshot taken when the handle was
    /// resumed and refreshed only when [`Self::turn`] admits a turn, before
    /// the turn runs. [`Self::run`] runs on a copy and [`Self::compact`]
    /// does not reload history, so neither refreshes it. Read it right after
    /// [`Harness::resume`] for the turns the next turn replays; a request
    /// whose context budget is tighter may still leave the oldest out.
    ///
    /// Pass it to [`Self::transcript`] to read those turns in full.
    pub fn replayed_range(&self) -> TurnRange {
        let turns = self.history.turns();
        let index = |(position, _): &(i64, _)| TurnIndex::from_position(*position);
        let start = turns.first().map_or(TurnIndex::new(0), index);
        let end = turns
            .last()
            .map_or(start, |turn| TurnIndex::new(index(turn).get() + 1));

        TurnRange::Span(start..end)
    }

    /// Returns the settled turns `range` selects, oldest first, with their
    /// input, instructions, items, and final output.
    ///
    /// Reads every selected turn in full, including turns the history
    /// budget or a compaction checkpoint keeps out of later requests, and
    /// never a turn still running. Loads only the selected turns.
    ///
    /// # Errors
    ///
    /// Returns an [`crate::ErrorKind::NotFound`] failure for a missing
    /// session, and an [`crate::ErrorKind::Store`] failure when the store
    /// cannot load the turns or does not support transcripts.
    pub async fn transcript(&self, range: TurnRange) -> Result<Vec<TurnRecord>, HarnessError> {
        let turns = self.database.load_transcript(&self.id, &range).await?;

        Ok(turns.into_iter().map(TurnRecord::from_stored).collect())
    }

    /// Returns the tokens and cost summed over every settled turn: completed,
    /// failed, including turns stopped by a run limit, and interrupted ones,
    /// never a turn still running.
    ///
    /// Each turn's usage is recorded when the session admits it and as its
    /// model requests complete, so a stopped turn keeps the usage of its
    /// completed requests; a failed usage write stops the turn with
    /// [`TurnError::UsageJournal`]. Turns recorded before usage was stored
    /// take their unpriced usage from a stored outcome, kept for turns run
    /// with a host request ID, and otherwise count as
    /// [`UsageTotals::unknown_turns`].
    ///
    /// # Errors
    ///
    /// Returns an [`crate::ErrorKind::NotFound`] failure for a missing
    /// session, and an [`crate::ErrorKind::Store`] failure when the store
    /// cannot load the usage or does not support it.
    pub async fn usage(&self) -> Result<UsageTotals, HarnessError> {
        let turns = self.database.load_usage(&self.id).await?;

        Ok(UsageTotals::from_turns(&turns))
    }

    /// Runs one turn with the session defaults and records it durably.
    ///
    /// Plain strings are text input; use [`TurnInput`] for ordered text and
    /// images. Shorthand for `self.turn(input).await`; use [`Self::turn`] for
    /// per-turn options, host IDs, or cancellation.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] when the model turn or persistence operation
    /// fails.
    pub async fn send(&mut self, input: impl Into<TurnInput>) -> Result<TurnOutcome, SessionError> {
        self.turn(input).await
    }

    /// Configures one durable turn. Await the result to run it, or call
    /// [`SessionTurn::start`] to keep a cancellation control.
    ///
    /// Without [`SessionTurn::options`] the turn resolves the stored session
    /// schema and the captured tool defaults afresh; earlier explicit
    /// overrides are not inherited.
    pub fn turn(&mut self, input: impl Into<TurnInput>) -> SessionTurn<'_> {
        SessionTurn {
            host_id: None,
            input: input.into(),
            options: None,
            session: self,
        }
    }

    /// Starts one durable run of `request`; await the returned [`Run`] for
    /// its [`crate::RunOutcome`].
    ///
    /// Unset request options use the stored session output mode and the
    /// captured default tool set; request options never change the stored
    /// ones.
    /// The run executes on its own task with a copy of this handle, like
    /// [`SessionTurn::start`], and owns its cancellation. Its turn joins the
    /// session history that later runs and turns replay. A request with a
    /// [`RunRequest::host_id`] is idempotent like a turn with
    /// [`SessionTurn::host_id`].
    pub fn run(&self, request: RunRequest) -> Run {
        let budget = request.ledger();
        let host_id = request.request_id();
        let config = &self.harness.inner;
        let turn = request.into_turn(Some(&self.output), &config.tools);
        let journal = RunJournal::new(
            Arc::clone(&self.database),
            self.id.clone(),
            &turn,
            config.pricing,
        );
        let mut session = self.detached();
        if let Some(budget) = budget {
            session.harness.config_mut().budget = budget;
        }

        Run::new(
            ControlledTurn::new(move |control| async move {
                let (input, options) = turn?;
                let request = host_id
                    .map(|host_id| session.host_request(host_id, &input, &options))
                    .transpose()?;

                Ok(session
                    .send_observed(input, options, Some(control), request)
                    .await?)
            }),
            journal,
        )
    }

    /// Loads recorded status, complete output, and known writes without model
    /// or tool execution. This does not establish that pending effects stopped.
    ///
    /// # Errors
    /// Returns an error for invalid identifiers or unavailable/corrupt storage.
    pub async fn recover(&self, host_id: &str) -> Result<Option<HostTurnRecord>, SessionError> {
        crate::recovery::validate_identifier(host_id)?;
        self.database.load_request(&self.id, host_id).await
    }

    /// Copies this handle for a controlled turn that runs on its own task.
    fn detached(&self) -> Self {
        Self {
            checkpoint: self.checkpoint.clone(),
            compaction_backoff: Arc::clone(&self.compaction_backoff),
            database: Arc::clone(&self.database),
            harness: self.harness.clone(),
            history: SessionHistory::new(self.history.max_bytes),
            id: self.id.clone(),
            model_generation: self.model_generation,
            output: self.output.clone(),
            system_prompt: self.system_prompt.clone(),
        }
    }

    fn host_request(
        &self,
        id: String,
        input: &TurnInput,
        options: &TurnOptions,
    ) -> Result<HostRequest, SessionError> {
        let config = &self.harness.inner;
        let identity = config
            .execution_identity
            .as_ref()
            .ok_or(SessionError::ExecutionIdentityRequired)?;
        let metadata = config.model.metadata();
        let repository = config.repository.as_ref().map(|repository| {
            json!({
                "root": repository.root().as_os_str().as_encoded_bytes(),
                "git": repository.git_executable().as_os_str().as_encoded_bytes(),
            })
        });
        // Text-only input keeps the legacy string form so recorded text
        // retries stay recognizable after image support.
        let input_identity = if input.has_images() {
            let blocks: Vec<_> = input
                .blocks()
                .iter()
                .map(|block| match block {
                    InputBlock::Image(image) => json!({
                        "image": {
                            "media_type": image.media_type().as_str(),
                            "sha256": image.content_digest(),
                        },
                    }),
                    InputBlock::Text(text) => json!({ "text": text }),
                })
                .collect();

            json!({"version": 2, "blocks": blocks})
        } else {
            json!(input.joined_text())
        };
        // Removed settings keep their former defaults so requests recorded
        // before their removal stay recognizable.
        let mut configuration = json!({
            "version": 1,
            "input": input_identity,
            "options": {
                "schema": options.schema().map(OutputSchema::value),
                "permissions": options.tools().permissions(),
                "max_tool_calls": LEGACY_FINGERPRINT_MAX_TOOL_CALLS,
                "comparison": options.comparison_base().map(crate::ComparisonBase::identity),
            },
            "repository": repository,
            "system_prompt": self.system_prompt,
            "reasoning": config.model_reasoning_effort,
            "execution_identity": identity,
            "model": metadata.as_ref().map(|metadata| (metadata.provider(), metadata.model())),
            "max_history_bytes": self.history.max_bytes,
        });
        if let Some(registration) = &config.model_registration {
            let capabilities = registration.capabilities();
            configuration["model_registration"] = json!({
                "identity": registration.identity(),
                "native_continuation": false,
                "tool_calls": capabilities.tool_calls,
            });
            // Only image-bearing requests depend on this capability; adding
            // it to text requests would invalidate recorded text retries.
            if input.has_images() {
                configuration["model_registration"]["image_input"] =
                    json!(capabilities.image_input);
            }
        }
        if let Some(bash) = options.bash() {
            configuration["options"]["bash"] = bash.fingerprint();
        }
        // Later options join only when set, so earlier recorded requests
        // stay recognizable; built-ins in their advertised order likewise
        // stay out, identified by their permissions.
        if let Some(instructions) = options.instructions() {
            configuration["options"]["instructions"] = json!(instructions);
        }
        if !options.generation().is_default() {
            configuration["options"]["generation"] = json!(options.generation());
        }
        if let Some(tools) = options.tools().identity() {
            configuration["options"]["tools"] = tools;
        }

        HostRequest::from_configuration(id, configuration)
    }

    async fn send_observed(
        &mut self,
        input: TurnInput,
        options: TurnOptions,
        control: Option<TurnControl>,
        request: Option<HostRequest>,
    ) -> Result<TurnOutcome, SessionError> {
        let started_at = Instant::now();
        let mut turn = if request.is_none() {
            self.harness.inner.lifecycle.start_turn()
        } else {
            None
        };
        // The turn's state machine is large; keep it on the heap so every
        // caller's future stays small.
        let mut result = Box::pin(self.send_turn(
            input,
            &options,
            &mut turn,
            control.as_ref(),
            request.as_ref(),
        ))
        .await;
        if request.is_none()
            && let Ok(outcome) = &mut result
        {
            outcome.set_duration(started_at.elapsed());
        }
        if let Some(turn) = turn {
            match &result {
                Ok(_) => turn.completed(),
                Err(
                    error @ (SessionError::Turn(turn_error)
                    | SessionError::TurnPersistence {
                        turn: turn_error, ..
                    }),
                ) => {
                    turn.failed(turn_error.error_type(), error.kind());
                }
                Err(error) => turn.failed(TurnErrorType::Session, error.kind()),
            }
        }

        result
    }

    async fn send_turn(
        &mut self,
        input: TurnInput,
        options: &TurnOptions,
        turn: &mut Option<TurnLifecycle>,
        control: Option<&TurnControl>,
        request: Option<&HostRequest>,
    ) -> Result<TurnOutcome, SessionError> {
        // Recorded requests return before checks that only gate new
        // execution; the context budget is not part of their fingerprint.
        if let Some(request) = request
            && let Some(record) =
                reservation::recorded_request(self.database.as_ref(), &self.id, request).await?
        {
            return record.into_outcome();
        }
        self.harness.check_input_capability(&input)?;
        self.harness.check_output_capability(options)?;
        let available_history_weight = self
            .harness
            .admit_mandatory_content(None, self.system_prompt.as_deref(), &input, options)
            .map_err(SessionError::from)?;
        self.check_image_history_budget(&input)?;
        // A refused sandbox fails the turn before it is admitted.
        let bash = Harness::turn_bash(&self.harness.inner, options).await?;
        let effects = control.map_or_else(Effects::default, |control| control.effects.clone());
        let _effects = effects.retain();
        let acquisition = self.acquire_turn(&input, options, control, request, &effects);
        let acquired = tokio::select! {
            biased;
            () = cancelled(control) => return Err(TurnError::Cancelled.into()),
            result = acquisition => result?,
        };
        let AcquiredTurn {
            checkpoint,
            mut guard,
            projection,
            turns,
        } = match acquired {
            HostTurnAcquisition::Acquired(acquired) => acquired,
            HostTurnAcquisition::Recorded(record) => return record.into_outcome(),
        };
        self.checkpoint = checkpoint;
        if let Some(control) = control {
            control.record_turn_position(guard.owner().turn_position);
        }
        let host_request = request.is_some();
        if host_request {
            *turn = self.harness.inner.lifecycle.start_turn();
        }
        let turn_id = turn.as_ref().map(TurnLifecycle::id);
        self.history.replace(&turns, projection);
        guard
            .record_admitted_usage(TurnUsage::new(self.harness.inner.pricing))
            .await?;
        let enclosing = EnclosingTurn {
            control,
            lifecycle: turn_id,
            limits: options.limits(),
        };
        let prior_requests = self
            .start_admitted(&mut guard, enclosing, available_history_weight)
            .await?;
        let (request, retained_messages, history, replayed) =
            self.build_request(input, options, available_history_weight);
        let journal = guard.write_journal();
        let engine = Engine {
            bash,
            prior_requests: prior_requests.as_ref(),
            ..Harness::controlled_engine(&self.harness, options, control, effects, &self.id)
        };
        let result = tokio::select! {
            biased;
            () = cancelled(control) => return Err(TurnError::Cancelled.into()),
            error = guard.ownership_failure() => {
                guard.mark_interrupted();

                return Err(error);
            }
            result = engine.run(request, turn_id, Some(journal)) => result,
        };
        let FinishedTurn {
            history: sent_history,
            mut messages,
            mut outcome,
            ..
        } = match result {
            Ok(result) => result,
            Err(failure) => return Err(Self::fail_turn(&mut guard, control, turn, failure).await),
        };
        outcome.set_history(history);
        let turn = messages.split_off(retained_messages);
        // Earlier exchanges were appended as they finished; the final output
        // commits atomically with completion, with the projection the next
        // turn continues.
        let output = turn.last().map_or(&[][..], std::slice::from_ref);
        let projection = replayed.after_turn(&sent_history);
        let persistence = if host_request {
            guard.complete_request(output, &outcome, projection).await
        } else {
            guard.complete(output, projection).await
        };
        if let Err(error) = persistence {
            guard.mark_interrupted();
            if let Some(control) = control {
                control.record_report(outcome.report());
            }

            return Err(error);
        }

        Ok(outcome)
    }

    /// Records the failed turn's report on `control` and its lifecycle
    /// `turn`, settles the failure, and returns the error to report.
    async fn fail_turn(
        guard: &mut TurnGuard,
        control: Option<&TurnControl>,
        turn: &mut Option<TurnLifecycle>,
        failure: EngineFailure,
    ) -> SessionError {
        let EngineFailure {
            error,
            interrupted,
            report,
            ..
        } = failure;
        if let (Some(control), Some(report)) = (control, report.as_deref()) {
            control.record_report(report);
        }
        if let Some(turn) = turn.as_mut() {
            turn.set_failure_report(report);
        }

        guard.settle_failure(error, interrupted).await
    }

    /// Emits the admitted turn's [`RunEventKind::Started`] when its run
    /// streams events and runs any compaction its [`ContextPolicy`] makes
    /// due inside the `enclosing` turn, stopping when the turn is cancelled
    /// or loses its lease. Compaction requests stream their events as they
    /// complete, followed by [`RunEventKind::Compacted`]. The requests
    /// completed so far, also by a generation stopped mid-request or while
    /// publishing its checkpoint, are recorded on the turn's control and as
    /// its stored usage, so a run that stops before its first request still
    /// counts their usage. Returns them as the requests that lead the
    /// turn's own when compaction ran.
    async fn start_admitted(
        &mut self,
        guard: &mut TurnGuard,
        enclosing: EnclosingTurn<'_>,
        available_history_weight: u64,
    ) -> Result<Option<PriorRequests>, SessionError> {
        let turn_position = guard.owner().turn_position;
        let started = self.started_event(turn_position);
        let control = enclosing.control;
        let events = control.and_then(TurnControl::events);
        let started_at = tokio::time::Instant::now();
        let mut requests = CompactionRequests::default();
        let result = tokio::select! {
            biased;
            () = cancelled(control) => Err(TurnError::Cancelled.into()),
            error = guard.ownership_failure() => {
                guard.mark_interrupted();

                Err(error)
            }
            compaction = async {
                if let Some(events) = &events {
                    events.emit(started).await;
                }

                self.auto_compact(enclosing, turn_position, available_history_weight, &mut requests)
                    .await
            } => Ok(compaction),
        };
        // A generation stopped mid-request recorded its completed requests
        // on the control as it dropped, before they reached `requests`.
        if result.is_err()
            && let Some(report) = control.and_then(TurnControl::report)
        {
            requests
                .activities
                .extend_from_slice(report.model_requests());
        }
        let report = compaction_report(started_at.elapsed(), requests.activities);
        if !report.model_requests().is_empty() {
            if let Some(control) = control {
                control.record_report(&report);
            }
            let usage = TurnUsage {
                cost: Cost::of_report(&report, self.harness.inner.pricing),
                usage: Usage::from_report(&report),
            };
            // A store that refuses the usage, such as one whose lease another
            // owner took, keeps what it recorded before; the turn reports its
            // own failure, and the run's outcome still counts the usage.
            let _ = guard.write_journal().record_usage(&usage).await;
        }
        let outcome = match result {
            Ok(Ok(Some(outcome))) => outcome,
            Ok(Ok(None)) => return Ok(None),
            Ok(Err(SessionError::Turn(error))) => {
                return Err(guard.settle_failure(error, false).await);
            }
            Ok(Err(error)) | Err(error) => return Err(error),
        };
        if let Some(events) = &events {
            events
                .emit(RunEventKind::Compacted(CompactionReport { outcome }))
                .await;
        }

        Ok(Some(PriorRequests {
            activities: report.model_requests().to_vec(),
            lifecycle_requests: requests.lifecycle_requests,
            started_at,
        }))
    }

    /// Describes the admitted turn at `turn_position` for a streamed run.
    fn started_event(&self, turn_position: i64) -> RunEventKind {
        RunEventKind::Started {
            model: self.harness.inner.model_id.clone(),
            session: SessionId::new(self.id.clone()),
            turn: TurnIndex::from_position(turn_position),
        }
    }

    /// Projects the checkpoint summary and loaded uncovered history into one
    /// request under the effective context budget, keeping the count of
    /// retained messages that precede new output, the observable projection
    /// facts, and the replayed turns with the projection they follow.
    fn build_request(
        &self,
        input: TurnInput,
        options: &TurnOptions,
        available_history_weight: u64,
    ) -> (ModelRequest, usize, HistoryActivity, ReplayedHistory) {
        let estimator = self.harness.inner.context_estimator.as_ref();
        let loaded_turns = self.history.turns().len();
        let (checkpoint_message, remaining_weight) = self.checkpoint_room(available_history_weight);
        let (turns, projection) = context::project_history(
            self.history.turns(),
            self.history.projection,
            &HistoryLimit::weight(remaining_weight, estimator),
        );
        let evicted_turns = loaded_turns.saturating_sub(turns.len());
        let history =
            HistoryActivity::new(checkpoint_message.is_some(), evicted_turns, turns.len());
        let mut messages: Vec<ModelMessage> = self
            .system_prompt
            .iter()
            .map(|system_prompt| ModelMessage::System(system_prompt.clone()))
            .chain(checkpoint_message)
            .collect();
        // Turns another reasoning family produced replay their reasoning as
        // notes; stored turns stay native.
        let model = &self.harness.inner.model;
        // Only turns that carried instructions depend on whether the model
        // replays them.
        let instructed = turns.iter().any(|(_, turn)| {
            turn.messages
                .iter()
                .any(|message| matches!(message, ModelMessage::Instructions(_)))
        });
        let mut target = ReplayTarget::new(model.metadata().as_ref(), self.model_generation)
            .with_turn_instructions(instructed && model.replays_turn_instructions());
        // Only projected turns depend on how the model replays reasoning.
        if !turns.iter().all(|(_, turn)| target.replays_natively(turn)) {
            target = target.with_reasoning_text(model.replays_reasoning_text());
        }
        let mut history_turn_starts = Vec::with_capacity(turns.len());
        for (_, turn) in &turns {
            history_turn_starts.push(messages.len());
            messages.extend(session_model::project_turn(turn, &target).replay_for(&target));
        }
        let retained_messages = messages.len();
        let request = ModelRequest::with_history(messages, input, options.output().clone())
            .with_instructions(options.instructions())
            .with_generation(options.generation())
            .with_history_turn_starts(history_turn_starts)
            .with_cache_key(self.cache_key());

        (
            request,
            retained_messages,
            history,
            ReplayedHistory {
                projection,
                target,
                turns,
            },
        )
    }

    /// Returns the checkpoint message a turn replays within
    /// `available_history_weight`, with the weight it leaves for recent
    /// turns. The summary is admitted ahead of recent turns; when even it
    /// cannot fit, projection falls back to recent history alone.
    fn checkpoint_room(&self, available_history_weight: u64) -> (Option<ModelMessage>, u64) {
        let estimator = self.harness.inner.context_estimator.as_ref();
        let checkpoint_message = self
            .checkpoint
            .as_ref()
            .map(SessionCheckpoint::history_message);

        match checkpoint_message {
            Some(message) => {
                let weight = estimator.message_weight(&message);
                if weight <= available_history_weight {
                    (Some(message), available_history_weight - weight)
                } else {
                    (None, available_history_weight)
                }
            }
            None => (None, available_history_weight),
        }
    }

    /// Returns the prompt-cache key shared by every turn request of this
    /// session, stable across handles and resume; a fork's own ID gives it a
    /// key of its own. Hashing bounds its length
    /// and keeps the host-chosen session ID off the provider wire.
    fn cache_key(&self) -> String {
        let digest = Sha256::digest(self.id.as_bytes());

        format!("ag-session-{}", hex::encode(&digest[..16]))
    }

    /// Rejects image-bearing input the history budget would evict at once,
    /// together with every earlier turn, instead of losing context silently.
    /// Context-budget admission bounds request weight, not retained bytes.
    fn check_image_history_budget(&self, input: &TurnInput) -> Result<(), SessionError> {
        let input_bytes = input.retained_bytes();
        if input.has_images() && input_bytes > self.history.max_bytes {
            return Err(SessionError::ImageInputExceedsHistory {
                id: self.id.clone(),
                input_bytes,
                max_history_bytes: self.history.max_bytes,
            });
        }

        Ok(())
    }

    async fn acquire_turn(
        &self,
        input: &TurnInput,
        options: &TurnOptions,
        control: Option<&TurnControl>,
        request: Option<&HostRequest>,
        effects: &Effects,
    ) -> Result<HostTurnAcquisition, SessionError> {
        if let Some(request) = request {
            reservation::acquire_request(
                Arc::clone(&self.database),
                (self.id.clone(), self.model_generation),
                input.clone(),
                options.clone(),
                request.clone(),
                control.map(|control| control.settlement.clone()),
                effects.clone(),
            )
            .await
        } else {
            reservation::acquire(
                Arc::clone(&self.database),
                (self.id.clone(), self.model_generation),
                input.clone(),
                options.clone(),
                control.map(|control| control.settlement.clone()),
                effects.clone(),
            )
            .await
            .map(HostTurnAcquisition::Acquired)
        }
    }
}

/// Builder for one durable session.
///
/// Captures harness configuration immediately and can outlive the harness
/// or move into a spawned task before opening storage.
pub struct SessionBuilder {
    harness: Harness,
    id: String,
    output: OutputMode,
    system_prompt: Option<String>,
}

impl SessionBuilder {
    /// Adds a system prompt that is restored with the session.
    #[must_use]
    pub fn system_prompt(mut self, system_prompt: impl Into<String>) -> Self {
        self.system_prompt = Some(system_prompt.into());

        self
    }

    /// Creates the session in the configured store.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] when storage is not configured, the identifier
    /// already exists, or the store cannot create the session.
    pub async fn create(self) -> Result<Session, SessionError> {
        let database = self.harness.open_database().await?;
        let harness_config = &self.harness.inner;
        let system_prompt = harness_config
            .instructed_system_prompt(self.system_prompt)
            .await;
        let max_history_bytes =
            harness_config.session_history_bytes(system_prompt.as_deref(), &self.output);
        let config = NewSession::new(self.id, self.output)
            .with_optional_system_prompt(system_prompt)
            .with_registration_identity(
                harness_config
                    .model_registration
                    .as_ref()
                    .map(|registration| registration.identity().clone()),
            );
        database
            .create_session(&config, harness_config.model.metadata(), max_history_bytes)
            .await?;
        let history = SessionHistory::new(max_history_bytes);

        Ok(Session {
            checkpoint: None,
            compaction_backoff: Arc::default(),
            database,
            harness: self.harness,
            history,
            id: config.id().to_string(),
            model_generation: 0,
            output: config.output().clone(),
            system_prompt: config.system_prompt().map(str::to_string),
        })
    }
}

/// The admitted turn an automatic compaction runs inside.
#[derive(Clone, Copy)]
struct EnclosingTurn<'a> {
    /// Control of the turn's run, which keeps the report of a generation
    /// the run stops and streams the generation's request events.
    control: Option<&'a TurnControl>,
    /// The turn's lifecycle turn, which owns the generation's requests.
    lifecycle: Option<LifecycleId>,
    /// Limits that bound the generation: the turn's own until automatic
    /// compaction narrows them to its share.
    limits: RunLimits,
}

/// Model requests a compaction generation completed, whether or not it
/// succeeded.
#[derive(Default)]
struct CompactionRequests {
    activities: Vec<ModelRequestActivity>,
    /// Lifecycle model request indexes the generation took.
    lifecycle_requests: u64,
}

/// Returns a report of compaction `requests` that took `duration`, each
/// attributed as [`ModelRequestPurpose::Compaction`].
fn compaction_report(duration: Duration, requests: Vec<ModelRequestActivity>) -> TurnReport {
    let requests = requests
        .into_iter()
        .map(|activity| activity.with_purpose(ModelRequestPurpose::Compaction))
        .collect();

    TurnReport::new(duration, requests, Vec::new())
}

/// Finished history replayed by the next turn, with the projection it
/// follows. Every turn acquisition and session resume replaces it with the
/// turns and projection the store loads, so a live session and a resumed
/// one replay the same history.
pub(crate) struct SessionHistory {
    max_bytes: usize,
    projection: HistoryProjection,
    turns: Vec<(i64, HistoryTurn)>,
}

impl SessionHistory {
    pub(crate) fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            projection: HistoryProjection::default(),
            turns: Vec::new(),
        }
    }

    pub(crate) fn turns(&self) -> &[(i64, HistoryTurn)] {
        &self.turns
    }

    /// Replaces the history with loaded `turns`, oldest first with their
    /// positions, projected within the byte limit from `projection`, as the
    /// store loads them.
    fn replace(&mut self, turns: &[(i64, HistoryTurn)], projection: HistoryProjection) {
        (self.turns, self.projection) =
            context::project_history(turns, projection, &HistoryLimit::bytes(self.max_bytes));
    }
}

/// One durable turn being configured, created by [`Session::turn`].
///
/// Await it to run the turn, or call [`Self::start`] to run it with a
/// [`TurnControl`](crate::TurnControl).
#[must_use = "turns do not run until awaited or started"]
pub struct SessionTurn<'a> {
    host_id: Option<String>,
    input: TurnInput,
    options: Option<TurnOptions>,
    session: &'a mut Session,
}

impl<'a> SessionTurn<'a> {
    /// Runs the turn with exactly these options instead of the session
    /// defaults, without changing the defaults.
    ///
    /// Permission downgrades retain earlier tool results. Options are persisted
    /// before execution; completion is reported only after the resulting
    /// messages are committed.
    pub fn options(mut self, options: TurnOptions) -> Self {
        self.options = Some(options);

        self
    }

    /// Makes the turn idempotent under a host-assigned request ID.
    ///
    /// A retry with the same ID and effective request returns the recorded
    /// output and activity without running the model or tools; active or
    /// stopped retries fail with errors containing their recovery records, and
    /// a changed request under a used ID fails with a conflict. New attempts
    /// need new IDs. Requires [`Harness::execution_identity`] or a registered
    /// model; read results later with [`Session::recover`].
    pub fn host_id(mut self, host_id: impl Into<String>) -> Self {
        self.host_id = Some(host_id.into());

        self
    }

    /// Prepares the turn with a retained cancellation control.
    ///
    /// The returned future starts execution when polled, and dropping it
    /// requests cancellation. Its control observes settlement of persistence,
    /// writes, and commands even after the future is dropped. Cancellation may
    /// race a successful terminal commit; inspect stored history, or
    /// [`Session::recover`] a host ID, after settlement.
    ///
    /// # Errors
    ///
    /// The future returns the same errors as awaiting the turn, including
    /// [`TurnError::Cancelled`] when cancellation stops its waiter.
    pub fn start(self) -> ControlledTurn<'a, SessionError> {
        let (options, request) = self.prepare();
        let input = self.input;
        let mut session = self.session.detached();

        ControlledTurn::new(move |control| async move {
            session
                .send_observed(input, options, Some(control), request?)
                .await
        })
    }

    fn prepare(&self) -> (TurnOptions, Result<Option<HostRequest>, SessionError>) {
        let options = self.options.clone().unwrap_or_else(|| {
            self.session
                .harness
                .default_options(self.session.output.clone())
        });
        let request = self
            .host_id
            .clone()
            .map(|host_id| self.session.host_request(host_id, &self.input, &options))
            .transpose();

        (options, request)
    }
}

impl<'a> IntoFuture for SessionTurn<'a> {
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>;
    type Output = Result<TurnOutcome, SessionError>;

    fn into_future(self) -> Self::IntoFuture {
        let (options, request) = self.prepare();
        let Self { input, session, .. } = self;

        Box::pin(async move { session.send_observed(input, options, None, request?).await })
    }
}

/// One storage-free turn being configured, created by [`Harness::turn`].
///
/// Await it to run the turn, or call [`Self::start`] to run it with a
/// [`TurnControl`](crate::TurnControl).
#[must_use = "turns do not run until awaited or started"]
pub struct OneShotTurn<'a> {
    harness: &'a Harness,
    input: TurnInput,
    options: TurnOptions,
}

impl<'a> OneShotTurn<'a> {
    /// Prepares the turn with a retained cancellation control.
    ///
    /// Dropping the returned future requests cancellation. Observe
    /// settlement of writes and commands through the retained control; it
    /// does not wait for remote provider work.
    ///
    /// # Errors
    ///
    /// The future returns [`TurnError`], including [`TurnError::Cancelled`].
    pub fn start(self) -> ControlledTurn<'a, TurnError> {
        let harness = self.harness.clone();
        let Self { input, options, .. } = self;

        ControlledTurn::new(move |control| async move {
            tokio::select! {
                biased;
                () = control.cancelled() => Err(TurnError::Cancelled),
                result = harness.run_once_observed(input, options, control.effects.clone()) => result,
            }
        })
    }
}

impl<'a> IntoFuture for OneShotTurn<'a> {
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>;
    type Output = Result<TurnOutcome, TurnError>;

    fn into_future(self) -> Self::IntoFuture {
        let Self {
            harness,
            input,
            options,
        } = self;

        Box::pin(harness.run_once_observed(input, options, Effects::default()))
    }
}

/// Application-facing harness for one complete model turn.
///
/// A turn advertises the tools of its [`ToolSet`], executes validated calls,
/// returns tool results to the model, and finishes with locally validated
/// structured output.
/// Session builders and resumed sessions capture this configuration; later
/// reconfiguration affects only newly obtained handles.
///
/// A harness is a cheap, shareable handle: cloning it shares one immutable
/// configuration, one lazily opened SQLite pool, and one in-memory context
/// calibration, so a host can hand clones to many concurrent sessions and
/// turns across tasks. Prefer [`Harness::builder`] for construction; see
/// [`HarnessBuilder::build`] for what it checks up front.
#[derive(Clone)]
pub struct Harness {
    inner: Arc<HarnessConfig>,
}

impl Harness {
    /// Starts a model-first harness configuration, checked by
    /// [`HarnessBuilder::build`].
    ///
    /// This is the preferred construction path; [`Self::new`] and
    /// [`Self::from_registry`] remain available.
    pub fn builder() -> HarnessBuilder {
        HarnessBuilder {
            approval: None,
            approval_timeout: DEFAULT_APPROVAL_TIMEOUT,
            budget: None,
            catalog: None,
            context_budget: None,
            context_estimator: None,
            context_policy: ContextPolicy::Evict,
            context_summaries: ContextSummaryPolicy::Disabled,
            delegate_selector: None,
            execution_identity: None,
            file_system: None,
            instruction_files: None,
            lifecycle: LifecycleEmitter::default(),
            max_history_bytes: None,
            model: None,
            model_reasoning_effort: None,
            model_selector: None,
            registration_revision: None,
            repository: None,
            #[cfg(feature = "native-sandbox")]
            sandbox: Sandbox::default(),
            storage: None,
            summary_selector: None,
            tools: ToolSelection::default(),
        }
    }

    /// Creates a deny-by-default harness backed by the local filesystem.
    ///
    /// `context_budget` bounds every provider request of every turn; declare
    /// it from the model's context window. Prefer [`Self::builder`], which
    /// can derive the budget from the model's declared [`Model::profile`].
    pub fn new(model: impl Model + 'static, context_budget: ContextBudget) -> Self {
        Self::from_shared_model(Arc::new(model), context_budget)
    }

    /// Creates a harness using a registered model and its execution identity,
    /// weighing requests with the registered profile's estimator.
    ///
    /// Captures the registration immediately, so the harness and its sessions
    /// can outlive the registry. Capabilities are host declarations, not tool
    /// permissions. Durable sessions retain the key and revision and require
    /// the same registration on resume. This does not switch a stored model.
    /// A registration made with [`ModelRegistry::register_catalog_entry`]
    /// also prices runs and caps concurrent requests like
    /// [`HarnessBuilder::catalog`].
    ///
    /// # Errors
    /// Returns [`ModelRegistryError::UnknownKey`] for an unregistered key.
    pub fn from_registry(registry: &ModelRegistry, key: &str) -> Result<Self, ModelRegistryError> {
        let registration = registry.resolve(key)?.clone();

        Ok(Self::from_registration(registration))
    }

    /// Returns the captured registration, or `None` for a harness built
    /// without one.
    pub fn model_registration(&self) -> Option<&ModelRegistration> {
        self.inner.model_registration.as_ref()
    }

    /// Identifies all execution configuration not captured by explicit options.
    /// Required for host-ID submission, including injected models/filesystems.
    /// Hosts must revise it when their behavior or configuration changes.
    /// For registered models, this overrides the host execution assertion but
    /// retains the selected registration in request fingerprints.
    #[must_use]
    pub fn execution_identity(mut self, identity: ExecutionIdentity) -> Self {
        self.config_mut().execution_identity = Some(identity);

        self
    }

    /// Configures the SQLite database used by durable sessions.
    ///
    /// The first create or resume initializes one shared connection pool and
    /// runs migrations. Reconfiguring the path starts a new lazy pool for
    /// future handles; existing handles retain their shared database.
    #[cfg(feature = "sqlite")]
    #[must_use]
    pub fn database(mut self, path: impl Into<PathBuf>) -> Self {
        let config = self.config_mut();
        config.store = None;
        config.database = Arc::new(OnceCell::new());
        config.database_path = Some(path.into());

        self
    }

    /// Selects a host-provided session store, replacing SQLite configuration.
    ///
    /// Builders and sessions retain their selected store when this harness is
    /// reconfigured. `run_once` never accesses the store. Implementations must
    /// satisfy the atomic lifecycle contract of [`SessionStore`].
    #[must_use]
    pub fn store(mut self, store: Arc<dyn SessionStore>) -> Self {
        let config = self.config_mut();
        config.store = Some(store);
        #[cfg(feature = "sqlite")]
        {
            config.database = Arc::new(OnceCell::new());
            config.database_path = None;
        }

        self
    }

    /// Asks `handler` before every call to a tool that changes state, like
    /// [`HarnessBuilder::approval`], for a harness built another way, such
    /// as [`Self::from_registry`], replacing any earlier handler. It applies
    /// to turns started after this call, and the handler has
    /// [`Self::approval_timeout`] to decide each call.
    #[must_use]
    pub fn approval(mut self, handler: Arc<dyn ApprovalHandler>) -> Self {
        let config = self.config_mut();
        config.approval = Some(Approval::new(handler, config.approval_timeout));

        self
    }

    /// Sets how long the [`Self::approval`] handler may take to decide one
    /// call, like [`HarnessBuilder::approval_timeout`], five minutes unless
    /// the builder set another. It applies to the current handler and to
    /// one set later, for turns started after this call.
    #[must_use]
    pub fn approval_timeout(mut self, timeout: Duration) -> Self {
        let config = self.config_mut();
        config.approval_timeout = timeout;
        config.approval = config
            .approval
            .take()
            .map(|approval| approval.with_timeout(timeout));

        self
    }

    /// Chooses how `bash` commands of native configurations run, like
    /// [`HarnessBuilder::sandbox`], for a harness built another way, such as
    /// [`Self::from_registry`]. The choice applies to turns started after
    /// this call and starts with no confirmed availability.
    ///
    /// Requires the `native-sandbox` feature.
    #[cfg(feature = "native-sandbox")]
    #[must_use]
    pub fn sandbox(mut self, sandbox: Sandbox) -> Self {
        self.config_mut().sandbox = SandboxGate::new(sandbox);

        self
    }

    /// Chooses the cataloged model `summary` to write compaction checkpoints
    /// and in-turn round summaries, like
    /// [`HarnessBuilder::summary_model_selector`], for a harness built
    /// another way, such as [`Self::from_registry`]. A `summary` that is the
    /// harness's own cataloged model summarizes on it, as without this call.
    ///
    /// The summary model is sized, priced, and limited as
    /// [`HarnessBuilder::summary_model_selector`] describes, with this
    /// harness's explicit sizing; a later [`Self::context_estimator`] also
    /// sizes it. The choice applies to sessions created or resumed afterwards
    /// and leaves durable sessions' recorded registration unchanged, so they
    /// resume with or without it. [`Session::switch_model`] drops it, and
    /// [`Session::set_summary_model`] chooses one for the new model.
    ///
    /// # Errors
    /// Returns a [`HarnessError`] of kind [`crate::ErrorKind::Config`]
    /// wrapping [`HarnessBuildError::SummaryModelUnsupported`] when
    /// `summary` lacks structured output or rejects the summary schema; the
    /// harness then keeps its previous summary model.
    pub fn set_summary_model(&mut self, summary: &ModelHandle) -> Result<(), HarnessError> {
        let summary = self
            .inner
            .supported_summary_model(summary)
            .map_err(|id| HarnessBuildError::SummaryModelUnsupported { id })?;
        self.config_mut().summary_model = summary;

        Ok(())
    }

    /// Returns the catalog identifier of the model that writes compaction
    /// checkpoints and round summaries in place of the harness's model, or
    /// `None` when the harness's model writes them.
    pub fn summary_model(&self) -> Option<&ModelId> {
        self.inner.summary_model.as_ref().map(|summary| &summary.id)
    }

    /// Names the cataloged model `delegate` to answer the children of
    /// `delegate` calls ([`crate::Delegation`]), like
    /// [`HarnessBuilder::delegate_model_selector`], for a harness built
    /// another way, such as [`Self::from_registry`]. A `delegate` that is
    /// the harness's own cataloged model runs children on it, as without
    /// this call.
    ///
    /// The named model is sized, priced, and limited as
    /// [`HarnessBuilder::delegate_model_selector`] describes, with this
    /// harness's explicit sizing; a later [`Self::context_estimator`] also
    /// sizes it. The choice applies to sessions created or resumed
    /// afterwards and is never recorded, so durable sessions resume with or
    /// without it. [`Session::switch_model`] keeps it only while the new
    /// model's server answers it.
    ///
    /// # Errors
    /// Returns a [`HarnessError`] of kind [`crate::ErrorKind::Config`]
    /// wrapping [`HarnessBuildError::DelegateModelUnsupported`] when
    /// another server than the harness's model's answers `delegate`, it
    /// declares no tool calls or rejects the schema of a child's answer, or
    /// it has no cost under a priced harness model, as
    /// [`HarnessBuilder::delegate_model_selector`] describes; the harness
    /// then keeps its previous choice.
    pub fn set_delegate_model(&mut self, delegate: &ModelHandle) -> Result<(), HarnessError> {
        let delegate = self
            .inner
            .delegate_model_for(delegate)
            .map_err(|id| HarnessBuildError::DelegateModelUnsupported { id })?;
        let config = self.config_mut();
        config.delegate_model = delegate;
        // The host chose again, so an unreported drop no longer holds.
        config.delegate_dropped = Arc::default();

        Ok(())
    }

    /// Returns the catalog identifier of the model that answers the
    /// children of `delegate` calls in place of the harness's model, or
    /// `None` when the harness's model answers them.
    pub fn delegate_model(&self) -> Option<&ModelId> {
        self.inner
            .delegate_model
            .as_ref()
            .map(|delegate| &delegate.model.id)
    }

    /// Configures the validated repository root and Git executable used by
    /// tools.
    #[must_use]
    pub fn repository(mut self, repository: Repository) -> Self {
        self.config_mut().repository = Some(repository);

        self
    }

    /// Hands the model `files`' global instruction file and the
    /// [`Self::repository`]'s `AGENTS.md` files, as [`InstructionFiles`]
    /// describes. Without this, the harness reads none.
    #[must_use]
    pub fn instruction_files(mut self, files: InstructionFiles) -> Self {
        self.config_mut().instruction_files = Some(files);

        self
    }

    /// Offers exactly `tools` by default for `run_once`, `Session::send`,
    /// and runs. A [`RunRequest::tools`] or explicit [`TurnOptions`]
    /// replace the set; without one, the harness offers no tools.
    ///
    /// The defaults carry no [`crate::bash::BashConfig`], so a default set
    /// holding `bash`, such as [`ToolSet::builtins`], needs one on every run
    /// ([`RunRequest::bash`]) or turn ([`TurnOptions::with_bash`]).
    #[must_use]
    pub fn tools(mut self, tools: ToolSet) -> Self {
        self.config_mut().tools.tools = Some(tools);

        self
    }

    /// Replaces the local filesystem implementation.
    #[must_use]
    pub fn file_system(mut self, file_system: impl FileSystem + 'static) -> Self {
        self.config_mut().file_system = Arc::new(file_system);

        self
    }

    /// Sends metadata-only turn, model, and tool events to `observer`.
    ///
    /// This observer owns model events for requests made through the harness.
    /// [`HarnessBuilder::lifecycle_observer`] is the preferred spelling.
    #[must_use]
    pub fn with_lifecycle_observer(mut self, observer: impl LifecycleObserver + 'static) -> Self {
        self.config_mut().lifecycle = LifecycleEmitter::new(observer);

        self
    }

    /// Overrides the retained chat-history payload budget of new sessions.
    ///
    /// Without an override, a session of a harness whose context budget comes
    /// from the model's declared context window (built through
    /// [`Harness::builder`] from the model's [`ModelProfile`] or catalog
    /// handle without an explicit context budget, or through
    /// [`Harness::from_registry`]) keeps
    /// the history bytes that window leaves after the reserved output, the
    /// uncalibrated request margin, a tenth of the capacity for the current
    /// input, the fixed request cost, the system prompt, and the default
    /// policy's tool definitions, as the context estimator converts them,
    /// at most 256 KiB. Other sessions, including every session of a harness
    /// built with [`Harness::new`] or an explicit context budget, keep
    /// 256 KiB, as do sessions whose window leaves no room for history.
    /// Sessions store their budget and keep it on resume and across
    /// [`Session::switch_model`]; a revised window affects only sessions
    /// created afterwards.
    /// Complete oldest turns are evicted when the budget is exceeded, so
    /// native tool-call and tool-result messages are never split.
    #[must_use]
    pub fn max_history_bytes(mut self, max_history_bytes: NonZeroUsize) -> Self {
        self.config_mut().history_budget = HistoryBudget::Fixed(max_history_bytes.get());

        self
    }

    /// Sets the reasoning depth for model calls that do not specify one.
    #[must_use]
    pub fn model_reasoning_effort(mut self, reasoning_effort: ReasoningEffort) -> Self {
        self.config_mut().model_reasoning_effort = Some(reasoning_effort);

        self
    }

    /// Replaces the approximate content estimator used by context projection.
    ///
    /// Requests keep the most recent complete turns that fit the effective
    /// [`ContextBudget`], and mandatory content that cannot fit fails with
    /// [`TurnError::ContextBudgetExceeded`] before acquisition. Estimates are
    /// deterministic approximations, never exact provider token counts;
    /// provider-reported input tokens calibrate them in memory, and replacing
    /// the estimator discards that calibration. The estimator also sizes
    /// the requests of the summary model and of a model named for delegated
    /// children, like [`HarnessBuilder::context_estimator`].
    #[must_use]
    pub fn context_estimator(mut self, estimator: impl ContextEstimator + 'static) -> Self {
        let config = self.config_mut();
        let estimator: Arc<dyn ContextEstimator> = Arc::new(estimator);
        config.context_estimator = Arc::clone(&estimator);
        config.context_calibration = ContextCalibration::default();
        let delegate = config
            .delegate_model
            .as_mut()
            .map(|delegate| &mut delegate.model);
        for auxiliary in [config.summary_model.as_mut(), delegate]
            .into_iter()
            .flatten()
        {
            auxiliary.context_estimator = Arc::clone(&estimator);
            auxiliary.context_calibration = ContextCalibration::default();
        }
        config.sizing_overrides.context_estimator = Some(estimator);

        self
    }

    /// Selects whether turns may summarize their earlier tool rounds with an
    /// extra tool-free model request once a request outgrows the
    /// [`ContextBudget`]; disabled by default.
    ///
    /// Summaries replace rounds only in the turn's later requests and count
    /// toward any provider-call budget of the model, so hosts with a tight
    /// per-run call budget should leave them disabled. Sessions keep the
    /// policy of the harness that built them.
    #[must_use]
    pub fn context_summaries(mut self, policy: ContextSummaryPolicy) -> Self {
        self.config_mut().context_summaries = policy;

        self
    }

    /// Selects what durable sessions do once their replayed history
    /// outgrows the weight a turn's first request leaves for it:
    /// [`ContextPolicy::Evict`] by default, or
    /// [`ContextPolicy::AutoCompact`] to publish a compaction checkpoint on
    /// the summary model first, as [`Session::compact`] does.
    ///
    /// Compaction requests are priced at the summary model, reserve its
    /// estimate from the run's budget ledger, wait for its concurrency
    /// permit, and count toward the turn's [`RunLimits`] and usage; they may
    /// spend only the share [`ContextPolicy::AutoCompact`] describes. The
    /// failure backoff is stored with the session, so it holds across
    /// resumed handles. Sessions keep the policy of the harness that built
    /// them.
    #[must_use]
    pub fn context_policy(mut self, policy: ContextPolicy) -> Self {
        self.config_mut().context_policy = policy;

        self
    }

    /// Runs one turn with the harness defaults and no stored history.
    ///
    /// Plain strings are text input; use [`TurnInput`] for ordered text and
    /// images. Shorthand for `self.turn(input, defaults).await`, where the
    /// default tools come from [`Self::tools`].
    ///
    /// # Errors
    ///
    /// Returns [`TurnError`] when the model fails, requests a denied tool,
    /// exceeds the context budget, or a requested repository operation fails.
    pub async fn run_once(
        &self,
        input: impl Into<TurnInput>,
        output: impl Into<OutputMode>,
    ) -> Result<TurnOutcome, TurnError> {
        self.turn(input, self.default_options(output.into())).await
    }

    /// Starts one stateless run of `request`, the run-level counterpart of
    /// [`Self::run_once`]; await the returned [`Run`] for its
    /// [`crate::RunOutcome`].
    ///
    /// Unlike [`Session::run`], nothing is stored or replayed and no schema
    /// is inherited: the request must set [`RunRequest::output`], and unset
    /// tool options use the harness defaults. The run records its turn in a
    /// fresh in-memory session, never in the configured store, so its
    /// outcome lists the run's files and commands like a durable session's.
    pub fn run(&self, request: RunRequest) -> Run {
        let budget = request.ledger();
        let turn = request.into_turn(None, &self.inner.tools);
        let store: Arc<dyn SessionStore> = Arc::new(MemoryStore::new());
        let id = Self::turn_cache_key();
        let journal = RunJournal::new(Arc::clone(&store), id.clone(), &turn, self.inner.pricing);
        // Nothing replays the single turn, so no history budget applies.
        let mut harness = self
            .clone()
            .store(store)
            .max_history_bytes(NonZeroUsize::MAX);
        if let Some(budget) = budget {
            harness.config_mut().budget = budget;
        }
        harness.config_mut().ephemeral = true;

        Run::new(
            ControlledTurn::new(move |control| async move {
                let (input, options) = turn?;
                let mut session = harness
                    .session(id, options.output().clone())
                    .create()
                    .await?;

                Ok(session
                    .send_observed(input, options, Some(control), None)
                    .await?)
            }),
            journal,
        )
    }

    /// Configures one turn with exactly `options` and no stored history.
    ///
    /// Options replace the harness schema and tool defaults; options without
    /// a tool set offer no tools. This never opens a store. Await the result to
    /// run it, or call [`OneShotTurn::start`] to keep a cancellation control.
    pub fn turn(&self, input: impl Into<TurnInput>, options: TurnOptions) -> OneShotTurn<'_> {
        OneShotTurn {
            harness: self,
            input: input.into(),
            options,
        }
    }

    /// Builds a durable session with `output`, usually a JSON
    /// [`OutputSchema`], as its default output mode.
    ///
    /// Explicit turn options and run requests may select a different mode
    /// without changing the stored default. Captures current configuration
    /// without opening the database.
    pub fn session(&self, id: impl Into<String>, output: impl Into<OutputMode>) -> SessionBuilder {
        SessionBuilder {
            harness: self.clone(),
            id: id.into(),
            output: output.into(),
            system_prompt: None,
        }
    }

    /// Resumes a durable session and restores its bounded finished history.
    ///
    /// Captures current harness defaults while retaining the stored output
    /// mode, system prompt, and history budget.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] when storage is not configured, the session is
    /// missing, its model or registration differs, or the store cannot load it.
    pub async fn resume(&self, id: &str) -> Result<Session, SessionError> {
        let database = self.open_database().await?;
        let loaded = database.load_session(id).await?;
        self.validate_session_model(id, &loaded)?;
        let mut history = SessionHistory::new(loaded.max_history_bytes);
        history.replace(&loaded.turns, loaded.projection);

        Ok(Session {
            checkpoint: loaded.checkpoint,
            compaction_backoff: Arc::new(Mutex::new(loaded.compaction_backoff)),
            database,
            harness: self.clone(),
            history,
            id: id.to_string(),
            model_generation: loaded.model_generation,
            output: loaded.output,
            system_prompt: loaded.system_prompt,
        })
    }

    /// Creates session `new` from session `from`'s settled turns through
    /// index `at`, and resumes it.
    ///
    /// The fork keeps the source's output mode, system prompt, history
    /// budget, and model selection, and gets the prompt-cache key of its own
    /// identifier, so the two sessions never share a provider cache slot. It
    /// keeps the source's compaction checkpoint only when that covers no turn
    /// after `at`, and replays its history from the start of its budget. The
    /// source is left unchanged, so both sessions continue independently.
    ///
    /// Host request records of the copied turns are carried over: retrying
    /// a host request ID the source used through `at` on the fork returns
    /// its recorded outcome rather than starting a turn.
    ///
    /// The fork is created first and then resumed with this harness's
    /// model, which validates the model selection it copied. When that
    /// resume fails, for example on a source recorded with another model,
    /// `new` is already stored: resume it with a matching harness rather
    /// than forking to it again, which would fail as a conflict.
    ///
    /// # Errors
    ///
    /// Returns an [`crate::ErrorKind::NotFound`] failure when `from` or its
    /// settled turn `at` does not exist, an [`crate::ErrorKind::Conflict`]
    /// failure when `new` exists, an [`crate::ErrorKind::Config`] failure
    /// for a blank `new` identifier, storage that is not configured, or a
    /// fork recorded with another model, and an
    /// [`crate::ErrorKind::Store`] failure when the store fails or does not
    /// support forking.
    pub async fn fork(
        &self,
        from: &SessionId,
        at: TurnIndex,
        new: SessionId,
    ) -> Result<Session, HarnessError> {
        if new.as_str().trim().is_empty() {
            return Err(HarnessError::config(SessionError::InvalidData {
                reason: "session identifier must not be empty".to_string(),
            }));
        }
        let database = self.open_database().await?;
        let through = i64::try_from(at.get()).map_err(|_| SessionError::TurnNotFound {
            id: from.as_str().to_string(),
            turn: at.get(),
        })?;
        database
            .fork_session(from.as_str(), through, new.as_str())
            .await?;

        Ok(self.resume(new.as_str()).await?)
    }

    fn from_shared_model(model: Arc<dyn Model>, context_budget: ContextBudget) -> Self {
        Self::from_config(HarnessConfig::new(model, context_budget))
    }

    fn from_registration(registration: ModelRegistration) -> Self {
        Self::from_config(HarnessConfig::registered(registration))
    }

    fn from_config(config: HarnessConfig) -> Self {
        Self {
            inner: Arc::new(config),
        }
    }

    /// Returns this handle's configuration for reconfiguration, copying it
    /// first when other handles share it so they keep their configuration.
    fn config_mut(&mut self) -> &mut HarnessConfig {
        Arc::make_mut(&mut self.inner)
    }

    async fn run_once_observed(
        &self,
        input: TurnInput,
        options: TurnOptions,
        effects: Effects,
    ) -> Result<TurnOutcome, TurnError> {
        self.check_input_capability(&input)?;
        self.check_output_capability(&options)?;
        let system_prompt = self.inner.instructed_system_prompt(None).await;
        self.admit_mandatory_content(None, system_prompt.as_deref(), &input, &options)?;
        let bash = Self::turn_bash(&self.inner, &options).await?;
        let _effects = effects.retain();
        let history = system_prompt
            .map(ModelMessage::System)
            .into_iter()
            .collect();
        let request = ModelRequest::with_history(history, input, options.output().clone())
            .with_instructions(options.instructions())
            .with_generation(options.generation())
            .with_cache_key(Self::turn_cache_key());
        let turn = self.inner.lifecycle.start_turn();
        let turn_id = turn.as_ref().map(TurnLifecycle::id);
        let mut engine = self.engine(&options);
        engine.bash = bash;
        engine.effects = effects;
        let result = engine.run(request, turn_id, None).await;

        Self::finish_turn(turn, result)
    }

    /// Returns the `bash` configuration a turn with `options` runs its
    /// commands with under `config`: a native one it offers with a
    /// repository goes through the harness's [`Sandbox`] choice, which may
    /// run it unsandboxed and report why, or refuse the turn.
    ///
    /// # Errors
    /// Returns [`TurnError::SandboxUnavailable`] when the sandbox is
    /// unavailable and the harness refuses to run without it.
    #[cfg(feature = "native-sandbox")]
    async fn turn_bash(
        config: &HarnessConfig,
        options: &TurnOptions,
    ) -> Result<TurnBash, TurnError> {
        let configuration = options.bash();
        let native = configuration.zip(
            config
                .repository
                .as_ref()
                .filter(|_| options.tools().permissions().allows(Builtin::Bash)),
        );
        let Some((configuration, repository)) = native else {
            return Ok(TurnBash {
                configuration: configuration.cloned(),
                warning: None,
            });
        };
        let (configuration, warning) = config
            .sandbox
            .resolve(configuration, repository.root())
            .await?;

        Ok(TurnBash {
            configuration: Some(configuration),
            warning,
        })
    }

    /// Returns the `bash` configuration a turn with `options` runs its
    /// commands with; without the native sandbox every configuration names
    /// its own executor, whatever the harness configuration.
    #[cfg(not(feature = "native-sandbox"))]
    fn turn_bash(
        _config: &HarnessConfig,
        options: &TurnOptions,
    ) -> Ready<Result<TurnBash, TurnError>> {
        ready(Ok(TurnBash {
            configuration: options.bash().cloned(),
            warning: None,
        }))
    }

    /// Returns a fresh prompt-cache key for one stateless turn, so its tool
    /// loop routes together without pinning unrelated turns to one backend.
    fn turn_cache_key() -> String {
        static NEXT_TURN: AtomicU64 = AtomicU64::new(0);
        let turn = NEXT_TURN.fetch_add(1, Ordering::Relaxed);

        format!("ag-turn-{:016x}", RandomState::new().hash_one(turn))
    }

    /// Admits mandatory content against the context budget scaled by the
    /// provider-reported calibration shared with this harness's sessions,
    /// and returns the calibrated weight left for history.
    ///
    /// With a `summary_model`, admits against its budget, calibration, and
    /// estimator instead of the session model's.
    fn admit_mandatory_content(
        &self,
        summary_model: Option<&AuxiliaryModel>,
        system_prompt: Option<&str>,
        input: &TurnInput,
        options: &TurnOptions,
    ) -> Result<u64, TurnError> {
        let config = &self.inner;
        let (context_budget, context_calibration, context_estimator) = match summary_model {
            Some(summary) => (
                summary.context_budget,
                &summary.context_calibration,
                &summary.context_estimator,
            ),
            None => (
                config.context_budget,
                &config.context_calibration,
                &config.context_estimator,
            ),
        };
        let (budget, calibration) = context_calibration.effective_budget(context_budget);

        context::admit_mandatory_content(
            context_estimator.as_ref(),
            budget,
            system_prompt,
            input,
            options,
        )
        .map_err(|error| ContextCalibration::declared_failure(context_budget, calibration, error))
    }

    /// Runs one bounded, tool-free summarization turn for checkpoint
    /// generation, owned by the caller's lifecycle like an ephemeral turn.
    /// A `summary_model` answers it in place of the session model: sized
    /// by and calibrating its own estimates at its own reasoning depth,
    /// metered by its own concurrency cap, and priced at its prices, as the
    /// turn's only model. Its requests reserve from the harness's budget
    /// ledger, which a run's own ledger replaces. Inside an `enclosing`
    /// turn, the generation runs under that turn's lifecycle turn instead
    /// of its own, streams each completed request's event on that turn's
    /// run, and records its report on that turn's control if it is
    /// stopped. Appends the model requests the turn completed to
    /// `requests`, whether or not it succeeded.
    async fn run_compaction(
        &self,
        summary_model: Option<&AuxiliaryModel>,
        input: TurnInput,
        options: &TurnOptions,
        enclosing: Option<EnclosingTurn<'_>>,
        requests: &mut CompactionRequests,
    ) -> Result<TurnOutcome, TurnError> {
        let request = ModelRequest::with_history(
            vec![ModelMessage::System(
                compaction::GENERATION_INSTRUCTIONS.to_string(),
            )],
            input,
            options.output().clone(),
        );
        let (turn, turn_id, control) = if let Some(enclosing) = enclosing {
            (None, enclosing.lifecycle, enclosing.control)
        } else {
            let turn = self.inner.lifecycle.start_turn();
            let turn_id = turn.as_ref().map(TurnLifecycle::id);

            (turn, turn_id, None)
        };
        let generation = Engine {
            control,
            delegate_warning: None,
            events: control.and_then(TurnControl::events),
            summary_model: None,
            ..self.engine(options)
        };
        let engine = match summary_model {
            Some(summary) => summary.answering(generation),
            None => generation,
        };
        let result = engine.run(request, turn_id, None).await;
        let (completed, next_request_index) = match &result {
            Ok(finished) => (
                finished.outcome.report().model_requests(),
                finished.next_request_index,
            ),
            Err(failure) => (
                failure
                    .report
                    .as_deref()
                    .map_or(&[][..], TurnReport::model_requests),
                failure.next_request_index,
            ),
        };
        requests.activities.extend_from_slice(completed);
        requests.lifecycle_requests = next_request_index;

        Self::finish_turn(turn, result)
    }

    /// Reports a standalone turn's end to its lifecycle, with what a failed
    /// turn did before failing, and returns its outcome.
    fn finish_turn(
        turn: Option<TurnLifecycle>,
        result: Result<FinishedTurn, EngineFailure>,
    ) -> Result<TurnOutcome, TurnError> {
        match result {
            Ok(FinishedTurn { outcome, .. }) => {
                if let Some(turn) = turn {
                    turn.completed();
                }

                Ok(outcome)
            }
            Err(EngineFailure { error, report, .. }) => {
                if let Some(mut turn) = turn {
                    turn.set_failure_report(report);
                    turn.failed(error.error_type(), error.kind());
                }

                Err(error)
            }
        }
    }

    /// Returns the host store, else the configured SQLite database, opened
    /// once and shared by clones.
    #[cfg(feature = "sqlite")]
    async fn open_database(&self) -> Result<Arc<dyn SessionStore>, SessionError> {
        let config = &self.inner;
        if let Some(store) = &config.store {
            return Ok(Arc::clone(store));
        }
        let path = config
            .database_path
            .as_deref()
            .ok_or(SessionError::StorageRequired)?;

        config
            .database
            .get_or_try_init(|| Database::open(path))
            .await
            .map(|database| Arc::new(database.clone()) as Arc<dyn SessionStore>)
    }

    /// Returns the host store; without the `sqlite` feature it is the only
    /// durable storage.
    #[cfg(not(feature = "sqlite"))]
    fn open_database(&self) -> Ready<Result<Arc<dyn SessionStore>, SessionError>> {
        ready(
            self.inner
                .store
                .clone()
                .ok_or(SessionError::StorageRequired),
        )
    }

    fn validate_session_model(&self, id: &str, loaded: &LoadedSession) -> Result<(), SessionError> {
        if loaded.registration_identity.as_ref()
            != self
                .inner
                .model_registration
                .as_ref()
                .map(ModelRegistration::identity)
        {
            return Err(SessionError::RegistrationMismatch {
                id: id.to_string(),
                stored: loaded.registration_identity.clone(),
            });
        }
        let (Some(stored_provider), Some(stored_model)) = (&loaded.provider, &loaded.model) else {
            if loaded.provider.is_none() && loaded.model.is_none() {
                return Ok(());
            }

            return Err(SessionError::InvalidData {
                reason: format!("session `{id}` has incomplete model identity"),
            });
        };
        let metadata = self.inner.model.metadata();
        let (actual_provider, actual_model) = metadata.as_ref().map_or(
            ("unavailable".to_string(), "unavailable".to_string()),
            |metadata| {
                (
                    metadata.provider().to_string(),
                    metadata.model().to_string(),
                )
            },
        );
        if actual_provider != *stored_provider || actual_model != *stored_model {
            return Err(SessionError::ModelMismatch {
                actual_model,
                actual_provider,
                id: id.to_string(),
                stored_model: stored_model.clone(),
                stored_provider: stored_provider.clone(),
            });
        }

        Ok(())
    }

    fn check_input_capability(&self, input: &TurnInput) -> Result<(), TurnError> {
        self.inner.model.validate_input(input)?;
        if input.has_images()
            && let Some(registration) = &self.inner.model_registration
            && !registration.capabilities().image_input
        {
            return Err(TurnError::Model(ModelError::UnsupportedImageInput {
                reason: "registered model does not declare image input support".to_string(),
            }));
        }

        Ok(())
    }

    /// Rejects a turn before execution when the model cannot answer in its
    /// output mode or apply its generation settings.
    fn check_output_capability(&self, options: &TurnOptions) -> Result<(), TurnError> {
        let model = self.inner.model.as_ref();
        options.output().require_text_support_if_text(model)?;
        let generation = options.generation();
        if !generation.is_default() {
            model.validate_generation(&generation)?;
        }

        Ok(())
    }

    fn default_options(&self, output: OutputMode) -> TurnOptions {
        TurnOptions::from_output(output).with_tools(self.inner.tools.resolve())
    }

    /// Returns an engine for a durable turn of session `session` that
    /// reports to `control`, and streams events when its run does.
    fn controlled_engine<'a>(
        &'a self,
        options: &'a TurnOptions,
        control: Option<&'a TurnControl>,
        effects: Effects,
        session: &str,
    ) -> Engine<'a> {
        Engine {
            control,
            effects,
            events: control.and_then(TurnControl::events),
            session: (!self.inner.ephemeral).then(|| SessionId::new(session.to_string())),
            ..self.engine(options)
        }
    }

    fn engine<'a>(&'a self, options: &'a TurnOptions) -> Engine<'a> {
        let config = &self.inner;

        Engine {
            approval: config.approval.as_ref(),
            bash: TurnBash {
                configuration: options.bash().cloned(),
                warning: None,
            },
            budget: config.budget.as_ref(),
            concurrency: config.concurrency.as_deref(),
            context_budget: config.context_budget,
            context_calibration: &config.context_calibration,
            context_estimator: &config.context_estimator,
            context_summaries: config.context_summaries,
            context_window: config.context_window,
            control: None,
            delegate: None,
            delegate_model: config
                .delegate_model
                .as_ref()
                .map(|delegate| &delegate.model),
            delegate_warning: Some(&config.delegate_dropped),
            effects: Effects::default(),
            events: None,
            file_system: &config.file_system,
            instruction_files: config.instruction_files.is_some(),
            lifecycle: &config.lifecycle,
            max_output: config.max_output,
            model: &config.model,
            model_id: config.model_id.as_ref(),
            model_reasoning_effort: config.model_reasoning_effort,
            options,
            pricing: config.pricing,
            prior_requests: None,
            repository: config.repository.as_ref(),
            session: None,
            summary_model: config.summary_model.as_ref(),
        }
    }
}

/// Model-first configuration of a [`Harness`].
///
/// Start with [`Harness::builder`], select a model with [`Self::model`], and
/// finish with [`Self::build`]. Each setter replaces its earlier value; unset
/// options keep the [`Harness::new`] defaults: deny-by-default tools, the
/// local filesystem, and no store. Models registered in a
/// [`ModelRegistry`] use [`Harness::from_registry`]. Instead of a model, a
/// host may give a [`ModelCatalog`] and a [`ModelSelector`], and with
/// [`Self::registration_revision`] record the selected entry's registration
/// so durable sessions also resume on registered harnesses.
#[must_use = "a builder does nothing until built"]
pub struct HarnessBuilder {
    approval: Option<Arc<dyn ApprovalHandler>>,
    approval_timeout: Duration,
    budget: Option<Arc<dyn BudgetLedger>>,
    catalog: Option<Arc<ModelCatalog>>,
    context_budget: Option<ContextBudget>,
    context_estimator: Option<Arc<dyn ContextEstimator>>,
    context_policy: ContextPolicy,
    context_summaries: ContextSummaryPolicy,
    delegate_selector: Option<ModelSelector>,
    execution_identity: Option<ExecutionIdentity>,
    file_system: Option<Arc<dyn FileSystem>>,
    instruction_files: Option<InstructionFiles>,
    lifecycle: LifecycleEmitter,
    max_history_bytes: Option<NonZeroUsize>,
    model: Option<Arc<dyn Model>>,
    model_reasoning_effort: Option<ReasoningEffort>,
    model_selector: Option<ModelSelector>,
    registration_revision: Option<String>,
    repository: Option<Repository>,
    #[cfg(feature = "native-sandbox")]
    sandbox: Sandbox,
    storage: Option<StorageSource>,
    summary_selector: Option<ModelSelector>,
    tools: ToolSelection,
}

impl HarnessBuilder {
    /// Selects the model every turn uses, taking precedence over a
    /// [`Self::catalog`]. Setting both this and [`Self::model_selector`]
    /// fails the build.
    ///
    /// Without [`Self::context_budget`], the request budget and estimator
    /// come from the model's declared [`Model::profile`].
    pub fn model(mut self, model: Arc<dyn Model>) -> Self {
        self.model = Some(model);

        self
    }

    /// Selects the model from `catalog` when no [`Self::model`] is set,
    /// through [`Self::model_selector`] or else [`Role::SMART`].
    ///
    /// Without [`Self::context_budget`], the request budget and estimator
    /// come from the resolved [`crate::catalog::ModelHandle::profile`].
    ///
    /// Runs report a [`crate::Cost`] priced with the resolved entry's
    /// [`crate::catalog::Pricing`], which a host replaces with
    /// [`crate::catalog::CatalogBuilder::pricing`] or declares for its own
    /// models with [`crate::catalog::ModelSpec::with_pricing`]. A model set
    /// with [`Self::model`] has no prices and reports no cost.
    ///
    /// The resolved entry's [`crate::catalog::ModelSpec::max_concurrency`]
    /// bounds the model requests in flight at once across every session
    /// and run of every harness built from `catalog`; it limits requests,
    /// not runs, so a run waits for a permit before each request and holds
    /// none between them. A model set with [`Self::model`] has no cap.
    ///
    /// The catalog also selects the summary model; see
    /// [`Self::summary_model_selector`].
    pub fn catalog(mut self, catalog: Arc<ModelCatalog>) -> Self {
        self.catalog = Some(catalog);

        self
    }

    /// Draws every model request of every run, turn, and session of the
    /// harness from `ledger`; the default, [`Unlimited`], never refuses.
    /// Hand one [`crate::budget::SharedBudget`] to several harnesses to cap
    /// their total spend.
    ///
    /// [`RunRequest::budget`] replaces `ledger` for one run: that run never
    /// consults it, so it is a ceiling only for runs without their own
    /// ledger. To stack caps, give the run a ledger that reserves from both.
    pub fn budget(mut self, ledger: Arc<dyn BudgetLedger>) -> Self {
        self.budget = Some(ledger);

        self
    }

    /// Asks `handler` before every call to a tool whose
    /// [`crate::tool::ToolEffects`] are not
    /// [`crate::tool::ToolEffects::ReadOnly`], in every run, turn, and
    /// session of the harness; read-only calls never ask. Without a
    /// handler, every tool the turn's [`ToolSet`] holds runs unasked, and
    /// a tool it does not hold is unavailable.
    ///
    /// The handler has [`Self::approval_timeout`] to decide each call.
    pub fn approval(mut self, handler: Arc<dyn ApprovalHandler>) -> Self {
        self.approval = Some(handler);

        self
    }

    /// Sets how long the [`Self::approval`] handler may take to decide one
    /// call, five minutes by default. A handler that has not decided by
    /// then fails the run with [`crate::ErrorKind::ApprovalTimeout`], which
    /// ends the turn and releases its session for the next one. A run's
    /// wall-time limit also bounds the wait. A zero timeout accepts only a
    /// decision the handler returns without waiting; without a handler, the
    /// timeout has no effect.
    pub fn approval_timeout(mut self, timeout: Duration) -> Self {
        self.approval_timeout = timeout;

        self
    }

    /// Chooses which [`Self::catalog`] model every turn uses. Building
    /// fails without a catalog or together with an explicit [`Self::model`].
    pub fn model_selector(mut self, selector: impl Into<ModelSelector>) -> Self {
        self.model_selector = Some(selector.into());

        self
    }

    /// Records the [`Self::catalog`] entry the harness selects as a model
    /// registration under its [`ModelId`] and the host's `revision`, the
    /// same registration [`ModelRegistry::register_catalog_entry`] makes.
    ///
    /// Durable sessions then retain the registration's key and revision, so
    /// they resume on any harness whose registration has the same ones,
    /// whether built this way, by [`Harness::from_registry`], or from a
    /// manual registration. Without a revision, a harness built from a
    /// catalog records no registration, and its sessions resume only on
    /// harnesses that record none. The execution identity defaults to the
    /// registration's, as with [`Harness::from_registry`]; an explicit
    /// [`Self::execution_identity`] replaces it. Revise `revision` as
    /// [`ModelRegistry::register`] describes.
    ///
    /// Building fails with [`HarnessBuildError::RegistrationRequiresCatalog`]
    /// when the model is not selected from a catalog, including when an
    /// explicit [`Self::model`] replaces the catalog, and with
    /// [`HarnessBuildError::Registration`] when the entry declares no
    /// context profile or its identifier and `revision` do not form an
    /// [`ExecutionIdentity`].
    pub fn registration_revision(mut self, revision: impl Into<String>) -> Self {
        self.registration_revision = Some(revision.into());

        self
    }

    /// Chooses which [`Self::catalog`] model writes compaction checkpoints
    /// and in-turn round summaries.
    ///
    /// Summaries go to the resolved model unless it is the session's own
    /// model. Building fails when the catalog cannot resolve `selector`,
    /// when the resolved model lacks structured output or rejects the
    /// summary schema ([`HarnessBuildError::SummaryModelUnsupported`]),
    /// without a catalog, or together with an explicit [`Self::model`].
    ///
    /// Without this selector, a harness whose model came from the catalog
    /// summarizes on the first [`Role::CHEAP`] candidate that has structured
    /// output, accepts the summary schema, has prices when the session
    /// model has them, and is served by the session model's provider, so
    /// session content stays with that provider; otherwise summaries stay
    /// on the session's model. Host-implemented models count as one
    /// provider only when both report [`crate::model::ModelMetadata`] with
    /// the same provider name, so host catalogs that summarize on another
    /// model without such metadata need this selector.
    ///
    /// The summary model sizes its requests with an explicit
    /// [`Self::context_estimator`], else with its declared profile's
    /// estimator, else with the session's, and with the smaller of an
    /// explicit [`Self::context_budget`] and its declared profile's budget,
    /// else whichever is set, else the session's budget; it calibrates its
    /// own estimates and asks for low reasoning effort when its
    /// specification declares reasoning, and none otherwise. An in-turn
    /// summary request that does not fit its budget goes to the session's
    /// model instead.
    ///
    /// Each request the summary model answers is priced at its own
    /// [`crate::catalog::Pricing`] and summed into the run's cost, reserves
    /// the summary model's own estimate from the run's budget ledger, waits
    /// for a permit of the summary model's own
    /// [`crate::catalog::ModelSpec::max_concurrency`], and counts toward
    /// the turn's run limits like any other model request. A run's cost is
    /// `None` once any of its requests went to an unpriced model, so a
    /// selected summary model without prices leaves every run that
    /// summarizes on it unpriced, even when the session model has prices.
    pub fn summary_model_selector(mut self, selector: impl Into<ModelSelector>) -> Self {
        self.summary_selector = Some(selector.into());

        self
    }

    /// Names the [`Self::catalog`] model that answers the children of
    /// `delegate` calls ([`crate::Delegation`]) in place of the session's
    /// model, such as a smaller model for read-heavy questions. Without
    /// this selector children run on the session's model; the harness
    /// never picks another by itself.
    ///
    /// Children go to the resolved model unless it is the session's own
    /// model. Building fails when the catalog cannot resolve `selector`,
    /// without a catalog, together with an explicit [`Self::model`], or
    /// with [`HarnessBuildError::DelegateModelUnsupported`] when the
    /// resolved model cannot run a child: another server than the session
    /// model's answers it, so a child never sends what it reads where the
    /// session does not; it does not declare
    /// [`crate::catalog::Capabilities::tool_calls`], which `read` needs; or
    /// it rejects the schema of a child's answer. Native structured output
    /// is not required: a child answers in its model's own
    /// structured-output mode and the harness validates the answer, as for
    /// any turn.
    ///
    /// The same server answers both models when they report the same
    /// provider name in their [`crate::model::ModelMetadata`] and, for a
    /// session model selected from the catalog, their entries name the same
    /// built-in provider. For every provider, both models must also report
    /// the same [`Model::endpoint`]: the same provider and endpoint, since
    /// one provider can be configured on several base URLs, such as a
    /// gateway beside the direct API. A model that reports no metadata is
    /// refused, and so is one that reports no endpoint when it is
    /// host-implemented or OpenAI-compatible, a name unrelated servers
    /// share; built-in clients always report theirs. This is stricter than the
    /// default summary model's test, which compares providers only.
    ///
    /// The named model sizes its requests like the summary model (see
    /// [`Self::summary_model_selector`]) and calibrates estimates of its
    /// own, shared by its children and never by the session's model. Its
    /// children take none of the session's settings for its own model: no
    /// [`Self::model_reasoning_effort`], so the provider's default depth
    /// applies, and no generation parameters of the delegating turn, so
    /// the model's cataloged maximum output bounds each response.
    ///
    /// Each request of such a child is priced at the named model's
    /// [`crate::catalog::Pricing`], reserves that model's estimate from the
    /// run's budget ledger, waits for a permit of its own
    /// [`crate::catalog::ModelSpec::max_concurrency`], and is reported with
    /// the delegating turn under the named model's identifier, counting
    /// toward that turn's run limits as before. A child's request to a
    /// named model without prices has no cost unless its endpoint reports
    /// one ([`crate::Cost`]), and a turn's total needs a cost for every
    /// request. So a named model without prices is refused, with
    /// [`HarnessBuildError::DelegateModelUnsupported`], when the session's
    /// model has prices, unless it declares [`Model::reports_cost`]: its
    /// requests would otherwise spend nothing against a cost cap.
    pub fn delegate_model_selector(mut self, selector: impl Into<ModelSelector>) -> Self {
        self.delegate_selector = Some(selector.into());

        self
    }

    /// Bounds every provider request with `context_budget`, overriding the
    /// budget the model's profile declares.
    pub fn context_budget(mut self, context_budget: ContextBudget) -> Self {
        self.context_budget = Some(context_budget);

        self
    }

    /// Stores durable sessions in the SQLite database at `path`, like
    /// [`Harness::database`]. Replaces an earlier [`Self::store`].
    ///
    /// Clones of the built harness share one lazily opened connection pool.
    #[cfg(feature = "sqlite")]
    pub fn sqlite(mut self, path: impl Into<PathBuf>) -> Self {
        self.storage = Some(StorageSource::Sqlite(path.into()));

        self
    }

    /// Stores durable sessions in a host-provided store, like
    /// [`Harness::store`]. Replaces an earlier [`Self::sqlite`].
    pub fn store(mut self, store: Arc<dyn SessionStore>) -> Self {
        self.storage = Some(StorageSource::Store(store));

        self
    }

    /// Configures the repository used by tools, like [`Harness::repository`].
    pub fn repository(mut self, repository: Repository) -> Self {
        self.repository = Some(repository);

        self
    }

    /// Hands the model the instruction files `files` selects and those of
    /// the [`Self::repository`], like [`Harness::instruction_files`].
    pub fn instruction_files(mut self, files: InstructionFiles) -> Self {
        self.instruction_files = Some(files);

        self
    }

    /// Offers exactly `tools` in every turn that uses the defaults; without
    /// a set, the harness offers no tools. A [`RunRequest::tools`] or
    /// explicit [`TurnOptions`] replace the set.
    ///
    /// A default set holding `bash` needs a [`crate::bash::BashConfig`] on
    /// every run or turn, as [`Harness::tools`] describes.
    pub fn tools(mut self, tools: ToolSet) -> Self {
        self.tools.tools = Some(tools);

        self
    }

    /// Chooses how `bash` commands of native configurations run; the
    /// default, [`Sandbox::default`], uses the native sandbox and runs them
    /// without isolation, with a warning, where it cannot run. The harness
    /// checks availability before admitting a turn that offers `bash`,
    /// until one check succeeds for its configuration; see
    /// [`crate::sandbox`].
    ///
    /// Requires the `native-sandbox` feature.
    #[cfg(feature = "native-sandbox")]
    pub fn sandbox(mut self, sandbox: Sandbox) -> Self {
        self.sandbox = sandbox;

        self
    }

    /// Replaces the local filesystem, like [`Harness::file_system`].
    pub fn file_system(mut self, file_system: impl FileSystem + 'static) -> Self {
        self.file_system = Some(Arc::new(file_system));

        self
    }

    /// Sends metadata-only events to `observer`, like
    /// [`Harness::with_lifecycle_observer`].
    pub fn lifecycle_observer(mut self, observer: impl LifecycleObserver + 'static) -> Self {
        self.lifecycle = LifecycleEmitter::new(observer);

        self
    }

    /// Overrides the retained chat-history payload budget of new sessions,
    /// which otherwise derives from the model's declared context window when
    /// no explicit context budget is set, like [`Harness::max_history_bytes`].
    pub fn max_history_bytes(mut self, max_history_bytes: NonZeroUsize) -> Self {
        self.max_history_bytes = Some(max_history_bytes);

        self
    }

    /// Sets the default reasoning depth, like
    /// [`Harness::model_reasoning_effort`].
    pub fn model_reasoning_effort(mut self, reasoning_effort: ReasoningEffort) -> Self {
        self.model_reasoning_effort = Some(reasoning_effort);

        self
    }

    /// Replaces the content estimator, like [`Harness::context_estimator`],
    /// including one derived from the model's profile or registration.
    pub fn context_estimator(mut self, estimator: impl ContextEstimator + 'static) -> Self {
        self.context_estimator = Some(Arc::new(estimator));

        self
    }

    /// Selects in-turn round summaries, like [`Harness::context_summaries`].
    pub fn context_summaries(mut self, policy: ContextSummaryPolicy) -> Self {
        self.context_summaries = policy;

        self
    }

    /// Selects automatic compaction or eviction, like
    /// [`Harness::context_policy`].
    pub fn context_policy(mut self, policy: ContextPolicy) -> Self {
        self.context_policy = policy;

        self
    }

    /// Identifies the execution configuration, like
    /// [`Harness::execution_identity`].
    pub fn execution_identity(mut self, identity: ExecutionIdentity) -> Self {
        self.execution_identity = Some(identity);

        self
    }

    /// Checks the configuration and returns a shareable harness.
    ///
    /// `build` checks only that a model is selected or resolves from the
    /// catalog, that a budget is set or the model declares a valid profile,
    /// and that a repository is set when the default tool set holds a
    /// built-in repository tool. Storage is not touched: the SQLite database or
    /// host store is first opened by a session's `create` or `resume`, which
    /// reports its failures as [`SessionError`].
    ///
    /// # Errors
    ///
    /// Returns a [`HarnessError`] of kind [`crate::ErrorKind::Config`]
    /// wrapping the failed [`HarnessBuildError`] check.
    pub fn build(self) -> Result<Harness, HarnessError> {
        let (model, profile, cataloged) = match (self.model, self.catalog, self.model_selector) {
            (Some(_), _, Some(_)) => {
                return Err(HarnessBuildError::ConflictingModelSelection.into());
            }
            (Some(_), _, None)
                if self.summary_selector.is_some() || self.delegate_selector.is_some() =>
            {
                return Err(HarnessBuildError::ConflictingModelSelection.into());
            }
            (Some(model), _, None) => {
                let profile = model.profile();

                (model, profile, None)
            }
            (None, Some(catalog), selector) => {
                let selector = selector.unwrap_or(ModelSelector::Role(Role::SMART));
                let handle = catalog
                    .resolve(&selector)
                    .map_err(HarnessBuildError::Catalog)?;

                (handle.model(), handle.profile(), Some((catalog, handle)))
            }
            (None, None, Some(_)) => return Err(HarnessBuildError::CatalogRequired.into()),
            (None, None, None) => return Err(HarnessBuildError::ModelRequired.into()),
        };
        if self.registration_revision.is_some() && cataloged.is_none() {
            return Err(HarnessBuildError::RegistrationRequiresCatalog.into());
        }
        if self.tools.resolve().has_builtin() && self.repository.is_none() {
            return Err(HarnessBuildError::RepositoryRequired.into());
        }
        let mut config = Self::direct_config(model, profile, self.context_budget)?;
        config.sizing_overrides = SizingOverrides {
            context_budget: self.context_budget,
            context_estimator: self.context_estimator.clone(),
        };
        if let Some(context_estimator) = self.context_estimator {
            config.context_estimator = context_estimator;
        }
        if let Some(identity) = self.execution_identity {
            config.execution_identity = Some(identity);
        }
        if let Some(file_system) = self.file_system {
            config.file_system = file_system;
        }
        if let Some(max_history_bytes) = self.max_history_bytes {
            config.history_budget = HistoryBudget::Fixed(max_history_bytes.get());
        }
        match self.storage {
            #[cfg(feature = "sqlite")]
            Some(StorageSource::Sqlite(path)) => config.database_path = Some(path),
            Some(StorageSource::Store(store)) => config.store = Some(store),
            None => {}
        }
        if let Some(budget) = self.budget {
            config.budget = budget;
        }
        if let Some((catalog, handle)) = cataloged {
            config.adopt_catalog_entry(Some(&handle));
            if let Some(revision) = &self.registration_revision {
                let registration = ModelRegistration::from_catalog_entry(&handle, revision)
                    .map_err(HarnessBuildError::Registration)?;
                config
                    .execution_identity
                    .get_or_insert_with(|| registration.identity().clone());
                config.model_registration = Some(registration);
            }
            config.summary_model = match self.summary_selector {
                Some(selector) => {
                    let summary = catalog
                        .resolve(&selector)
                        .map_err(HarnessBuildError::Catalog)?;

                    config
                        .supported_summary_model(&summary)
                        .map_err(|id| HarnessBuildError::SummaryModelUnsupported { id })?
                }
                None => Self::default_summary_model(&catalog, &config)
                    .and_then(|summary| config.summary_model_for(&summary)),
            };
            if let Some(selector) = &self.delegate_selector {
                config.delegate_model = Self::named_delegate_model(&catalog, &config, selector)?;
            }
            config.catalog = Some(catalog);
        }
        config.approval = self
            .approval
            .map(|handler| Approval::new(handler, self.approval_timeout));
        config.approval_timeout = self.approval_timeout;
        config.context_policy = self.context_policy;
        config.context_summaries = self.context_summaries;
        config.instruction_files = self.instruction_files;
        config.lifecycle = self.lifecycle;
        config.model_reasoning_effort = self.model_reasoning_effort;
        config.repository = self.repository;
        #[cfg(feature = "native-sandbox")]
        {
            config.sandbox = SandboxGate::new(self.sandbox);
        }
        config.tools = self.tools;

        Ok(Harness::from_config(config))
    }

    /// Returns the default summary model for the cataloged session model of
    /// `session`: the first [`Role::CHEAP`] candidate that serves
    /// summaries, has prices when the session model has them, and is served
    /// by the session model's provider, so summarized session content never
    /// reaches another provider and a priced run never turns unpriced.
    fn default_summary_model(
        catalog: &ModelCatalog,
        session: &HarnessConfig,
    ) -> Option<ModelHandle> {
        catalog
            .candidates(&Role::CHEAP)
            .iter()
            .filter_map(|id| catalog.resolve(&ModelSelector::Id(id.clone())).ok())
            .find(|summary| {
                (session.pricing.is_none() || summary.spec().pricing().is_some())
                    && session.shares_provider(summary)
                    && serves_summaries(summary)
            })
    }

    /// Returns the model `selector` names in `catalog` for the delegated
    /// children of `session`'s model, or `None` when it is that model.
    ///
    /// # Errors
    /// Returns [`HarnessBuildError::Catalog`] when `catalog` cannot resolve
    /// `selector`, and [`HarnessBuildError::DelegateModelUnsupported`] for a
    /// model that cannot run a child.
    fn named_delegate_model(
        catalog: &ModelCatalog,
        session: &HarnessConfig,
        selector: &ModelSelector,
    ) -> Result<Option<DelegateModel>, HarnessBuildError> {
        let delegate = catalog
            .resolve(selector)
            .map_err(HarnessBuildError::Catalog)?;

        session
            .delegate_model_for(&delegate)
            .map_err(|id| HarnessBuildError::DelegateModelUnsupported { id })
    }

    /// Returns the configuration of a directly supplied model, bounded by
    /// `context_budget` or else by its declared `profile`, whose estimator
    /// it adopts.
    fn direct_config(
        model: Arc<dyn Model>,
        profile: Option<ModelProfile>,
        context_budget: Option<ContextBudget>,
    ) -> Result<HarnessConfig, HarnessBuildError> {
        let (context_budget, history_budget) = match (context_budget, profile) {
            (Some(context_budget), _) => (
                context_budget,
                HistoryBudget::Fixed(DEFAULT_MAX_HISTORY_BYTES),
            ),
            (None, Some(profile)) => (
                profile
                    .context_budget()
                    .map_err(HarnessBuildError::InvalidProfile)?,
                HistoryBudget::Window,
            ),
            (None, None) => return Err(HarnessBuildError::ContextBudgetRequired),
        };
        let mut config = HarnessConfig::new(model, context_budget);
        config.history_budget = history_budget;
        if let Some(profile) = profile {
            config.context_estimator = Arc::new(profile.estimator());
        }

        Ok(config)
    }
}

/// Invalid [`HarnessBuilder`] configuration, reported by
/// [`HarnessBuilder::build`] inside a [`HarnessError`].
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum HarnessBuildError {
    /// No model was selected.
    #[error("harness requires a model; call `model` or `catalog`")]
    ModelRequired,
    /// A model selector was set without a catalog to resolve it.
    #[error("model selector requires a catalog; call `catalog`")]
    CatalogRequired,
    /// The catalog could not resolve the model, summary model, or delegate
    /// model selector.
    #[error("cannot select the model from the catalog")]
    Catalog(#[source] CatalogError),
    /// An explicit model was set together with a model, summary model, or
    /// delegate model selector.
    #[error("set either `model` or a model selector, not both")]
    ConflictingModelSelection,
    /// The model named for delegated children cannot run them: another
    /// provider or endpoint than the session model's serves it, it declares
    /// no tool calls, it rejects the schema of a child's answer, or it has
    /// neither prices nor an endpoint that reports its cost while the
    /// session's model has prices.
    #[error(
        "delegate model `{id}` cannot answer delegated questions: the session model's provider \
         and endpoint must serve it, it must make tool calls and accept the answer schema, and \
         under a session model with prices it needs prices or an endpoint that reports its cost"
    )]
    DelegateModelUnsupported {
        /// Catalog identifier of the named model.
        id: ModelId,
    },
    /// The summary model selector resolved a model that lacks structured
    /// output or rejects the summary schema.
    #[error("summary model `{id}` cannot write summaries")]
    SummaryModelUnsupported {
        /// Catalog identifier of the resolved model.
        id: ModelId,
    },
    /// No budget was set and the model declares no context profile.
    #[error("model declares no context profile; call `context_budget`")]
    ContextBudgetRequired,
    /// The model's declared profile leaves no request capacity.
    #[error("model's declared context profile is invalid")]
    InvalidProfile(#[source] ContextBudgetError),
    /// The default tool set holds a built-in repository tool but no
    /// repository is set.
    #[error("the tool set holds built-in repository tools; call `repository`")]
    RepositoryRequired,
    /// A registration revision was set, but the model was not selected
    /// from a catalog, either for lack of one or because an explicit model
    /// replaced it.
    #[error(
        "a registration revision requires the model to be selected from a catalog; call `catalog` \
         without `model`"
    )]
    RegistrationRequiresCatalog,
    /// The selected catalog entry cannot be registered.
    #[error("cannot register the selected catalog model")]
    Registration(#[source] ModelRegistryError),
}

/// Session storage selected on a [`HarnessBuilder`].
enum StorageSource {
    /// SQLite database path.
    #[cfg(feature = "sqlite")]
    Sqlite(PathBuf),
    /// Host-provided store.
    Store(Arc<dyn SessionStore>),
}

/// Configuration shared by clones of one [`Harness`]; a reconfiguring
/// method copies it first when other handles still share it.
#[derive(Clone)]
struct HarnessConfig {
    /// Handler that decides every call to a tool that changes state, with
    /// the time it has to decide; `None` runs every offered tool.
    approval: Option<Approval>,
    /// Time a handler [`Harness::approval`] sets later has to decide.
    approval_timeout: Duration,
    /// Ledger that reserves every model request; a run's own ledger
    /// replaces it in that run's copy of the configuration.
    budget: Arc<dyn BudgetLedger>,
    /// Catalog the builder selected [`Self::model`] from, which resolves
    /// [`Session::compact_with`] selectors.
    catalog: Option<Arc<ModelCatalog>>,
    /// Concurrency cap of [`Self::model`], from the catalog entry it comes
    /// from and shared with every harness using that entry; `None` for any
    /// other model.
    concurrency: Option<Arc<Semaphore>>,
    context_budget: ContextBudget,
    context_calibration: ContextCalibration,
    context_estimator: Arc<dyn ContextEstimator>,
    context_policy: ContextPolicy,
    context_summaries: ContextSummaryPolicy,
    /// Context window of [`Self::model`] in tokens, from the catalog entry
    /// it comes from; `None` for any other model.
    context_window: Option<u64>,
    #[cfg(feature = "sqlite")]
    database: Arc<OnceCell<Database>>,
    #[cfg(feature = "sqlite")]
    database_path: Option<PathBuf>,
    /// Warning that [`Session::switch_model`] dropped
    /// [`Self::delegate_model`], until the next turn takes and reports it.
    /// A switch replaces the cell, so handles of the harness the session
    /// came from never report it.
    delegate_dropped: Arc<Mutex<Option<DelegateModelWarning>>>,
    /// Cataloged model the host named to answer the children of `delegate`
    /// calls in place of [`Self::model`]; `None` runs them on it.
    delegate_model: Option<DelegateModel>,
    /// Whether this harness runs one [`Harness::run`] in a throwaway
    /// session, whose identifier tool handlers never see.
    ephemeral: bool,
    execution_identity: Option<ExecutionIdentity>,
    file_system: Arc<dyn FileSystem>,
    history_budget: HistoryBudget,
    /// Instruction files handed to the model; `None` hands it none.
    instruction_files: Option<InstructionFiles>,
    lifecycle: LifecycleEmitter,
    /// Cataloged maximum output of [`Self::model`], which bounds each
    /// request's budget estimate; `None` for any other model.
    max_output: Option<u64>,
    model: Arc<dyn Model>,
    /// Catalog identifier of [`Self::model`] when it comes from a
    /// [`ModelCatalog`] entry.
    model_id: Option<ModelId>,
    model_reasoning_effort: Option<ReasoningEffort>,
    model_registration: Option<ModelRegistration>,
    /// Prices of [`Self::model`], from the catalog entry it comes from;
    /// `None` for any other model.
    pricing: Option<Pricing>,
    /// Built-in provider of [`Self::model`], from the catalog entry it
    /// comes from; `None` for a host-implemented or any other model.
    #[cfg(any(
        feature = "providers-anthropic",
        feature = "providers-compat",
        feature = "providers-openai"
    ))]
    provider: Option<ModelProvider>,
    repository: Option<Repository>,
    /// Sandbox choice for native `bash` configurations and the
    /// availability it checked.
    #[cfg(feature = "native-sandbox")]
    sandbox: SandboxGate,
    store: Option<Arc<dyn SessionStore>>,
    /// Cataloged model that writes compaction checkpoints and round
    /// summaries in place of [`Self::model`]; `None` summarizes with it.
    summary_model: Option<AuxiliaryModel>,
    /// Explicit budget and estimator that also size the summary model and
    /// a model named for delegated children.
    sizing_overrides: SizingOverrides,
    tools: ToolSelection,
}

impl HarnessConfig {
    /// Returns the deny-by-default configuration for a directly supplied
    /// model, backed by the local filesystem.
    fn new(model: Arc<dyn Model>, context_budget: ContextBudget) -> Self {
        Self {
            approval: None,
            approval_timeout: DEFAULT_APPROVAL_TIMEOUT,
            budget: Arc::new(Unlimited),
            catalog: None,
            concurrency: None,
            context_budget,
            context_calibration: ContextCalibration::default(),
            context_estimator: Arc::new(HeuristicContextEstimator::DEFAULT),
            context_policy: ContextPolicy::Evict,
            context_summaries: ContextSummaryPolicy::Disabled,
            context_window: None,
            #[cfg(feature = "sqlite")]
            database: Arc::new(OnceCell::new()),
            #[cfg(feature = "sqlite")]
            database_path: None,
            delegate_dropped: Arc::default(),
            delegate_model: None,
            ephemeral: false,
            execution_identity: None,
            file_system: Arc::new(LocalFileSystem),
            history_budget: HistoryBudget::Fixed(DEFAULT_MAX_HISTORY_BYTES),
            instruction_files: None,
            lifecycle: LifecycleEmitter::default(),
            max_output: None,
            model,
            model_id: None,
            model_reasoning_effort: None,
            model_registration: None,
            pricing: None,
            #[cfg(any(
                feature = "providers-anthropic",
                feature = "providers-compat",
                feature = "providers-openai"
            ))]
            provider: None,
            repository: None,
            #[cfg(feature = "native-sandbox")]
            sandbox: SandboxGate::default(),
            store: None,
            summary_model: None,
            sizing_overrides: SizingOverrides::default(),
            tools: ToolSelection::default(),
        }
    }

    /// Returns the configuration for a captured registration: its model,
    /// budget, profile estimator, and execution identity.
    fn registered(registration: ModelRegistration) -> Self {
        let mut config = Self::new(registration.model(), registration.context_budget());
        config.context_estimator = Arc::new(registration.capabilities().profile.estimator());
        config.adopt_catalog_entry(registration.catalog_entry());
        config.execution_identity = Some(registration.identity().clone());
        config.history_budget = HistoryBudget::Window;
        config.model_registration = Some(registration);

        config
    }

    /// Adopts the prices, concurrency cap, context window, maximum output,
    /// built-in provider, and identifier of the catalog entry `handle` that
    /// [`Self::model`] comes from, or clears them for a model without one.
    fn adopt_catalog_entry(&mut self, handle: Option<&ModelHandle>) {
        self.concurrency = handle.and_then(ModelHandle::concurrency);
        self.context_window = handle.and_then(|handle| handle.spec().context_window());
        self.max_output = handle.and_then(|handle| handle.spec().max_output());
        self.model_id = handle.map(|handle| handle.id().clone());
        self.pricing = handle.and_then(|handle| handle.spec().pricing());
        #[cfg(any(
            feature = "providers-anthropic",
            feature = "providers-compat",
            feature = "providers-openai"
        ))]
        {
            self.provider = handle.and_then(|handle| handle.spec().provider());
        }
    }

    /// Returns whether one provider serves `other` and [`Self::model`]:
    /// the same built-in provider, or host models reporting the same
    /// provider name in their metadata. A host model without metadata is
    /// never known to share a provider.
    fn shares_provider(&self, other: &ModelHandle) -> bool {
        #[cfg(any(
            feature = "providers-anthropic",
            feature = "providers-compat",
            feature = "providers-openai"
        ))]
        if other.spec().provider().is_some() || self.provider.is_some() {
            return other.spec().provider() == self.provider;
        }
        let host_provider = |model: &dyn Model| {
            model
                .metadata()
                .map(|metadata| metadata.provider().to_string())
        };

        host_provider(other.model().as_ref())
            .is_some_and(|provider| host_provider(self.model.as_ref()) == Some(provider))
    }

    /// Returns whether the server that answers [`Self::model`] also
    /// answers `other`, so a child on `other` sends what it reads nowhere
    /// the session does not. Both models must report the same provider
    /// name in their metadata, and a cataloged [`Self::model`] the same
    /// built-in provider as `other`. For every provider, both must also
    /// report the same [`Model::endpoint`], compared without trailing
    /// slashes, since one provider can be configured on several base URLs.
    /// Unknown metadata never matches. An unknown endpoint never matches
    /// for `ModelProvider::OpenAiCompatible`, whose name unrelated servers
    /// share, and for host-implemented models; any other built-in provider
    /// is then taken to be its one service.
    fn shares_server(&self, other: &ModelHandle) -> bool {
        let session = self.model.as_ref();
        let other_model = other.model();
        let same = |identity: fn(&dyn Model) -> Option<String>| {
            identity(other_model.as_ref()).is_some_and(|known| identity(session) == Some(known))
        };
        let same_provider = same(|model| {
            model
                .metadata()
                .map(|metadata| metadata.provider().to_string())
        });
        let endpoint = |model: &dyn Model| {
            model
                .endpoint()
                .map(|endpoint| endpoint.trim_end_matches('/').to_string())
        };
        #[cfg(any(
            feature = "providers-anthropic",
            feature = "providers-compat",
            feature = "providers-openai"
        ))]
        {
            let declared = other.spec().provider();
            if self.model_id.is_some() && self.provider != declared {
                return false;
            }
            if declared.is_some_and(|provider| provider != ModelProvider::OpenAiCompatible) {
                let differs = endpoint(other_model.as_ref())
                    .zip(endpoint(session))
                    .is_some_and(|(other, session)| other != session);

                return same_provider && !differs;
            }
        }

        same_provider && same(endpoint)
    }

    /// Returns the host's `system_prompt` followed by the startup
    /// instruction section, when this harness reads instruction files and
    /// has a repository or a readable global file; otherwise
    /// `system_prompt` unchanged.
    async fn instructed_system_prompt(&self, system_prompt: Option<String>) -> Option<String> {
        let Some(files) = &self.instruction_files else {
            return system_prompt;
        };
        let root = self.repository.as_ref().map(Repository::root);
        let Some(instructions) = files.startup_prompt(self.file_system.as_ref(), root).await else {
            return system_prompt;
        };

        Some(match system_prompt {
            Some(system_prompt) => format!("{system_prompt}\n\n{instructions}"),
            None => instructions,
        })
    }

    /// Returns the retained history bytes of a new session with
    /// `system_prompt` and default `schema`: the configured budget, or the
    /// one derived from the model's context window, capped at
    /// [`DEFAULT_MAX_HISTORY_BYTES`] and falling back to it when the window
    /// leaves no room for history or the estimator cannot convert weight
    /// into bytes.
    fn session_history_bytes(&self, system_prompt: Option<&str>, output: &OutputMode) -> usize {
        match self.history_budget {
            HistoryBudget::Fixed(max_history_bytes) => max_history_bytes,
            HistoryBudget::Window => context::window_history_bytes(
                self.context_estimator.as_ref(),
                self.context_budget,
                system_prompt,
                &TurnOptions::from_output(output.clone()).with_tools(self.tools.resolve()),
                DEFAULT_MAX_HISTORY_BYTES,
            )
            .unwrap_or(DEFAULT_MAX_HISTORY_BYTES),
        }
    }

    /// Returns the model `handle` resolved to summarize in place of
    /// [`Self::model`], or `None` when it is that cataloged model itself.
    fn summary_model_for(&self, handle: &ModelHandle) -> Option<AuxiliaryModel> {
        // Summaries ask for low reasoning effort when the model's
        // specification declares reasoning, and none otherwise.
        let reasoning_effort = handle
            .spec()
            .capabilities()
            .reasoning()
            .then_some(ReasoningEffort::Low);

        (self.model_id.as_ref() != Some(handle.id())).then(|| {
            AuxiliaryModel::new(
                handle,
                &self.sizing_overrides,
                self.context_budget,
                &self.context_estimator,
                reasoning_effort,
            )
        })
    }

    /// Returns the model `handle` resolved to answer the children of
    /// `delegate` calls in place of [`Self::model`], at the provider's
    /// default reasoning depth, or `None` when it is that cataloged model
    /// itself.
    ///
    /// # Errors
    /// Returns the identifier of a model that cannot run a child: another
    /// server than [`Self::model`]'s answers it
    /// ([`Self::shares_server`]), it declares no tool calls, it rejects
    /// the schema of a child's answer, or it has neither prices nor an
    /// endpoint that reports its cost although [`Self::model`] has prices,
    /// so its requests would spend nothing against a cost cap.
    fn delegate_model_for(&self, handle: &ModelHandle) -> Result<Option<DelegateModel>, ModelId> {
        if self.model_id.as_ref() == Some(handle.id()) {
            return Ok(None);
        }
        let accepts_answers = schema_contract::delegate_answer_schema()
            .is_ok_and(|schema| handle.model().validate_schema(&schema).is_ok());
        let has_cost = self.pricing.is_none()
            || handle.spec().pricing().is_some()
            || handle.model().reports_cost();
        if !(self.shares_server(handle)
            && handle.spec().capabilities().tool_calls()
            && accepts_answers
            && has_cost)
        {
            return Err(handle.id().clone());
        }
        let model = AuxiliaryModel::new(
            handle,
            &self.sizing_overrides,
            self.context_budget,
            &self.context_estimator,
            None,
        );

        Ok(Some(DelegateModel {
            handle: handle.clone(),
            model,
        }))
    }

    /// Checks the model named for delegated children against a new
    /// [`Self::model`] like a new choice: it stays, sized and calibrated
    /// afresh, while that model's server answers it, and is otherwise
    /// dropped with a warning for the next turn to report.
    fn recheck_delegate_model(&mut self) {
        let Some(delegate) = self.delegate_model.take() else {
            return;
        };
        match self.delegate_model_for(&delegate.handle) {
            Ok(delegate) => self.delegate_model = delegate,
            Err(model) => {
                let warning = DelegateModelWarning::dropped(model);
                self.delegate_dropped = Arc::new(Mutex::new(Some(warning)));
            }
        }
    }

    /// Returns [`Self::summary_model_for`] `handle`, or the identifier of
    /// a model other than [`Self::model`] that cannot serve summaries.
    fn supported_summary_model(
        &self,
        handle: &ModelHandle,
    ) -> Result<Option<AuxiliaryModel>, ModelId> {
        let summary = self.summary_model_for(handle);
        if summary.is_some() && !serves_summaries(handle) {
            return Err(handle.id().clone());
        }

        Ok(summary)
    }

    /// Resolves `selector` from [`Self::catalog`] to a summary model, or
    /// `None` for the session's own model, reusing the configured summary
    /// model, with its calibration, when `selector` resolves to it.
    fn resolve_summary_model(
        &self,
        selector: &ModelSelector,
    ) -> Result<Option<AuxiliaryModel>, ModelSelectionError> {
        let catalog = self
            .catalog
            .as_ref()
            .ok_or(ModelSelectionError::NoCatalog)?;
        let handle = catalog
            .resolve(selector)
            .map_err(ModelSelectionError::Catalog)?;

        match &self.summary_model {
            Some(summary) if summary.id == *handle.id() => Ok(Some(summary.clone())),
            _ => self
                .supported_summary_model(&handle)
                .map_err(|id| ModelSelectionError::Unsupported { id }),
        }
    }
}

/// The model a host named for the children of `delegate` calls.
#[derive(Clone)]
struct DelegateModel {
    /// Catalog entry of the model, checked again when the session's model
    /// changes.
    handle: ModelHandle,
    model: AuxiliaryModel,
}

/// Returns whether the model `handle` can write summaries: it declares
/// structured output and accepts the summary schema.
fn serves_summaries(handle: &ModelHandle) -> bool {
    handle.spec().capabilities().structured_output()
        && compaction::summary_schema()
            .is_ok_and(|schema| handle.model().validate_schema(&schema).is_ok())
}

/// How a [`Harness`] chooses the retained history bytes of new sessions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HistoryBudget {
    /// A host override, or the default when the context budget does not come
    /// from the model's declared context window.
    Fixed(usize),
    /// Derived from the model's declared context window when the session is
    /// created, at most [`DEFAULT_MAX_HISTORY_BYTES`].
    Window,
}

async fn cancelled(control: Option<&TurnControl>) {
    match control {
        Some(control) => control.cancelled().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
#[path = "harness_test.rs"]
mod tests;
