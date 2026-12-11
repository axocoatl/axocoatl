//! The Session controller's port for external agents (Claude Code, Codex).
//! Included into `session_dispatch` as `external_port` (one module line in
//! `session_dispatch.rs`), so it reads the controller's retained state the
//! way the native factory and the repository tools do. Owner: workstream
//! `agents`.
//!
//! - [`SessionDispatchController::external_activation_factory`] wraps the
//!   native factory: an activation whose retained definition names an
//!   external runtime gets an [`ExternalProgramProvider`]; every other one
//!   goes to the native factory unchanged.
//! - The actor's tool loop then runs exactly as for a native writer: the
//!   activation is admitted against its grant, the host captures the checkout
//!   before it, the one model call is admitted and reserved by the Session
//!   provider, the host captures the checkout after it and judges its write
//!   scope, and the output is settled and accepted or failed.
//! - That one model call is the program run
//!   ([`SessionDispatchController::run_external_program`]): one supervised
//!   process in the Session container, as the writer user (the container's
//!   hardening applies to every supervised process), with the egress
//!   credential of this activation, on the repository's execution lease,
//!   while the call's reservation is open.
//! - A program that stops responding is stopped ([`StallWatch`]): its
//!   stdin already ends after the prompt (the supervisor closes it), and
//!   one that makes no model request through the Session's route, with none
//!   awaiting its response, for `run.writer_idle_timeout` ends its
//!   activation with a reason of its own.

use super::*;
use crate::external_agent::{self as external, ExternalActivationResult, ExternalItem};
use axocoatl_config::loadout::AgentRuntime;
use axocoatl_core::{AgentConfig, MeasuredTokenUsage, TokenUsageStats};
use axocoatl_exec::protocol::{ExecRequest, ProcessOutcome, ServerMessage, StdinDescriptor};
use axocoatl_isolation::egress::{GrantKind, GrantSpec, ProcessEnv};
use axocoatl_isolation::supervisor_transport::{RunningSupervisedCommand, SupervisedExecution};
use axocoatl_isolation::ExecIdentity;
use axocoatl_llm::{
    ChatRequest, ChatResponse, FinishReason, LlmProvider, ProviderCapabilities, ProviderError,
    ProviderExecutionBounds, StreamEvent,
};
use axocoatl_session::execution_content::{HOST_STOPPED_PROGRAM, WRITER_STOPPED_RESPONDING};
use axocoatl_session::network_record::{Decision as RecordDecision, NetworkEvent};
use axocoatl_token::TokenCounter;
use std::pin::Pin;
use std::time::{Duration, Instant};
use tokio_stream::Stream;

/// The most bytes of one model call's streamed response (the Session
/// provider's own ceiling).
const RESPONSE_BYTES: usize = 1024 * 1024;
/// stderr kept from a run.
const STDERR_BYTES: usize = 64 * 1024;
/// How often a running program's route requests are counted.
pub(crate) const DEFAULT_METER_INTERVAL: Duration = Duration::from_secs(1);
/// How long a program may go without a model request before it is stopped
/// as not responding, unless the configuration's `run.writer_idle_timeout`
/// says otherwise.
pub(crate) const DEFAULT_IDLE_LIMIT: Duration =
    Duration::from_secs(axocoatl_config::run_defaults::DEFAULT_WRITER_IDLE_TIMEOUT_SECS);

/// Network record events, by sequence number, for counting a run's route
/// requests. The Session's own record in production; a test may supply
/// another source.
pub(crate) trait RouteRequestSource: Send + Sync {
    fn events_after(
        &self,
        after: Option<u64>,
        limit: usize,
    ) -> std::result::Result<Vec<(u64, NetworkEvent)>, String>;
}

/// Counts the allowed route requests made on connections opened with one
/// egress credential (its token tag), reading the record incrementally, and
/// notes the stored credential of the first of them its upstream answered
/// with HTTP 401.
pub(crate) struct RouteMeter {
    source: Arc<dyn RouteRequestSource>,
    token: String,
    after: Option<u64>,
    connections: HashSet<String>,
    allowed: u64,
    /// The credential each allowed request added, until its response.
    credentials: HashMap<(String, u64), String>,
    rejected: Option<String>,
    /// The allowed requests whose response has not ended.
    in_flight: HashSet<(String, u64)>,
    /// The allowed requests whose response ended.
    answered: u64,
}

/// A program's model traffic so far, as its route record shows it: what
/// [`StallWatch`] takes for progress.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RouteProgress {
    /// Allowed route requests made.
    pub(crate) requests: u64,
    /// Of those, the ones whose response ended.
    pub(crate) answered: u64,
    /// Of those, the ones still awaiting the end of their response.
    pub(crate) in_flight: usize,
}

/// Decides when an external program has stopped responding.
///
/// Progress is the program's model traffic through the Session's route: an
/// allowed request, the end of a response to one, or a request still
/// awaiting the end of its response. Every message and tool call a pinned
/// program makes comes from a model response and is followed by a model
/// request, so a program that is working makes one sooner or later; its
/// printed output reaches the host only when it ends, so it cannot be the
/// signal. A slow model response is a request in flight, which counts for
/// as long as it lasts. A command the program itself runs (its own tool
/// call) makes no request while it runs, so the limit must be longer than
/// the longest such command: the default is above Claude Code's own ceiling
/// for one tool call. The host's required checks run after the program has
/// ended and are never under this watch.
pub(crate) struct StallWatch {
    limit: Option<Duration>,
    seen: RouteProgress,
    since: Instant,
}

impl StallWatch {
    /// A watch that starts counting at `now`; `None` never stops a program.
    pub(crate) fn new(limit: Option<Duration>, now: Instant) -> Self {
        Self {
            limit,
            seen: RouteProgress::default(),
            since: now,
        }
    }

    /// The limit, once `progress` has stood still, with nothing in flight,
    /// for that long as of `now`.
    pub(crate) fn observe(&mut self, progress: RouteProgress, now: Instant) -> Option<Duration> {
        let limit = self.limit?;
        if progress != self.seen || progress.in_flight > 0 {
            self.seen = progress;
            self.since = now;
            return None;
        }
        (now.saturating_duration_since(self.since) >= limit).then_some(limit)
    }
}

/// A duration as a reason states it: `15m`, `2m 30s`, `45s`, `500ms`.
fn duration_words(duration: Duration) -> String {
    let secs = duration.as_secs();
    match (secs / 60, secs % 60, duration.subsec_millis()) {
        (0, 0, millis) => format!("{millis}ms"),
        (0, secs, _) => format!("{secs}s"),
        (minutes, 0, _) => format!("{minutes}m"),
        (minutes, secs, _) => format!("{minutes}m {secs}s"),
    }
}

/// Why the host stopped a program that made no model request for `limit`:
/// it begins with [`WRITER_STOPPED_RESPONDING`], which the activation's
/// failure class, the run's verdict and its exit code are decided from.
pub(crate) fn stall_reason(limit: Duration, requests: u64) -> String {
    format!(
        "{WRITER_STOPPED_RESPONDING}: its program made no model request, and awaited no \
         response, for {} (run.writer_idle_timeout), after {requests} model request{}",
        duration_words(limit),
        if requests == 1 { "" } else { "s" }
    )
}

/// What a run's route record showed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RouteUse {
    /// Allowed route requests made with the run's credential.
    pub(crate) requests: u64,
    /// The stored credential (its name) an upstream rejected with HTTP 401,
    /// when one did.
    pub(crate) rejected_credential: Option<String>,
}

impl RouteMeter {
    pub(crate) fn new(source: Arc<dyn RouteRequestSource>, token: impl Into<String>) -> Self {
        Self {
            source,
            token: token.into(),
            after: None,
            connections: HashSet::new(),
            allowed: 0,
            credentials: HashMap::new(),
            rejected: None,
            in_flight: HashSet::new(),
            answered: 0,
        }
    }

    /// The credential's model traffic, as of the last poll.
    pub(crate) fn progress(&self) -> RouteProgress {
        RouteProgress {
            requests: self.allowed,
            answered: self.answered,
            in_flight: self.in_flight.len(),
        }
    }

    /// The stored credential an upstream rejected with HTTP 401, as of the
    /// last poll.
    pub(crate) fn rejected_credential(&self) -> Option<&str> {
        self.rejected.as_deref()
    }

    /// Allowed route requests so far.
    pub(crate) fn poll(&mut self) -> std::result::Result<u64, String> {
        loop {
            let events = self.source.events_after(self.after, 1000)?;
            if events.is_empty() {
                return Ok(self.allowed);
            }
            for (seq, event) in events {
                self.after = Some(self.after.map_or(seq, |after| after.max(seq)));
                match event {
                    NetworkEvent::Open {
                        conn,
                        token: Some(token),
                        decision: RecordDecision::Allow,
                        ..
                    } if token == self.token => {
                        self.connections.insert(conn);
                    }
                    NetworkEvent::Request {
                        conn,
                        seq_in_conn,
                        decision: RecordDecision::Allow,
                        credential,
                        ..
                    } if self.connections.contains(&conn) => {
                        self.allowed = self.allowed.saturating_add(1);
                        self.in_flight.insert((conn.clone(), seq_in_conn));
                        if let Some(name) = credential {
                            self.credentials.insert((conn, seq_in_conn), name);
                        }
                    }
                    NetworkEvent::Response {
                        conn,
                        seq_in_conn,
                        status,
                        ..
                    } => {
                        let key = (conn, seq_in_conn);
                        if self.in_flight.remove(&key) {
                            self.answered = self.answered.saturating_add(1);
                        }
                        let added = self.credentials.remove(&key);
                        if status == 401 && self.rejected.is_none() {
                            self.rejected = added;
                        }
                    }
                    // A closed connection awaits no response.
                    NetworkEvent::Close { conn, .. } => {
                        self.in_flight.retain(|(open, _)| *open != conn);
                    }
                    _ => {}
                }
            }
        }
    }
}

/// The Session's own network record.
struct RecordSource {
    controller: SessionDispatchController,
}

impl RouteRequestSource for RecordSource {
    fn events_after(
        &self,
        after: Option<u64>,
        limit: usize,
    ) -> std::result::Result<Vec<(u64, NetworkEvent)>, String> {
        Ok(self
            .controller
            .read_network_record(after, limit)
            .map_err(|error| error.to_string())?
            .map(|(lines, _)| {
                lines
                    .into_iter()
                    .map(|line| (line.seq, line.event))
                    .collect()
            })
            .unwrap_or_default())
    }
}

/// A test's change to the argv a run uses.
#[cfg(test)]
pub(crate) type AdjustArgv = Arc<dyn Fn(Vec<String>) -> Vec<String> + Send + Sync>;

/// How external runs are observed.
#[derive(Clone)]
pub(crate) struct ExternalSettings {
    /// Where route requests are counted; `None` reads the Session's record.
    pub(crate) source: Option<Arc<dyn RouteRequestSource>>,
    pub(crate) meter_interval: Duration,
    /// How long a program may go without a model request before it is
    /// stopped as not responding ([`StallWatch`]); `None` never stops one.
    /// The configuration's `run.writer_idle_timeout`.
    pub(crate) idle_limit: Option<Duration>,
    /// The configuration's `pricing`, by exact model name: a program that
    /// reports no cost is priced at its model's entry here before the pinned
    /// list price (`external_agent::models::computed_price`).
    pub(crate) pricing: Arc<HashMap<String, axocoatl_config::ModelPriceYaml>>,
    /// Tests point the pinned programs at a local upstream's port.
    #[cfg(test)]
    pub(crate) adjust_argv: Option<AdjustArgv>,
}

impl Default for ExternalSettings {
    fn default() -> Self {
        Self {
            source: None,
            meter_interval: DEFAULT_METER_INTERVAL,
            idle_limit: Some(DEFAULT_IDLE_LIMIT),
            pricing: Arc::default(),
            #[cfg(test)]
            adjust_argv: None,
        }
    }
}

/// One program run: the argv through the supervisor and the prompt on stdin.
pub(crate) struct ExternalProgram {
    pub(crate) argv: Vec<String>,
    pub(crate) stdin: Vec<u8>,
    /// A tighter wall clock than the activation's grant expiry, if any.
    pub(crate) timeout_ms: Option<u64>,
}

/// A parsed external run and how it ended.
pub(crate) struct ExternalOutcome {
    pub(crate) result: ExternalActivationResult,
    pub(crate) routes: RouteUse,
    pub(crate) stopped: Option<String>,
    pub(crate) stderr: String,
    /// What the run's model call reserved.
    pub(crate) reserved: ProviderExecutionBounds,
}

/// What a run returned.
#[derive(Debug)]
pub(crate) struct ExternalRun {
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: String,
    pub(crate) outcome: ProcessOutcome,
    /// What the run's route record showed.
    pub(crate) routes: RouteUse,
    /// Why the host stopped the program, when it did.
    pub(crate) stopped: Option<String>,
}

impl ExternalRun {
    pub(crate) fn exit_code(&self) -> Option<i32> {
        match self.outcome {
            ProcessOutcome::Exited { code } => Some(code),
            _ => None,
        }
    }
}

/// An external definition resolved for one activation.
struct ResolvedExternal {
    config: AgentConfig,
    profile: ExecutionProfile,
    runtime: AgentRuntime,
}

impl DispatchState {
    /// The external runtime of `input`'s retained definition, validated the
    /// way the native factory validates a native one; `None` for a definition
    /// that is not external.
    fn resolve_external(
        &self,
        input: &ActivationInputManifest,
    ) -> Result<Option<ResolvedExternal>> {
        // Whether the definition is external at all. Anything this cannot
        // read is left to the native factory, which refuses it in its own
        // words.
        let Ok(snapshot) = self
            .execution_admission()
            .and_then(|()| self.current(&input.activation))
        else {
            return Ok(None);
        };
        let Ok(resolved) = self.content.validate_input(&snapshot, input) else {
            return Ok(None);
        };
        let ActivationEvidenceContent::Definition {
            definition_id,
            profile,
            configuration,
            ..
        } = resolved.definition
        else {
            return Ok(None);
        };
        let Ok(config) = serde_json::from_str::<AgentConfig>(&configuration) else {
            return Ok(None);
        };
        if external::runtime_for_provider(&config.provider).is_none() {
            return Ok(None);
        }
        let runtime = external::validate_external_config(&config).map_err(error)?;
        if config.id.0 != input.conversation_id.as_str()
            || profile.definition != definition_id.as_str()
            || profile.provider != config.provider
            || profile.model != config.model
            || profile.tools != config.tools
            || profile.write_scope != config.writes
            || profile.isolation != "in-process"
            || serde_json::to_string(&config).map_err(error)? != configuration
        {
            return Err(error(
                "external definition differs from the admitted Agent configuration",
            ));
        }
        if matches!(input.repository, RepositoryInput::Unavailable) {
            return Err(error(
                "an external agent runs in the Session's checkout, and this activation has none",
            ));
        }
        let grant = input
            .grant
            .as_ref()
            .ok_or_else(|| error("external activation lacks an exact grant"))?;
        let current = self
            .authority
            .grant_policy(grant.grant_id.as_str())
            .map_err(error)?;
        if !self.captured_grant_is_current(resolved.grant.as_ref(), &resolved.budget, &current)? {
            return Err(error(
                "external activation budget or grant differs from current authority",
            ));
        }
        self.authority
            .validate_activation_grant(
                &input.activation,
                grant.grant_id.as_str(),
                &profile,
                now_ms()?,
            )
            .map_err(error)?;
        Ok(Some(ResolvedExternal {
            config,
            profile,
            runtime,
        }))
    }
}

impl DispatchState {
    /// The activations `activation`'s grant still allows, this one included
    /// (its own start is already counted).
    fn external_activations_left(&self, activation: &ActivationRef) -> Option<u32> {
        let bound = self
            .bound
            .get(&activation.activation_id)
            .filter(|bound| bound.activation == *activation)?;
        let grant = bound.grant.grant_id.as_str();
        let limits = self.authority.grant_status(grant).ok()?.policy.limits;
        let usage = self.authority.usage(grant).ok()?;
        Some(
            limits
                .activations
                .saturating_sub(usage.activations)
                .saturating_add(1),
        )
    }
}

/// External definitions run their program; every other one goes to the
/// native factory.
struct ExternalActivationFactory {
    controller: SessionDispatchController,
    native: Arc<dyn AutonomousActivationFactory>,
    counter: Arc<dyn TokenCounter>,
    settings: ExternalSettings,
}

impl SessionDispatchController {
    /// The activation factory of a native Session controller with external
    /// agents: see the module documentation.
    pub(crate) fn external_activation_factory(
        &self,
        native: Arc<dyn AutonomousActivationFactory>,
        counter: Arc<dyn TokenCounter>,
        settings: ExternalSettings,
    ) -> Arc<dyn AutonomousActivationFactory> {
        Arc::new(ExternalActivationFactory {
            controller: self.clone(),
            native,
            counter,
            settings,
        })
    }
}

#[async_trait]
impl AutonomousActivationFactory for ExternalActivationFactory {
    async fn resources(
        &self,
        input: &ActivationInputManifest,
    ) -> std::result::Result<AutonomousActivationResources, String> {
        let resolved = {
            let state = self.controller.lock().map_err(|error| error.to_string())?;
            state
                .resolve_external(input)
                .map_err(|error| error.to_string())?
        };
        let Some(resolved) = resolved else {
            return self.native.resources(input).await;
        };
        let price = external::models::computed_price(
            resolved.runtime,
            &resolved.config.model,
            self.settings.pricing.get(&resolved.config.model),
        );
        let provider = Arc::new(ExternalProgramProvider {
            controller: self.controller.clone(),
            activation: input.activation.clone(),
            runtime: resolved.runtime,
            provider: resolved.config.provider.clone(),
            model: resolved.config.model.clone(),
            price,
            settings: self.settings.clone(),
        });
        Ok(AutonomousActivationResources {
            config: resolved.config,
            profile: resolved.profile,
            provider,
            counter: self.counter.clone(),
            tools: Arc::new(axocoatl_tools::ToolExecutor::new()),
        })
    }
}

/// The "model" of an external activation: its one call runs the program.
pub(crate) struct ExternalProgramProvider {
    controller: SessionDispatchController,
    activation: ActivationRef,
    runtime: AgentRuntime,
    provider: String,
    model: String,
    /// The price its reported tokens are computed at, for a program that
    /// reports no cost of its own and whose model has one.
    price: Option<(external::models::ListPrice, external::models::PriceSource)>,
    settings: ExternalSettings,
}

impl ExternalProgramProvider {
    /// Whether the run's cost will be known: the program reports it, or its
    /// tokens are priced.
    fn cost_known(&self) -> bool {
        external::reports_cost(self.runtime) || self.price.is_some()
    }
}

type EventStream =
    Pin<Box<dyn Stream<Item = std::result::Result<StreamEvent, ProviderError>> + Send>>;

impl ExternalProgramProvider {
    fn failure(&self, message: impl Into<String>) -> ProviderError {
        ProviderError::Stream(message.into())
    }
}

/// The host's final-answer note: the grant cannot pay for another round.
fn host_wrap_up(request: &ChatRequest) -> Option<String> {
    let text = request.messages.last()?.text_content()?;
    text.starts_with("[Note from the host:")
        .then(|| text.to_string())
}

/// The work-log line that says how the run's cost is known: the program's
/// own report, a computation from its reported tokens (and at which
/// price), or that it is not known.
fn cost_line(
    runtime: AgentRuntime,
    model: &str,
    usage: &external::models::ExternalUsage,
    reported: Option<u64>,
    computed: Option<(u64, external::models::PriceSource)>,
) -> String {
    let dollars = |cost: u64| format!("${}.{:06}", cost / 1_000_000, cost % 1_000_000);
    match (reported, computed) {
        (Some(cost), _) => format!("[cost] {}, as the program reported\n", dollars(cost)),
        (None, Some((cost, source))) => format!(
            "[cost] {} computed from the reported tokens ({} input, of which {} cached and {} \
             written to the cache, and {} output) at {}; {} reports no cost of its own\n",
            dollars(cost),
            usage.input_tokens,
            usage.cached_input_tokens,
            usage.cache_write_tokens,
            usage.output_tokens,
            match source {
                external::models::PriceSource::Configured => {
                    format!("the configuration's `pricing` entry for {model}")
                }
                external::models::PriceSource::Pinned => format!(
                    "{model}'s list price as Axocoatl pinned it on {}",
                    external::models::PINNED_ON
                ),
            },
            external::models::program_name(runtime)
        ),
        (None, None) => format!(
            "[cost] not known: {} reported no cost, and {model} has no price in Axocoatl's \
             pinned table or the configuration's `pricing`; the reservation stays charged\n",
            external::models::program_name(runtime)
        ),
    }
}

/// The events of one finished run: the work log as reasoning, then the
/// usage the program reported (unless it overran the reservation) with its
/// cost (the program's own, or, for a program that reports none, its
/// tokens at `price`), then the answer, or the reason there is none. A
/// failed run that reported its usage settles to that usage; one that did
/// not keeps the reservation. A failed run whose model call an upstream
/// rejected (HTTP 401) through the route says first which stored
/// credential was rejected and how to store it again.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_events(
    runtime: AgentRuntime,
    model: &str,
    price: Option<(external::models::ListPrice, external::models::PriceSource)>,
    result: &ExternalActivationResult,
    routes: &RouteUse,
    stopped: Option<&str>,
    reserved: &ProviderExecutionBounds,
    stderr: &str,
) -> Vec<std::result::Result<StreamEvent, ProviderError>> {
    let mut events: Vec<std::result::Result<StreamEvent, ProviderError>> =
        external::work_log(runtime, model, result, routes.requests, stopped)
            .into_iter()
            .map(|delta| Ok(StreamEvent::ReasoningDelta { delta }))
            .collect();
    let provider = external::runtime_provider(runtime)
        .unwrap_or("external")
        .to_string();
    // The program's own cost, or its reported tokens at the model's price.
    let report = result.usage_report();
    let computed = report.and_then(|(usage, reported)| match (reported, price) {
        (None, Some((price, source))) => Some((price.cost_microunits(&usage), source)),
        _ => None,
    });
    if let Some((usage, reported)) = report {
        events.push(Ok(StreamEvent::ReasoningDelta {
            delta: cost_line(runtime, model, &usage, reported, computed),
        }));
    }
    let usage = report.map(|(usage, reported)| {
        (
            usage.input_tokens,
            usage.output_tokens,
            reported.or(computed.map(|(cost, _)| cost)),
        )
    });
    let overrun = usage.and_then(|(input, output, cost)| {
        let tokens = input.saturating_add(output);
        if tokens > reserved.token_limit {
            Some(format!(
                "the program reported {tokens} tokens, more than the {} its grant still allowed; \
                 the whole reservation stays charged",
                reserved.token_limit
            ))
        } else if cost.is_some_and(|cost| cost > reserved.cost_microunits) {
            Some(format!(
                "{} above the {} micro-dollars its grant still allowed; the whole reservation \
                 stays charged",
                if computed.is_some() {
                    "the cost computed from the program's reported tokens is"
                } else {
                    "the program reported a cost"
                },
                reserved.cost_microunits
            ))
        } else {
            None
        }
    });
    let reported = overrun.is_none() && result.usage_complete;
    if let (Some((input, output, cost)), true) = (usage, overrun.is_none()) {
        events.push(Ok(StreamEvent::UsageObservation(MeasuredTokenUsage {
            usage: TokenUsageStats::new(
                usize::try_from(input).unwrap_or(usize::MAX),
                usize::try_from(output).unwrap_or(usize::MAX),
            ),
            complete: result.usage_complete,
        })));
        if let Some(cost) = cost {
            events.push(Ok(StreamEvent::CostObservation {
                cost_microunits: cost,
            }));
        }
    }
    let failure = if let Some(reason) = stopped {
        Some(format!("{HOST_STOPPED_PROGRAM}{reason}"))
    } else if let Some(overrun) = overrun {
        Some(overrun)
    } else if !result.succeeded() {
        let mut reason = match (result.exit_code, result.final_answer.is_some()) {
            (Some(code), true) => format!("the program exited with status {code}"),
            (Some(code), false) => {
                format!("the program exited with status {code} and gave no answer")
            }
            (None, _) => "the program did not exit normally".to_string(),
        };
        if let Some(error) = result.last_error() {
            reason.push_str(": ");
            reason.push_str(&external::bound_text(error, 2048));
        }
        if !stderr.trim().is_empty() {
            let tail: String = stderr
                .chars()
                .rev()
                .take(1024)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            reason.push_str("; its error output ends: ");
            reason.push_str(tail.trim());
        }
        if let Some(name) = &routes.rejected_credential {
            reason = format!(
                "the model API rejected the stored credential {name} (HTTP 401 through the \
                 Session's route): {}. {reason}",
                crate::secret_store::store_again_hint(name)
            );
        }
        Some(reason)
    } else {
        None
    };
    match failure {
        Some(message) if reported => {
            events.push(Err(ProviderError::RefusedResponse { provider, message }))
        }
        Some(message) => events.push(Err(ProviderError::Stream(message))),
        None => {
            events.push(Ok(StreamEvent::TextDelta {
                delta: result.final_answer.clone().unwrap_or_default(),
            }));
            events.push(Ok(StreamEvent::Done {
                finish_reason: FinishReason::Stop,
            }));
        }
    }
    events
}

#[async_trait]
impl LlmProvider for ExternalProgramProvider {
    fn provider_id(&self) -> &str {
        &self.provider
    }
    fn model_id(&self) -> &str {
        &self.model
    }
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            streaming: true,
            ..Default::default()
        }
    }
    fn model_constraints_known(&self, _request: &ChatRequest) -> bool {
        false
    }
    /// Refused before anything is reserved when the grant has nothing left
    /// to spend or no invocation for a model request: a program's spending
    /// is known only from its own report (Codex reports none), so a zero
    /// spending ceiling cannot stand for a known zero charge.
    fn validate_request(&self, request: &ChatRequest) -> std::result::Result<(), ProviderError> {
        axocoatl_llm::validate_provider_request(request, &self.provider)?;
        let Some(allowance) = self.controller.agent_allowance(&self.activation) else {
            return Ok(());
        };
        let refusal = if allowance.cost_microunits == Some(0) {
            Some("the grant has no spending allowance left, and an external program's spending is known only from its own report")
        } else if allowance.invocations == Some(0) {
            Some("the grant has no invocation left for the program's model requests")
        } else if allowance.tokens == Some(0) {
            Some("the grant has no tokens left")
        } else {
            None
        };
        match refusal {
            Some(reason) => Err(ProviderError::BudgetExhausted {
                provider: self.provider.clone(),
                message: format!("the external program cannot run: {reason}"),
            }),
            None => Ok(()),
        }
    }
    /// The run reserves the tokens the grant still allows, and its spending:
    /// all of it when the run's cost will be known (the program reports it,
    /// or its tokens are priced), an equal share of it per activation left
    /// when it will not ([`external::cost_reservation`]).
    fn execution_bounds(&self, _request: &ChatRequest) -> Option<ProviderExecutionBounds> {
        let (allowance, activations_left) = {
            let state = self.controller.lock().ok()?;
            (
                state.agent_allowance(&self.activation)?,
                state.external_activations_left(&self.activation)?,
            )
        };
        Some(ProviderExecutionBounds {
            token_limit: allowance.tokens.unwrap_or(0).max(1),
            cost_microunits: external::cost_reservation(
                self.cost_known(),
                allowance.cost_microunits.unwrap_or(0),
                activations_left,
            ),
            response_bytes: RESPONSE_BYTES,
        })
    }
    /// There is no follow-up call: the run is the activation's only one.
    fn follow_up_execution_bounds(
        &self,
        _request: &ChatRequest,
        _added_prompt_tokens: u64,
    ) -> Option<ProviderExecutionBounds> {
        Some(ProviderExecutionBounds {
            token_limit: 0,
            cost_microunits: 0,
            response_bytes: 1,
        })
    }
    async fn chat(
        &self,
        _request: ChatRequest,
    ) -> std::result::Result<ChatResponse, ProviderError> {
        Err(ProviderError::InvalidRequest {
            provider: self.provider.clone(),
            message: "an external agent runs only through its streamed activation".into(),
        })
    }
    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> std::result::Result<EventStream, ProviderError> {
        if let Some(note) = host_wrap_up(&request) {
            return Err(ProviderError::BudgetExhausted {
                provider: self.provider.clone(),
                message: format!(
                    "the grant cannot pay for the external program run: {}",
                    external::bound_text(&note, 512)
                ),
            });
        }
        let outcome = self
            .controller
            .run_external_request(
                &self.activation,
                self.runtime,
                &self.model,
                external::prompt_text(&request.messages),
                None,
                &self.settings,
            )
            .await
            .map_err(|error| self.failure(error.to_string()))?;
        let events = run_events(
            self.runtime,
            &self.model,
            self.price,
            &outcome.result,
            &outcome.routes,
            outcome.stopped.as_deref(),
            &outcome.reserved,
            &outcome.stderr,
        );
        Ok(Box::pin(tokio_stream::iter(events)))
    }
}

/// Requests Stop of the owned process when the waiting caller goes away
/// before it ends; the spawned task still joins it and settles the lease.
struct StopOnDrop {
    cancellation: axocoatl_isolation::supervisor_transport::SupervisorCancellation,
    armed: bool,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.cancellation.cancel();
        }
    }
}

impl SessionDispatchController {
    /// Run `runtime` with `prompt` for `activation` and parse its output:
    /// the external activation's program run, for its provider and for
    /// `AxocoatlDaemon::run_external_activation`. The definition bound to the
    /// activation must name exactly this runtime and model, and the
    /// activation's admitted model call must be open: its reservation (what
    /// the grant still allowed) is what the run may spend.
    pub(crate) async fn run_external_request(
        &self,
        activation: &ActivationRef,
        runtime: AgentRuntime,
        model: &str,
        prompt: String,
        timeout_ms: Option<u64>,
        settings: &ExternalSettings,
    ) -> Result<ExternalOutcome> {
        let (reserved, credential, authority) = {
            let state = self.lock()?;
            let bound = state
                .bound
                .get(&activation.activation_id)
                .filter(|bound| bound.activation == *activation)
                .ok_or_else(|| error("external activation has no current execution owner"))?;
            if external::runtime_for_provider(&bound.profile.provider) != Some(runtime)
                || bound.profile.model != model
            {
                return Err(error(
                    "the external program differs from the activation's admitted definition",
                ));
            }
            // Which credential the admitted definition's route sends (Codex:
            // an API key, or a ChatGPT sign-in).
            let credential = external::ExternalCredential::for_provider(&bound.profile.provider);
            // The run's one admitted model call holds the reservation: what
            // the grant allowed when the call was admitted.
            if state
                .authority
                .provider_usage(activation)
                .map_err(error)?
                .unsettled_calls
                == 0
            {
                return Err(error(
                    "an external program runs only inside its activation's admitted model call",
                ));
            }
            let reservation = state
                .authority
                .largest_provider_reservation(activation)
                .map_err(error)?
                .ok_or_else(|| error("the activation's model call has no reservation"))?;
            // The Session's egress, which knows the route its model calls
            // take.
            let authority = bound
                .repository
                .as_ref()
                .and_then(|repository| state.repository_owners.get(repository.reference()))
                .and_then(|owner| owner.sandbox().egress_authority());
            (
                ProviderExecutionBounds {
                    token_limit: reservation.tokens,
                    cost_microunits: reservation.cost_microunits,
                    response_bytes: RESPONSE_BYTES,
                },
                credential,
                authority,
            )
        };
        if prompt.len() > external::MAX_PROMPT_BYTES {
            return Err(error(format!(
                "the external agent's prompt is {} bytes, more than {}",
                prompt.len(),
                external::MAX_PROMPT_BYTES
            )));
        }
        // The tools the provider runs for the program stay off unless the
        // route serving its model API lets such requests through (a loadout
        // route with `provider_fetch: allow`): otherwise the route would
        // refuse them, and the program would spend a turn on the refusal.
        let hosted = external::HostedTools::for_route(
            external::model_api_host(runtime, credential).and_then(|host| {
                authority
                    .as_ref()
                    .and_then(|authority| authority.refuses_provider_fetch(host, 443))
            }),
        );
        let mut argv =
            external::command_argv_for(runtime, credential, model, hosted).map_err(error)?;
        if runtime == AgentRuntime::ClaudeCode && reserved.cost_microunits > 0 {
            // The program's own spending stop, at what the grant still allows.
            argv.extend(external::claude_code::budget_args(reserved.cost_microunits));
        }
        #[cfg(test)]
        if let Some(adjust) = &settings.adjust_argv {
            argv = adjust(argv);
        }
        let run = self
            .run_external_program(
                activation,
                ExternalProgram {
                    argv,
                    stdin: prompt.into_bytes(),
                    timeout_ms,
                },
                settings,
            )
            .await?;
        let mut result = external::parse_output(runtime, &run.stdout).map_err(error)?;
        result.exit_code = run.exit_code();
        if let Some(reason) = &run.stopped {
            result.items.push(ExternalItem::Error {
                message: format!("{HOST_STOPPED_PROGRAM}{reason}"),
            });
        }
        Ok(ExternalOutcome {
            result,
            routes: run.routes,
            stopped: run.stopped,
            stderr: run.stderr,
            reserved,
        })
    }

    /// Run one external program for `activation`: a supervised process in
    /// the Session container as the writer user, with this activation's
    /// egress credential, while its admitted model call is open. Counts the
    /// credential's allowed route requests and stops the program when they
    /// reach the invocations the grant still allows, at the activation's
    /// wall clock (its grant's expiry), when the activation is stopped, or
    /// when it has stopped responding ([`StallWatch`]). Its stdin is the
    /// prompt and then the end of input: the supervisor closes the pipe once
    /// the prompt is delivered, so the program never waits on it.
    pub(crate) async fn run_external_program(
        &self,
        activation: &ActivationRef,
        program: ExternalProgram,
        settings: &ExternalSettings,
    ) -> Result<ExternalRun> {
        let (owner, reference, control, agent, expires_at_ms, route_allowance) = {
            let state = self.lock()?;
            state.execution_admission()?;
            state.current(activation)?;
            let bound = state
                .bound
                .get(&activation.activation_id)
                .filter(|bound| bound.activation == *activation && !bound.control.is_cancelled())
                .cloned()
                .ok_or_else(|| error("external activation has no current execution owner"))?;
            if external::runtime_for_provider(&bound.profile.provider).is_none() {
                return Err(error("only an external definition runs a program"));
            }
            let usage = state.authority.provider_usage(activation).map_err(error)?;
            if usage.unsettled_calls == 0 {
                return Err(error(
                    "an external program runs only inside its activation's admitted model call",
                ));
            }
            let reference = bound
                .repository
                .as_ref()
                .ok_or_else(|| error("external activation has no repository"))?
                .reference()
                .clone();
            let owner = state
                .repository_owners
                .get(&reference)
                .cloned()
                .ok_or_else(|| error("external activation's repository has no live owner"))?;
            repository::validate_retained_repository(&state, &owner, &reference)?;
            owner.validate_dispatch_resource().map_err(error)?;
            let grant = state
                .authority
                .grant_status(bound.grant.grant_id.as_str())
                .map_err(error)?;
            let allowance = state
                .agent_allowance(activation)
                .and_then(|allowance| allowance.invocations)
                .unwrap_or(0);
            (
                owner,
                reference,
                bound.control.clone(),
                bound.profile.definition.clone(),
                grant.policy.expires_at_ms,
                allowance,
            )
        };
        if route_allowance == 0 {
            return Err(error(
                "the grant allows no more invocations, so the program could make no model request",
            ));
        }
        let mut lease = tokio::select! {
            lease = owner.queued_execution_lease() => lease.map_err(error)?,
            _ = control.cancelled() => return Err(error("the activation stopped before its program started")),
        };
        let now = now_ms()?;
        if expires_at_ms <= now {
            return Err(error(
                "the activation's grant expired before its program started",
            ));
        }
        let timeout_ms = (expires_at_ms - now)
            .min(program.timeout_ms.unwrap_or(u64::MAX))
            .clamp(1, axocoatl_exec::protocol::MAX_TIMEOUT_MS);
        let request = ExecRequest {
            protocol: axocoatl_exec::protocol::PROTOCOL_VERSION,
            invocation_id: format!("external:{}", activation.activation_id.as_str()),
            // In the checkout, as the native shell runs (`cd` to the root,
            // a positional argument, never shell source).
            argv: ["sh", "-c", "cd \"$1\" && shift && exec \"$@\"", "sh"]
                .iter()
                .map(|arg| (*arg).to_string())
                .chain(std::iter::once(owner.root().to_string_lossy().into_owned()))
                .chain(program.argv)
                .collect(),
            timeout_ms,
            stdout_bytes: external::MAX_READ_BACK_BYTES + 4096,
            stderr_bytes: STDERR_BYTES,
            stdin: Some(StdinDescriptor::for_bytes(&program.stdin).map_err(error)?),
            write_restriction: None,
        };
        request.validate().map_err(error)?;
        // External programs talk to their model only through the Session's
        // routes; without the decision point they would have no way out but
        // an unrecorded one, so they do not run.
        let authority = lease.sandbox().egress_authority().ok_or_else(|| {
            error("an external agent runs only in a Session under network: egress")
        })?;
        let mut spec = GrantSpec::new(GrantKind::Agent);
        spec.activation_id = Some(activation.activation_id.as_str().to_string());
        spec.node_id = Some(activation.node_id.as_str().to_string());
        spec.agent = Some(agent);
        spec.process = Some(request.invocation_id.clone());
        let grant = authority.grant(spec).await.map_err(error)?;
        let token = grant.token_tag.clone();
        let command = lease
            .sandbox()
            .prepare_supervised_command_as(
                request.clone(),
                Some(program.stdin),
                ProcessEnv {
                    env_file: grant.env_file.as_deref(),
                },
                ExecIdentity::Writer,
            )
            .await
            .map_err(error)?;
        if command.request() != &request {
            return Err(error("supervisor changed the external program's request"));
        }
        lease.bind_supervised_command(&command).map_err(error)?;
        let cancellation = command.cancellation();
        let (running, ticket) = {
            let state = self.lock()?;
            state.execution_admission()?;
            state.current(activation)?;
            repository::validate_retained_repository(&state, &owner, &reference)?;
            let ticket = state.acquire_execution_ticket(self)?;
            lease.mark_dispatched().map_err(error)?;
            let running = command.dispatch().map_err(error)?;
            (running, ticket)
        };
        // No await between dispatch and handing the process to its owner.
        let controller = self.clone();
        let task = tokio::spawn(async move {
            let _ticket = ticket;
            // The credential ends when its process is settled.
            let _grant = grant;
            finish_external(controller, lease, running).await
        });
        let mut task = task;
        let mut guard = StopOnDrop {
            cancellation: cancellation.clone(),
            armed: true,
        };
        let source = settings.source.clone().unwrap_or_else(|| {
            Arc::new(RecordSource {
                controller: self.clone(),
            })
        });
        let mut meter = RouteMeter::new(source, token);
        let mut stopped = None;
        // From its dispatch: a program that never makes a request is one
        // that has stopped responding too.
        let mut watch = StallWatch::new(settings.idle_limit, Instant::now());
        let mut ticker = tokio::time::interval(settings.meter_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let execution = loop {
            tokio::select! {
                joined = &mut task => {
                    guard.armed = false;
                    break joined.map_err(|failure| {
                        error(format!("the external program's owner task was lost: {failure}"))
                    })??;
                }
                _ = ticker.tick() => {
                    match meter.poll() {
                        Ok(requests) if requests > route_allowance && stopped.is_none() => {
                            stopped = Some(format!(
                                "it made {requests} model requests and its grant allowed {route_allowance}"
                            ));
                            cancellation.cancel();
                        }
                        Ok(requests) => {
                            if let Some(limit) = watch
                                .observe(meter.progress(), Instant::now())
                                .filter(|_| stopped.is_none())
                            {
                                stopped = Some(stall_reason(limit, requests));
                                cancellation.cancel();
                            }
                        }
                        Err(failure) if stopped.is_none() => {
                            // Unmetered requests cannot run on.
                            stopped = Some(format!("its model requests could not be counted: {failure}"));
                            cancellation.cancel();
                        }
                        Err(_) => {}
                    }
                }
                _ = control.cancelled(), if stopped.is_none() => {
                    stopped = Some("the activation was stopped".into());
                    cancellation.cancel();
                }
            }
        };
        let routes = RouteUse {
            requests: meter.poll().unwrap_or(meter.allowed),
            rejected_credential: meter.rejected_credential().map(str::to_string),
        };
        let ServerMessage::Finished {
            outcome,
            stdout,
            stderr,
            ..
        } = execution.result()
        else {
            return Err(error("the external program has no terminal observation"));
        };
        execution
            .result()
            .validate_for(execution.request())
            .map_err(error)?;
        let stdout = stdout
            .retained_bytes(execution.request().stdout_bytes)
            .map_err(error)?;
        let stderr = String::from_utf8_lossy(
            &stderr
                .retained_bytes(execution.request().stderr_bytes)
                .map_err(error)?,
        )
        .into_owned();
        if matches!(outcome, ProcessOutcome::TimedOut) && stopped.is_none() {
            stopped = Some("it reached the activation's time limit".into());
        }
        if let ProcessOutcome::LaunchFailed { message } | ProcessOutcome::Failed { message } =
            outcome
        {
            return Err(error(format!(
                "the external program could not run: {message}"
            )));
        }
        Ok(ExternalRun {
            stdout,
            stderr,
            outcome: outcome.clone(),
            routes,
            stopped,
        })
    }
}

/// Join the supervised process (Stop is requested when the activation is
/// cancelled) and settle the repository lease with its exact proof.
async fn finish_external(
    controller: SessionDispatchController,
    lease: crate::bootstrap::session_repository::SessionRepositoryExecutionLease,
    running: RunningSupervisedCommand,
) -> Result<SupervisedExecution> {
    let execution = running.finish().await;
    let settlement = execution
        .as_ref()
        .ok()
        .and_then(SupervisedExecution::settlement);
    let released = match settlement {
        Some(proof) => lease.settle_supervised(proof).map_err(error),
        None => {
            drop(lease);
            Err(error(
                "external program supervision did not prove process settlement",
            ))
        }
    };
    if let Err(failure) = &released {
        if let Ok(mut state) = controller.lock() {
            let _ = state.fail_closed::<()>(Err(error(failure)));
        }
    }
    released?;
    execution.map_err(error)
}

#[cfg(test)]
impl SessionDispatchController {
    /// The text and reasoning deltas recorded in `activation`'s stream.
    pub(crate) fn activation_stream_for_test(&self, activation: &ActivationRef) -> Vec<String> {
        use axocoatl_session::execution_content::ActivationStreamPayload;
        let state = self.lock().unwrap();
        let snapshot = state.canonical.snapshot(&activation.turn_id).unwrap();
        state
            .content
            .activation_stream(&snapshot, activation)
            .unwrap()
            .into_iter()
            .filter_map(|view| match view.content.payload {
                ActivationStreamPayload::Text { delta }
                | ActivationStreamPayload::ReasoningSummary { delta } => Some(delta),
                _ => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Events(Mutex<Vec<NetworkEvent>>);

    impl RouteRequestSource for Events {
        fn events_after(
            &self,
            after: Option<u64>,
            limit: usize,
        ) -> std::result::Result<Vec<(u64, NetworkEvent)>, String> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .iter()
                .enumerate()
                .map(|(index, event)| (index as u64 + 1, event.clone()))
                .filter(|(seq, _)| after.is_none_or(|after| *seq > after))
                .take(limit)
                .collect())
        }
    }

    fn open(conn: &str, token: &str) -> NetworkEvent {
        serde_json::from_value(serde_json::json!({
            "kind": "open", "conn": conn, "decision": "allow", "host": "api.anthropic.com",
            "port": 443, "conn_kind": "connect", "token": token
        }))
        .unwrap()
    }

    fn request(conn: &str, decision: &str) -> NetworkEvent {
        serde_json::from_value(serde_json::json!({
            "kind": "request", "conn": conn, "seq_in_conn": 1, "method": "POST",
            "path": "/v1/messages", "host": "api.anthropic.com", "decision": decision
        }))
        .unwrap()
    }

    #[test]
    fn the_meter_counts_allowed_route_requests_of_one_credential_only() {
        let events = Arc::new(Events(Mutex::new(vec![
            open("g1:1", "mine"),
            open("g1:2", "other"),
            request("g1:1", "allow"),
            request("g1:2", "allow"),
            request("g1:1", "deny"),
        ])));
        let mut meter = RouteMeter::new(events.clone(), "mine");
        assert_eq!(meter.poll().unwrap(), 1);
        events.0.lock().unwrap().push(request("g1:1", "allow"));
        events.0.lock().unwrap().push(open("g1:3", "mine"));
        events.0.lock().unwrap().push(request("g1:3", "allow"));
        assert_eq!(meter.poll().unwrap(), 3);
        assert_eq!(meter.poll().unwrap(), 3);
    }

    fn credentialed(conn: &str, seq: u64, credential: &str) -> NetworkEvent {
        serde_json::from_value(serde_json::json!({
            "kind": "request", "conn": conn, "seq_in_conn": seq, "method": "POST",
            "path": "/v1/messages", "host": "api.anthropic.com", "decision": "allow",
            "rule": "route#0.rules[0]", "credential": credential
        }))
        .unwrap()
    }

    fn response(conn: &str, seq: u64, status: u16) -> NetworkEvent {
        serde_json::from_value(serde_json::json!({
            "kind": "response", "conn": conn, "seq_in_conn": seq, "status": status,
            "up": 100, "down": 60, "ms": 12, "outcome": "completed"
        }))
        .unwrap()
    }

    /// A 401 to one of the run's own credentialed requests names that
    /// stored credential; a 401 on another credential's connection, or any
    /// other status, does not.
    #[test]
    fn the_meter_names_the_stored_credential_an_upstream_rejected() {
        let events = Arc::new(Events(Mutex::new(vec![
            open("g1:1", "mine"),
            open("g1:2", "other"),
            credentialed("g1:1", 1, "claude-code-oauth"),
            response("g1:1", 1, 429),
            credentialed("g1:2", 1, "someone-else"),
            response("g1:2", 1, 401),
        ])));
        let mut meter = RouteMeter::new(events.clone(), "mine");
        assert_eq!(meter.poll().unwrap(), 1);
        assert_eq!(meter.rejected_credential(), None);
        events.0.lock().unwrap().extend([
            credentialed("g1:1", 2, "claude-code-oauth"),
            response("g1:1", 2, 401),
        ]);
        assert_eq!(meter.poll().unwrap(), 2);
        assert_eq!(meter.rejected_credential(), Some("claude-code-oauth"));
    }

    /// A run whose model call was answered 401 through the route says
    /// first that the stored credential was rejected and how to store it
    /// again, without the value.
    #[test]
    fn a_rejected_credential_is_named_with_how_to_store_it_again() {
        let routes = RouteUse {
            requests: 2,
            rejected_credential: Some("claude-code-oauth".into()),
        };
        let events = run_events(
            AgentRuntime::ClaudeCode,
            "m",
            None,
            &claude(None, Some((0, 0, Some(0))), 1),
            &routes,
            None,
            &bounds(1000, 0),
            "",
        );
        let seen = kinds(&events);
        let refused = seen.last().unwrap();
        assert!(
            refused.starts_with(
                "refused:the model API rejected the stored credential claude-code-oauth (HTTP \
                 401 through the Session's route): connect again with `axocoatl connect \
                 claude-code`, which runs `claude setup-token`"
            ),
            "{refused}"
        );
        assert!(refused.contains("sk-ant-oat01-"), "{refused}");
        assert!(
            refused.contains("the program exited with status 1 and gave no answer"),
            "{refused}"
        );
        // A run that finished is not blamed on an earlier 401.
        let events = run_events(
            AgentRuntime::ClaudeCode,
            "m",
            None,
            &claude(Some("Done."), Some((10, 2, Some(5))), 0),
            &routes,
            None,
            &bounds(1000, 100),
            "",
        );
        assert_eq!(kinds(&events).last().unwrap(), "done");
    }

    fn close(conn: &str) -> NetworkEvent {
        serde_json::from_value(serde_json::json!({
            "kind": "close", "conn": conn, "up": 10, "down": 20, "ms": 30, "outcome": "closed"
        }))
        .unwrap()
    }

    /// The meter's progress is the credential's own model traffic: each
    /// allowed request, each response that ended, and what is still in
    /// flight. A refused request, another credential's traffic and a closed
    /// connection's unanswered request are none of it.
    #[test]
    fn the_meter_reports_requests_answered_and_in_flight() {
        let events = Arc::new(Events(Mutex::new(vec![
            open("g1:1", "mine"),
            open("g1:2", "other"),
        ])));
        let mut meter = RouteMeter::new(events.clone(), "mine");
        meter.poll().unwrap();
        assert_eq!(meter.progress(), RouteProgress::default());
        let push = |event| events.0.lock().unwrap().push(event);
        push(credentialed("g1:1", 1, "claude-code-oauth"));
        push(credentialed("g1:2", 1, "someone-else"));
        push(request("g1:1", "deny"));
        meter.poll().unwrap();
        assert_eq!(
            meter.progress(),
            RouteProgress {
                requests: 1,
                answered: 0,
                in_flight: 1
            }
        );
        // Another credential's response answers nothing of this one's.
        push(response("g1:2", 1, 200));
        meter.poll().unwrap();
        assert_eq!(meter.progress().in_flight, 1);
        push(response("g1:1", 1, 200));
        push(credentialed("g1:1", 2, "claude-code-oauth"));
        meter.poll().unwrap();
        assert_eq!(
            meter.progress(),
            RouteProgress {
                requests: 2,
                answered: 1,
                in_flight: 1
            }
        );
        // The connection closed under the second request: nothing awaits it.
        push(close("g1:1"));
        meter.poll().unwrap();
        assert_eq!(
            meter.progress(),
            RouteProgress {
                requests: 2,
                answered: 1,
                in_flight: 0
            }
        );
    }

    /// The watch stops a program only after its model traffic has stood
    /// still, with nothing in flight, for the whole limit: every new request
    /// and every answered one starts the count again, a response that takes
    /// longer than the limit (a slow model) never trips it, and with no
    /// limit nothing ever does.
    #[test]
    fn the_watch_trips_only_after_the_limit_without_model_traffic() {
        let limit = Duration::from_secs(900);
        let start = Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        let progress = |requests, answered, in_flight| RouteProgress {
            requests,
            answered,
            in_flight,
        };
        // A program that never makes a request is stopped at the limit.
        let mut watch = StallWatch::new(Some(limit), start);
        assert_eq!(watch.observe(progress(0, 0, 0), at(899)), None);
        assert_eq!(watch.observe(progress(0, 0, 0), at(900)), Some(limit));
        // A live program: a request every ten minutes for an hour, each
        // gap under the limit, is never stopped.
        let mut watch = StallWatch::new(Some(limit), start);
        for step in 1..=6_u64 {
            assert_eq!(
                watch.observe(progress(step - 1, step - 1, 0), at(step * 600 - 1)),
                None,
                "{step}"
            );
            assert_eq!(
                watch.observe(progress(step, step, 0), at(step * 600)),
                None,
                "{step}"
            );
        }
        // A slow model response: one request in flight for an hour.
        let mut watch = StallWatch::new(Some(limit), start);
        for minute in 0..60 {
            assert_eq!(
                watch.observe(progress(1, 0, 1), at(minute * 60)),
                None,
                "{minute}"
            );
        }
        // Its end starts the count: the limit runs from the answer.
        assert_eq!(watch.observe(progress(1, 1, 0), at(3600)), None);
        assert_eq!(watch.observe(progress(1, 1, 0), at(3600 + 899)), None);
        assert_eq!(
            watch.observe(progress(1, 1, 0), at(3600 + 900)),
            Some(limit)
        );
        // The 1.5.0 run: eight requests in its first 135 seconds, then none.
        let mut watch = StallWatch::new(Some(limit), start);
        assert_eq!(watch.observe(progress(8, 8, 0), at(135)), None);
        assert_eq!(watch.observe(progress(8, 8, 0), at(586)), None);
        assert_eq!(watch.observe(progress(8, 8, 0), at(135 + 899)), None);
        assert_eq!(watch.observe(progress(8, 8, 0), at(135 + 900)), Some(limit));
        // Off: never.
        let mut watch = StallWatch::new(None, start);
        assert_eq!(watch.observe(progress(0, 0, 0), at(86_400)), None);
    }

    /// A stall is its own failure: the activation's recorded line classifies
    /// as `writer_unresponsive` (never a provider error the host would run
    /// again), whether the program had reported its usage or not, and no
    /// other host stop does.
    #[test]
    fn a_stalled_program_fails_as_an_unresponsive_writer() {
        use axocoatl_session::execution_content::classify_activation_failure;
        use axocoatl_session::failure_class::classify_failure_text;
        use axocoatl_session::run_outcome::FailureClass;
        let reason = stall_reason(DEFAULT_IDLE_LIMIT, 8);
        assert_eq!(
            reason,
            "the writer stopped responding: its program made no model request, and awaited no \
             response, for 15m (run.writer_idle_timeout), after 8 model requests"
        );
        assert!(stall_reason(Duration::from_secs(150), 1).contains("for 2m 30s"));
        assert!(stall_reason(Duration::from_secs(150), 1).ends_with("after 1 model request"));
        assert!(stall_reason(Duration::from_millis(500), 0).contains("for 500ms"));
        assert!(stall_reason(Duration::from_secs(45), 0).contains("for 45s"));
        let line = |events: Vec<std::result::Result<StreamEvent, ProviderError>>| {
            let error = events.into_iter().last().unwrap().unwrap_err();
            format!("Activation failed: LLM provider error: {error}")
        };
        // Killed before its result: no usage report.
        let unreported = line(run_events(
            AgentRuntime::ClaudeCode,
            "m",
            None,
            &claude(None, None, 143),
            &requests(8),
            Some(&reason),
            &bounds(1000, 0),
            "",
        ));
        // Stopped after it printed its result and would not exit.
        let reported = line(run_events(
            AgentRuntime::ClaudeCode,
            "m",
            None,
            &claude(Some("Done."), Some((10, 2, Some(5))), 0),
            &requests(8),
            Some(&reason),
            &bounds(1000, 100),
            "",
        ));
        assert!(reported.contains("returned a response that was refused"));
        for text in [&unreported, &reported] {
            assert!(text.contains("Axocoatl stopped the program: the writer stopped responding"));
            let view = classify_activation_failure(text).unwrap();
            assert_eq!(view.class, "writer_unresponsive", "{text}");
            assert!(view.explanation.contains("run.writer_idle_timeout"));
            assert_eq!(
                classify_failure_text(text),
                FailureClass::WriterUnresponsive
            );
            assert!(crate::provider_retry::transient_failure_of_text(text).is_none());
        }
        // The grant's request limit is another stop.
        let other = line(run_events(
            AgentRuntime::ClaudeCode,
            "m",
            None,
            &claude(None, None, 143),
            &requests(5),
            Some("it made 5 model requests and its grant allowed 4"),
            &bounds(1000, 0),
            "",
        ));
        assert_ne!(
            classify_failure_text(&other),
            FailureClass::WriterUnresponsive
        );
    }

    fn requests(requests: u64) -> RouteUse {
        RouteUse {
            requests,
            rejected_credential: None,
        }
    }

    fn bounds(tokens: u64, cost: u64) -> ProviderExecutionBounds {
        ProviderExecutionBounds {
            token_limit: tokens,
            cost_microunits: cost,
            response_bytes: RESPONSE_BYTES,
        }
    }

    fn claude(
        answer: Option<&str>,
        usage: Option<(u64, u64, Option<u64>)>,
        exit: i32,
    ) -> ExternalActivationResult {
        let mut items = vec![ExternalItem::ToolCall {
            name: "Bash".into(),
            arguments: "ls".into(),
        }];
        if let Some(answer) = answer {
            items.push(ExternalItem::AssistantText {
                text: answer.into(),
            });
        }
        if let Some((input_tokens, output_tokens, cost_microunits)) = usage {
            items.push(ExternalItem::Usage {
                input_tokens,
                output_tokens,
                cost_microunits,
                cached_input_tokens: 0,
                cache_write_tokens: 0,
            });
        }
        ExternalActivationResult {
            final_answer: answer.map(str::to_string),
            items,
            exit_code: Some(exit),
            usage_complete: usage.is_some(),
        }
    }

    fn kinds(events: &[std::result::Result<StreamEvent, ProviderError>]) -> Vec<String> {
        events
            .iter()
            .map(|event| match event {
                Ok(StreamEvent::ReasoningDelta { .. }) => "log".into(),
                Ok(StreamEvent::TextDelta { delta }) => format!("text:{delta}"),
                Ok(StreamEvent::UsageObservation(usage)) => format!(
                    "usage:{}+{}:{}",
                    usage.usage.input_tokens, usage.usage.output_tokens, usage.complete
                ),
                Ok(StreamEvent::CostObservation { cost_microunits }) => {
                    format!("cost:{cost_microunits}")
                }
                Ok(StreamEvent::Done { .. }) => "done".into(),
                Ok(_) => "other".into(),
                Err(ProviderError::RefusedResponse { message, .. }) => format!("refused:{message}"),
                Err(error) => format!("error:{error}"),
            })
            .filter(|kind| kind != "log")
            .collect()
    }

    #[test]
    fn a_finished_run_settles_to_its_report_and_answers_with_its_final_text() {
        let events = run_events(
            AgentRuntime::ClaudeCode,
            "m",
            None,
            &claude(Some("Done."), Some((100, 20, Some(5000))), 0),
            &requests(2),
            None,
            &bounds(1000, 10_000),
            "",
        );
        assert_eq!(
            kinds(&events),
            ["usage:100+20:true", "cost:5000", "text:Done.", "done"]
        );
        assert!(
            matches!(&events[0], Ok(StreamEvent::ReasoningDelta { delta }) if delta.starts_with("[external agent]"))
        );
    }

    #[test]
    fn failures_settle_to_reported_usage_or_keep_the_reservation() {
        // Exited with an error after reporting usage: refused, settles to it.
        let events = run_events(
            AgentRuntime::ClaudeCode,
            "m",
            None,
            &claude(None, Some((10, 0, None)), 1),
            &requests(1),
            None,
            &bounds(1000, 0),
            "",
        );
        let seen = kinds(&events);
        assert_eq!(seen[0], "usage:10+0:true");
        assert!(seen[1].starts_with("refused:the program exited with status 1 and gave no answer"));
        // No usage report: the reservation stays charged.
        let events = run_events(
            AgentRuntime::Codex,
            "m",
            None,
            &claude(Some("half"), None, 137),
            &requests(1),
            None,
            &bounds(1000, 0),
            "killed by something\n",
        );
        let seen = kinds(&events);
        assert_eq!(seen.len(), 1);
        assert!(
            seen[0].starts_with("error:Streaming error: the program exited with status 137"),
            "{seen:?}"
        );
        // Stopped by the host: no answer, even with one printed.
        let events = run_events(
            AgentRuntime::ClaudeCode,
            "m",
            None,
            &claude(Some("answer"), Some((10, 1, None)), 0),
            &requests(5),
            Some("it made 5 model requests and its grant allowed 4"),
            &bounds(1000, 0),
            "",
        );
        assert!(kinds(&events)
            .last()
            .unwrap()
            .contains("Axocoatl stopped the program: it made 5"));
        // An overrun is never reported as settled usage.
        let events = run_events(
            AgentRuntime::ClaudeCode,
            "m",
            None,
            &claude(Some("answer"), Some((900, 200, Some(1))), 0),
            &requests(1),
            None,
            &bounds(1000, 10),
            "",
        );
        let seen = kinds(&events);
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(seen[0].contains("more than the 1000 its grant still allowed"));
    }

    #[test]
    fn only_a_run_whose_cost_will_not_be_known_reserves_a_share_of_the_cost() {
        use crate::external_agent::cost_reservation;
        // Claude Code reports its cost; a priced Codex model's is computed.
        assert_eq!(cost_reservation(true, 1_000_000, 3), 1_000_000);
        assert_eq!(cost_reservation(false, 1_000_000, 3), 333_333);
        // The second of three, after the first kept its share charged.
        assert_eq!(cost_reservation(false, 666_667, 2), 333_333);
        assert_eq!(cost_reservation(false, 666_666, 1), 666_666);
        // A share is never a zero charge for an unknown cost.
        assert_eq!(cost_reservation(false, 2, 3), 1);
        assert_eq!(cost_reservation(false, 0, 3), 0);
        assert_eq!(cost_reservation(false, 10, 0), 10);
    }

    /// Codex reports tokens but no cost: a priced model's run settles to
    /// its tokens at that price, says so in its work log, and a computed
    /// cost above what the grant allowed is an overrun like a reported one.
    /// A model without a price keeps its cost unknown.
    #[test]
    fn a_codex_run_settles_to_its_tokens_at_its_models_price() {
        use crate::external_agent::models::{computed_price, ExternalUsage};
        let price = computed_price(AgentRuntime::Codex, "gpt-5.5", None);
        let mut result = claude(Some("Done."), None, 0);
        result.items.push(ExternalItem::Usage {
            input_tokens: 4107,
            output_tokens: 60,
            cost_microunits: None,
            cached_input_tokens: 1000,
            cache_write_tokens: 0,
        });
        result.usage_complete = true;
        let expected = price.unwrap().0.cost_microunits(&ExternalUsage {
            input_tokens: 4107,
            cached_input_tokens: 1000,
            cache_write_tokens: 0,
            output_tokens: 60,
        });
        assert_eq!(expected, 17_835);
        let events = run_events(
            AgentRuntime::Codex,
            "gpt-5.5",
            price,
            &result,
            &requests(1),
            None,
            &bounds(1_000_000, 20_000),
            "",
        );
        assert_eq!(
            kinds(&events),
            ["usage:4107+60:true", "cost:17835", "text:Done.", "done"]
        );
        let log: String = events
            .iter()
            .filter_map(|event| match event {
                Ok(StreamEvent::ReasoningDelta { delta }) => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            log.contains(
                "[cost] $0.017835 computed from the reported tokens (4107 input, of which 1000 \
                 cached and 0 written to the cache, and 60 output) at gpt-5.5's list price as \
                 Axocoatl pinned it on 2026-10-08; Codex 0.160.1 reports no cost of its own"
            ),
            "{log}"
        );
        // Above what the grant still allowed: the reservation stays charged.
        let events = run_events(
            AgentRuntime::Codex,
            "gpt-5.5",
            price,
            &result,
            &requests(1),
            None,
            &bounds(1_000_000, 17_834),
            "",
        );
        let seen = kinds(&events);
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(
            seen[0].contains(
                "the cost computed from the program's reported tokens is above the 17834 \
                 micro-dollars"
            ),
            "{seen:?}"
        );
        // No price: tokens settle, the cost stays unknown.
        let events = run_events(
            AgentRuntime::Codex,
            "gpt-7",
            None,
            &result,
            &requests(1),
            None,
            &bounds(1_000_000, 20_000),
            "",
        );
        assert_eq!(kinds(&events), ["usage:4107+60:true", "text:Done.", "done"]);
        assert!(events.iter().any(|event| matches!(event,
            Ok(StreamEvent::ReasoningDelta { delta }) if delta.starts_with(
                "[cost] not known: Codex 0.160.1 reported no cost, and gpt-7 has no price"))));
    }

    #[test]
    fn the_hosts_final_answer_note_is_recognized() {
        let mut request = ChatRequest::simple("task");
        assert!(host_wrap_up(&request).is_none());
        request.messages.push(axocoatl_core::ChatMessage::user(
            "[Note from the host: the Session budget allows only 1 more model or tool call(s), so tools are no longer available.]",
        ));
        assert!(host_wrap_up(&request).is_some());
    }
}
