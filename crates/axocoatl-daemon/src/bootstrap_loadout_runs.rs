//! Loadouts and loadout runs on the live daemon: the registry of built-in
//! and user loadouts, run admission (Workspace, Session with the loadout's
//! sandbox binding, environment approval), the run record, JUnit and the
//! record bundle. Owner: workstream `core`.
//!
//! The registry is read on each request (no cache; the file set is small).
//! A run's record lives in `{data root}/loadout-runs/{run_id}/` and is never
//! evicted with its Session: it is the audit trail.
use super::*;
use crate::loadout::api::{
    LoadoutGraph, LoadoutGraphEdge, LoadoutGraphNode, LoadoutParamView, LoadoutSummary,
    LoadoutView, RunAccepted, RunEventsPage, RunPreflight, RunRequest, RunStatusView,
    ValidateLoadoutRequest, ValidateLoadoutResponse,
};
use crate::loadout::host::CheckLabel;
use crate::loadout::{RunContext, RunError, RunOptions};
use crate::SessionTeamEdit;
use axocoatl_config::loadout::{
    builtin_loadouts, load_user_loadouts, parse_loadout, resolve_loadout, AgentRuntime, CheckRun,
    Loadout, LoadoutError, LoadoutFile, LoadoutKind, LoadoutRole, LoadoutSource, ParamKind,
    ParamOr, USER_LOADOUT_DIR,
};
use axocoatl_session::record_bundle::{BundleHeader, RECORD_BUNDLE_SCHEMA};
use axocoatl_session::run_outcome::{
    exit_code, CheckResult, CheckState, GenerationObservation, LoadoutRef, ModelIdentity,
    NetworkSummary, NodeFailure, NodeObservation, NodeState, ReviewOutcome, RunOutcome, RunUsage,
    RunVerdict, RunWarning, ServedEndpoint, TurnObservation, TurnState,
};
use axocoatl_session::run_record::{
    RunEvent, RunManifest, RunRecordError, RunRecordStore, SessionLoadoutBinding,
    RUN_MANIFEST_SCHEMA,
};
use std::collections::BTreeMap;

/// Longest task a run accepts, in bytes.
pub const MAX_RUN_TASK_BYTES: usize = 64 * 1024;
/// Longest text `POST /api/loadouts/validate` accepts.
pub const MAX_VALIDATE_BYTES: usize = 128 * 1024;
/// Most bytes of a check's stdout or stderr kept in the Outcome.
const CHECK_TAIL_BYTES: usize = 4 * 1024;
/// Most bytes of a review round's findings kept in the Outcome.
const FINDINGS_TEXT_BYTES: usize = 24 * 1024;
/// Network-record events read per page.
const NETWORK_PAGE: usize = 1000;
/// Run events read per bundle page.
const RUN_EVENT_PAGE: usize = 1000;
/// How the session dispatch begins the output it keeps for an activation
/// that failed with an error (`session_dispatch_run.rs`): that output is the
/// failure's reason, unlike the partial answer kept for a stopped one.
const ACTIVATION_FAILED: &str = "Activation failed:";
/// Longest admission waits to observe the context an Ollama model is
/// loaded with (a load without a prompt, as the run's first call does).
const ADMISSION_CONTEXT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);

/// What the daemon keeps about loadout runs while it runs: the record store,
/// admissions by request id, which runs have a driver and which a person
/// asked to stop.
pub(crate) struct LoadoutRuns {
    store: Result<RunRecordStore, String>,
    /// `request_id` → the request's digest and what its admission returned.
    admitted: StdMutex<HashMap<String, (String, RunAccepted, RunContext)>>,
    /// Request ids being admitted now.
    admitting: StdMutex<HashSet<String>>,
    drivers: StdMutex<HashSet<String>>,
    stops: StdMutex<HashSet<String>>,
    /// Runs whose loadout has an e2e check, known before the run's manifest
    /// is written: the Session's first container already mounts
    /// `.e2e/cache` read-only.
    e2e_runs: StdMutex<HashSet<String>>,
    /// Session id → the Ollama versions that served its native calls, for
    /// the run's Outcome and receipt.
    ollama_served: StdMutex<HashMap<String, Arc<crate::session_dispatch::OllamaServedLog>>>,
    /// Session id → the OpenRouter endpoints that answered its native
    /// calls, for the run's Outcome, notes and receipt.
    openrouter_served: StdMutex<HashMap<String, Arc<crate::session_dispatch::OpenRouterServedLog>>>,
    /// Where a test's admission reads OpenRouter's model catalog.
    #[cfg(test)]
    pub(crate) openrouter_catalog: StdMutex<Option<String>>,
}

/// A request id being admitted, until the admission ends however it ends.
struct Admitting<'a> {
    runs: &'a LoadoutRuns,
    request_id: &'a str,
}

impl Drop for Admitting<'_> {
    fn drop(&mut self) {
        self.runs
            .admitting
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(self.request_id);
    }
}

impl LoadoutRuns {
    pub(crate) fn open(data_root: &SecureDir) -> Self {
        Self {
            store: RunRecordStore::open(data_root).map_err(|error| error.to_string()),
            admitted: StdMutex::new(HashMap::new()),
            admitting: StdMutex::new(HashSet::new()),
            drivers: StdMutex::new(HashSet::new()),
            stops: StdMutex::new(HashSet::new()),
            e2e_runs: StdMutex::new(HashSet::new()),
            ollama_served: StdMutex::new(HashMap::new()),
            openrouter_served: StdMutex::new(HashMap::new()),
            #[cfg(test)]
            openrouter_catalog: StdMutex::new(None),
        }
    }

    /// Where `session_id`'s native Ollama providers record the versions
    /// that served them.
    pub(crate) fn ollama_served(
        &self,
        session_id: &str,
    ) -> Arc<crate::session_dispatch::OllamaServedLog> {
        self.ollama_served
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .entry(session_id.to_owned())
            .or_default()
            .clone()
    }

    /// The Ollama versions that served `session_id`'s native calls, by
    /// model; empty when none did.
    pub(crate) fn ollama_versions(
        &self,
        session_id: &str,
    ) -> std::collections::BTreeMap<String, Vec<String>> {
        self.ollama_served
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(session_id)
            .map(|log| log.versions())
            .unwrap_or_default()
    }

    /// Forget what `session_id`'s native providers recorded (the Ollama
    /// versions and OpenRouter endpoints that served them) once the Session
    /// is closed or deleted, so the daemon holds them only for Sessions that
    /// exist. A run reads them when it writes its Outcome, before then; a
    /// Session opened again records anew.
    pub(crate) fn forget_served(&self, session_id: &str) {
        self.ollama_served
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(session_id);
        self.openrouter_served
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(session_id);
    }

    /// The Sessions whose served logs the daemon holds: (Ollama, OpenRouter).
    #[cfg(test)]
    pub(crate) fn served_sessions(&self) -> (usize, usize) {
        (
            self.ollama_served
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .len(),
            self.openrouter_served
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .len(),
        )
    }

    /// Where `session_id`'s native OpenRouter providers record the
    /// endpoints that answered them.
    pub(crate) fn openrouter_served(
        &self,
        session_id: &str,
    ) -> Arc<crate::session_dispatch::OpenRouterServedLog> {
        self.openrouter_served
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .entry(session_id.to_owned())
            .or_default()
            .clone()
    }

    /// The OpenRouter endpoints `session_id`'s native calls went to, by
    /// model, each with the calls it answered and those that moved away from
    /// it; empty when none did.
    pub(crate) fn openrouter_endpoints(
        &self,
        session_id: &str,
    ) -> std::collections::BTreeMap<String, Vec<ServedEndpoint>> {
        self.openrouter_served
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(session_id)
            .map(|log| {
                log.endpoints()
                    .into_iter()
                    .map(|(model, endpoints)| {
                        let endpoints = endpoints
                            .into_iter()
                            .map(|served| ServedEndpoint {
                                endpoint: served.endpoint,
                                provider: served.provider,
                                calls: served.calls,
                                moved: served.moved,
                            })
                            .collect();
                        (model, endpoints)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn store(&self) -> Result<&RunRecordStore, DaemonError> {
        self.store.as_ref().map_err(|error| {
            DaemonError::Session(format!("the loadout run record is unavailable: {error}"))
        })
    }
}

fn record_error(error: RunRecordError) -> DaemonError {
    match error {
        RunRecordError::NotFound(run) => DaemonError::NotFound(format!("no run {run}")),
        RunRecordError::Invalid(message) => DaemonError::InvalidRequest(message),
        RunRecordError::NotImplemented(what) => DaemonError::NotImplemented(what),
        other => DaemonError::Session(other.to_string()),
    }
}

fn run_error(error: RunError) -> DaemonError {
    match error {
        RunError::NotImplemented(what) => DaemonError::NotImplemented(what),
        RunError::Usage(message) => DaemonError::InvalidRequest(message),
        RunError::Busy(detail) => DaemonError::WorkspaceBusy(detail),
        other => DaemonError::Session(other.to_string()),
    }
}

fn now_ms() -> u64 {
    crate::loadout::driver::now_ms()
}

/// Why a run is refused on a data directory that still uses the 1.0 Session
/// format (one that holds Sessions, or that a daemon already used), and how
/// to upgrade it. A new data directory, and an existing one no daemon has
/// used yet that holds no Session, start in the native format by themselves.
pub(crate) const LEGACY_ROOT_REFUSAL: &str = "loadout runs need native Session history, and \
     this data directory still uses the 1.0 Session format. Stop Axocoatl, make a cold \
     backup of the data directory, run `axocoatl session upgrade --confirm` with the same \
     configuration and AXOCOATL_DATA_DIR, then start Axocoatl again";

/// One loadout as the registry lists it: usable, or why not.
struct RegistryEntry {
    loadout: Result<Loadout, LoadoutError>,
    path: Option<std::path::PathBuf>,
}

fn param_text<T: std::fmt::Display>(value: &ParamOr<T>) -> String {
    match value {
        ParamOr::Param { param } => format!("param {param}"),
        ParamOr::Value(value) => value.to_string(),
    }
}

/// [`param_text`] with the parameter's default, when `file` declares one.
fn param_text_in<T: std::fmt::Display>(file: &LoadoutFile, value: &ParamOr<T>) -> String {
    match value {
        ParamOr::Param { param } => match file
            .params
            .get(param)
            .and_then(|declared| declared.default.as_deref())
        {
            Some(default) => format!("param {param} (default {default})"),
            None => format!("param {param}"),
        },
        ParamOr::Value(_) => param_text(value),
    }
}

fn kind_name(kind: ParamKind) -> &'static str {
    match kind {
        ParamKind::Model => "model",
        ParamKind::Text => "text",
        ParamKind::Url => "url",
    }
}

/// The row of `GET /api/loadouts` for a usable loadout.
pub fn loadout_summary(loadout: &Loadout) -> LoadoutSummary {
    let file = &loadout.file;
    LoadoutSummary {
        id: file.id.clone(),
        version: file.version,
        name: file.name.clone(),
        description: file.description.clone(),
        kind: file.kind.to_string(),
        builtin: loadout.source == LoadoutSource::Builtin,
        opt_in: file.opt_in,
        digest: loadout.digest.clone(),
        params: file
            .params
            .iter()
            .map(|(name, param)| LoadoutParamView {
                name: name.clone(),
                kind: kind_name(param.kind).into(),
                required: param.required,
                default: param.default.clone(),
                description: param.description.clone(),
            })
            .collect(),
        warnings: loadout.warnings.clone(),
        error: None,
        path: match &loadout.source {
            LoadoutSource::Builtin => None,
            LoadoutSource::User { path } => Some(path.display().to_string()),
        },
    }
}

/// The row of a user loadout file that cannot be used.
fn invalid_summary(path: &std::path::Path, error: &LoadoutError) -> LoadoutSummary {
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("loadout")
        .to_string();
    LoadoutSummary {
        id: stem.clone(),
        version: 0,
        name: path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("loadout")
            .to_string(),
        description: String::new(),
        kind: String::new(),
        builtin: false,
        opt_in: false,
        digest: String::new(),
        params: Vec::new(),
        warnings: Vec::new(),
        error: Some(error.to_string()),
        path: Some(path.display().to_string()),
    }
}

fn role_name(role: LoadoutRole) -> &'static str {
    match role {
        LoadoutRole::Writer => "writer",
        LoadoutRole::Explorer => "explorer",
        LoadoutRole::Planner => "planner",
        LoadoutRole::Worker => "worker",
        LoadoutRole::Integrator => "integrator",
    }
}

fn check_run_text(run: &CheckRun) -> String {
    if let Some(argv) = &run.argv {
        argv.join(" ")
    } else if let Some(shell) = &run.shell {
        format!("sh -c {}", param_text(shell))
    } else if run.detected {
        "the repository's check command (or --check)".into()
    } else if let Some(e2e) = &run.e2e {
        format!(
            "e2e {} (model {})",
            e2e.args.join(" "),
            param_text(&e2e.model)
        )
    } else {
        "nothing".into()
    }
}

/// The display graph of a loadout: one node per Agent (an audit's worker as
/// its area workers), one per check, one for the reviewer; edges for
/// dependencies and the host's order (Agents → checks → review). Nothing in
/// it is executable.
pub fn loadout_graph(file: &LoadoutFile) -> LoadoutGraph {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    for agent in &file.agents {
        let area_workers = file.kind == LoadoutKind::Audit && agent.role == LoadoutRole::Worker;
        let mut detail = vec![param_text_in(file, &agent.model)];
        if agent.runtime != AgentRuntime::Native {
            detail.push(format!("runtime {}", agent.runtime.id()));
            if let Some(credential) = &agent.credential {
                detail.push(format!("credential {}", param_text_in(file, credential)));
            }
        } else {
            detail.push(format!("tools: {}", agent.tools.join(", ")));
        }
        detail.push(match &agent.writes {
            None => "writes: every path".into(),
            Some(paths) if paths.is_empty() => "read-only".into(),
            Some(paths) => format!("writes: {}", paths.join(", ")),
        });
        if area_workers {
            if let Some(audit) = &file.audit {
                detail.push(format!(
                    "{}-{} areas, one fresh read-only worker each, in parallel",
                    audit.min_areas, audit.max_areas
                ));
            }
        }
        nodes.push(LoadoutGraphNode {
            id: format!("agent:{}", agent.id),
            kind: if area_workers {
                "area_workers"
            } else {
                "agent"
            }
            .into(),
            label: format!("{} ({})", agent.id, role_name(agent.role)),
            detail,
        });
        for parent in &agent.depends_on {
            edges.push(LoadoutGraphEdge {
                from: format!("agent:{parent}"),
                to: format!("agent:{}", agent.id),
            });
        }
    }
    if file.kind == LoadoutKind::Audit {
        let id_of = |role: LoadoutRole| {
            file.agents
                .iter()
                .find(|agent| agent.role == role)
                .map(|agent| format!("agent:{}", agent.id))
        };
        if let (Some(planner), Some(worker), Some(integrator)) = (
            id_of(LoadoutRole::Planner),
            id_of(LoadoutRole::Worker),
            id_of(LoadoutRole::Integrator),
        ) {
            for (from, to) in [(planner, worker.clone()), (worker, integrator)] {
                if !edges.iter().any(|edge| edge.from == from && edge.to == to) {
                    edges.push(LoadoutGraphEdge { from, to });
                }
            }
        }
    }
    // The Agents no other Agent waits for hand their result to the host.
    let terminal: Vec<String> = file
        .agents
        .iter()
        .filter(|agent| {
            !file
                .agents
                .iter()
                .any(|other| other.depends_on.contains(&agent.id))
        })
        .filter(|agent| file.kind != LoadoutKind::Audit || agent.role == LoadoutRole::Integrator)
        .map(|agent| format!("agent:{}", agent.id))
        .collect();
    let mut tails = terminal.clone();
    for check in &file.checks {
        let id = format!("check:{}", check.name);
        nodes.push(LoadoutGraphNode {
            id: id.clone(),
            kind: "check".into(),
            label: check.name.clone(),
            detail: vec![
                check_run_text(&check.run),
                format!("timeout {}", check.timeout.as_deref().unwrap_or("3m")),
            ],
        });
        for from in &terminal {
            edges.push(LoadoutGraphEdge {
                from: from.clone(),
                to: id.clone(),
            });
        }
    }
    if !file.checks.is_empty() {
        tails = file
            .checks
            .iter()
            .map(|check| format!("check:{}", check.name))
            .collect();
    }
    if let Some(review) = &file.review {
        nodes.push(LoadoutGraphNode {
            id: "review".into(),
            kind: "review".into(),
            label: "reviewer".into(),
            detail: vec![
                param_text(&review.model),
                format!(
                    "{} round{}",
                    review.rounds,
                    if review.rounds == 1 { "" } else { "s" }
                ),
                format!("tools: {}", review.tools.join(", ")),
            ],
        });
        for from in tails {
            edges.push(LoadoutGraphEdge {
                from,
                to: "review".into(),
            });
        }
    }
    LoadoutGraph { nodes, edges }
}

/// Whether the loadout's findings make a run need attention.
fn fail_on_findings(file: &LoadoutFile) -> bool {
    file.qa.as_ref().is_some_and(|qa| qa.fail_on_findings)
        || file
            .audit
            .as_ref()
            .is_some_and(|audit| audit.fail_on_findings)
}

fn check_state(view: &axocoatl_session::turn_checks::TurnCheckView) -> CheckState {
    match view.state.as_str() {
        "passed" => CheckState::Passed,
        "failed" | "signalled" => CheckState::Failed,
        "timed_out" => CheckState::TimedOut,
        "unavailable" | "outcome_unknown" | "launch_failed" => CheckState::Unavailable,
        _ => CheckState::NotRun,
    }
}

fn tail(text: &str, bytes: usize) -> String {
    if text.len() <= bytes {
        return text.to_string();
    }
    let mut start = text.len() - bytes;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &text[start..])
}

fn head(text: &str, bytes: usize) -> String {
    if text.len() <= bytes {
        return text.to_string();
    }
    let mut end = bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

fn evidence_text(value: &crate::session_control_plane::EvidenceValue<String>) -> Option<String> {
    use crate::session_control_plane::EvidenceValue;
    match value {
        EvidenceValue::Available { value } | EvidenceValue::Truncated { value, .. } => {
            Some(value.clone())
        }
        _ => None,
    }
}

fn usage_of(value: &crate::session_control_plane::EvidenceValue<serde_json::Value>) -> RunUsage {
    use crate::session_control_plane::EvidenceValue;
    let EvidenceValue::Available { value } = value else {
        // Usage not recorded: neither its tokens nor its cost are known.
        return RunUsage {
            cost_known: false,
            unreported: vec![USAGE_NOT_RECORDED.into()],
            ..RunUsage::default()
        };
    };
    let (stats, complete) = match value.get("kind").and_then(|kind| kind.as_str()) {
        Some("measured") => (value.get("usage"), true),
        _ => (value.get("known_subtotal"), false),
    };
    let number = |key: &str| {
        stats
            .and_then(|stats| stats.get(key))
            .and_then(|value| value.as_u64())
            .unwrap_or(0)
    };
    RunUsage {
        input_tokens: number("input_tokens"),
        output_tokens: number("output_tokens"),
        cost_microunits: 0,
        complete,
        // The projection carries no cost: a call whose usage is not known
        // has no known cost either.
        cost_known: complete,
        cost_computed: false,
        retries: 0,
        unreported: if complete {
            Vec::new()
        } else {
            vec![USAGE_NOT_RECORDED.into()]
        },
    }
}

/// What the usage line says of an activation whose calls the run cannot
/// count one by one: its usage as the Session recorded it was not complete.
const USAGE_NOT_RECORDED: &str = "its usage as recorded";

fn node_state(state: &str) -> NodeState {
    match state {
        "unstarted" => NodeState::NeverStarted,
        "running" => NodeState::Running,
        "accepted" => NodeState::Accepted,
        "failed" => NodeState::Failed,
        "interrupted" => NodeState::Stopped,
        "superseded" => NodeState::Superseded,
        _ => NodeState::Blocked,
    }
}

/// How the run driver sees the state of a turn's control-plane projection.
fn turn_state(state: &str) -> TurnState {
    match state {
        "completed" => TurnState::Completed,
        "needs_attention" => TurnState::NeedsAttention,
        "cancelled" | "finished" => TurnState::Stopped,
        "running" => TurnState::Running,
        _ => TurnState::Failed,
    }
}

/// Why a turn that did not complete needs a person, when its record says in
/// words: the readiness of its required checks that failed, such as a
/// repository that could not be captured around them, and why; else its
/// current review that ended without a verdict, such as a reviewer whose
/// request did not fit its model's context, and why. A run ends its turn, so
/// the workbench's hint to Continue is left out.
fn attention_reason(
    view: &crate::session_control_plane::SessionTurnControlPlane,
) -> Option<String> {
    if turn_state(&view.state) == TurnState::Completed {
        return None;
    }
    let reason = match view
        .required_check_readiness
        .as_ref()
        .filter(|readiness| readiness.state == "failed")
    {
        Some(readiness) => &readiness.reason,
        None => {
            &view
                .required_review
                .as_ref()
                .filter(|review| review.state == "failed" && review.current)?
                .reason
        }
    };
    let reason: String = reason
        .split_inclusive(". ")
        .filter(|sentence| !sentence.contains("Continue"))
        .collect();
    let reason = reason.trim();
    (!reason.is_empty()).then(|| reason.to_owned())
}

/// How the Outcome names the model of a node whose retained definition has
/// `provider` and `model`, as [`crate::loadout::team_plan::model_identity`]
/// names a loadout's Agents. An external writer's retained definition names
/// its runtime as the provider (`claude-code`, `codex`); its identity is the
/// provider of the model API its program is configured to call
/// ([`axocoatl_config::loadout::AgentRuntime::model_provider`]: the route
/// Axocoatl adds for it, and the provider loadout validation holds the
/// writer's configured model to), the program's model and that runtime.
fn node_identity(provider: String, model: String) -> ModelIdentity {
    crate::external_agent::definition_identity(&provider, &model)
}

/// What the run driver observes of one turn's control-plane projection:
/// nodes and their generations (answers bounded to 64 KiB by the
/// projection), the required checks named by `checks`, the required review
/// with every round, and usage. `measured` is what each activation's
/// provider calls measured, by activation id
/// ([`AxocoatlDaemon::loadout_turn_provider_usage`]): it counts every
/// settled call, those of an activation that then failed included, where the
/// projection has only the usage attached to an accepted answer. An
/// activation it does not list keeps the projection's usage.
pub fn observation_from_control_plane(
    view: &crate::session_control_plane::SessionTurnControlPlane,
    checks: &[CheckLabel],
    reviewer_fallback: Option<&ModelIdentity>,
    measured: &HashMap<String, RunUsage>,
) -> TurnObservation {
    use crate::session_control_plane::{ControlPlaneActivationRef, EvidenceValue};
    let turn_stopped = turn_state(&view.state) == TurnState::Stopped;
    let helpers: HashMap<&str, &str> = view
        .edges
        .iter()
        .filter(|edge| edge.kind == "delegated_by")
        .map(|edge| {
            (
                edge.target.as_str(),
                match &edge.summary {
                    EvidenceValue::Available { value } => value.as_str(),
                    _ => "",
                },
            )
        })
        .collect();
    let mut usage = RunUsage {
        complete: true,
        cost_known: true,
        ..RunUsage::default()
    };
    let mut nodes = Vec::new();
    let mut reviewer_identity = None;
    for node in &view.nodes {
        let (role, provider, model) = match &node.definition {
            EvidenceValue::Available { value } => (
                match &value.role {
                    EvidenceValue::Available { value } => value.clone(),
                    _ => String::new(),
                },
                evidence_text(&value.provider).unwrap_or_default(),
                evidence_text(&value.model).unwrap_or_default(),
            ),
            _ => (String::new(), String::new(), String::new()),
        };
        let identity = node_identity(provider, model);
        // A program that reports tokens but no cost (Codex) has its cost
        // computed from them at its model's price: a known cost of such a
        // node is a computed one.
        let computes_cost = crate::external_agent::runtime_for_provider(&identity.runtime)
            .is_some_and(|runtime| !crate::external_agent::reports_cost(runtime));
        let (kind, slot_id, required) = match helpers.get(node.node_id.as_str()) {
            Some(template) => (
                "helper",
                if template.is_empty() {
                    node.label.clone()
                } else {
                    (*template).to_string()
                },
                false,
            ),
            None if role == "Worker" => ("reviewer", node.label.clone(), false),
            None => ("slot", node.label.clone(), true),
        };
        if kind == "reviewer" {
            reviewer_identity = Some(identity.clone());
        }
        let mut generations = Vec::new();
        for (index, activation) in node.activations.iter().enumerate() {
            let generation = match &activation.generation {
                EvidenceValue::Available { value } => *value,
                _ => index as u32 + 1,
            };
            let state = node_state(&activation.state);
            let activation_usage = match &activation.reference {
                ControlPlaneActivationRef::Exact { activation } => {
                    measured.get(activation.activation_id.as_str()).cloned()
                }
                ControlPlaneActivationRef::Legacy { .. } => None,
            }
            .unwrap_or_else(|| usage_of(&activation.usage));
            usage.input_tokens = usage
                .input_tokens
                .saturating_add(activation_usage.input_tokens);
            usage.output_tokens = usage
                .output_tokens
                .saturating_add(activation_usage.output_tokens);
            if !matches!(state, NodeState::NeverStarted | NodeState::Running) {
                usage.complete &= activation_usage.complete;
                usage.cost_known &= activation_usage.cost_known;
                // Which calls did not report, by Agent and generation.
                if !activation_usage.complete || !activation_usage.cost_known {
                    usage.unreported.extend(
                        activation_usage.unreported.iter().map(|what| {
                            format!("{} (generation {generation}): {what}", node.label)
                        }),
                    );
                }
            }
            if computes_cost
                && activation_usage.cost_known
                && (activation_usage.cost_microunits > 0
                    || activation_usage.input_tokens > 0
                    || activation_usage.output_tokens > 0)
            {
                usage.cost_computed = true;
            }
            // An empty recorded reason says nothing: it is no reason. Nor is
            // the activation's own partial answer. An activation that ends
            // without an accepted answer fails with its reserved output as
            // the evidence, which the projection shows as the reason: for an
            // error that output is `Activation failed: <error>`
            // (`session_dispatch_run.rs`), a real reason; for a stop it is
            // the answer as far as the model had written it, which says
            // nothing about why it ended.
            let reason = evidence_text(&activation.reason)
                .filter(|reason| !reason.trim().is_empty())
                .filter(|reason| {
                    reason.starts_with(ACTIVATION_FAILED)
                        || !activation
                            .partial_outputs
                            .iter()
                            .any(|output| output.text == *reason)
                });
            let failure = matches!(
                state,
                NodeState::Failed | NodeState::Stopped | NodeState::Blocked
            )
            .then(|| {
                // Without a reason of its own, a node of a turn that was
                // stopped ended because of the stop.
                let stopped = state == NodeState::Stopped || (reason.is_none() && turn_stopped);
                let message = reason
                    .clone()
                    .unwrap_or_else(|| format!("{} ended without a result", node.label));
                NodeFailure {
                    class: crate::loadout::driver::class_of(&message, stopped.then_some("stopped")),
                    message,
                }
            });
            generations.push(GenerationObservation {
                generation,
                state,
                answer: evidence_text(&activation.output).or_else(|| {
                    activation
                        .partial_outputs
                        .last()
                        .map(|output| output.text.clone())
                }),
                failure,
            });
        }
        nodes.push(NodeObservation {
            node_id: node.node_id.clone(),
            slot_id,
            model: identity,
            required,
            kind: kind.into(),
            generations,
        });
    }
    // The tree the required checks ran on: the readiness review that judged
    // them records it (each check's own view names none). A check that ran
    // ran on that tree.
    let judged = view
        .required_check_readiness
        .as_ref()
        .filter(|readiness| matches!(readiness.state.as_str(), "passed" | "failed"))
        .and_then(|readiness| readiness.candidate_sha256.clone());
    let checks_out: Vec<CheckResult> = view
        .required_checks
        .iter()
        .enumerate()
        .map(|(index, check)| {
            let label = checks
                .iter()
                .find(|label| label.argv == check.argv)
                .or_else(|| checks.get(index));
            CheckResult {
                name: label
                    .map(|label| label.name.clone())
                    .unwrap_or_else(|| format!("check-{}", index + 1)),
                argv: check.argv.clone(),
                state: check_state(check),
                timeout_ms: label.map_or(
                    axocoatl_session::check_options::DEFAULT_CHECK_TIMEOUT_MS,
                    |label| label.timeout_ms,
                ),
                exit_code: check.exit_code,
                stdout_tail: tail(&check.stdout, CHECK_TAIL_BYTES),
                stderr_tail: tail(&check.stderr, CHECK_TAIL_BYTES),
                candidate_sha256: check.candidate_sha256.clone().or_else(|| {
                    matches!(
                        check_state(check),
                        CheckState::Passed | CheckState::Failed | CheckState::TimedOut
                    )
                    .then(|| judged.clone())
                    .flatten()
                }),
                report: None,
                reason: check.reason.clone(),
            }
        })
        .collect();
    let review = view.required_review.as_ref().map(|review| {
        // Findings are split by id from the whole proof text before the
        // text is bounded, so a long first finding never hides later ids.
        let rounds = view
            .review_rounds
            .iter()
            .map(|proof| {
                let mut round = proof.to_round();
                round.findings_text = head(&proof.findings, FINDINGS_TEXT_BYTES);
                round
            })
            .collect();
        ReviewOutcome {
            reviewer: reviewer_identity
                .clone()
                .or_else(|| reviewer_fallback.cloned())
                .unwrap_or(ModelIdentity {
                    provider: String::new(),
                    model: review.reviewer.clone(),
                    runtime: "native".into(),
                }),
            max_rounds: review.max_rounds,
            rounds,
            passed: review.state == "approved" && review.current,
            state: review.state.clone(),
            reason: review.reason.clone(),
        }
    });
    usage.retries = crate::provider_retry::run_events(view).len() as u32;
    TurnObservation {
        session_id: view.session_id.clone(),
        turn_id: view.turn_id.clone(),
        state: turn_state(&view.state),
        attention_reason: attention_reason(view),
        nodes,
        checks: checks_out,
        review,
        usage,
    }
}

/// `HEAD` and the paths with uncommitted changes of `repo`, from host git
/// with repository configuration that could run commands turned off. A
/// directory that is not a Git repository has neither.
async fn repository_state(repo: &std::path::Path) -> (Option<String>, Vec<String>) {
    fn git(repo: &std::path::Path, args: &[&str]) -> tokio::process::Command {
        let mut command = tokio::process::Command::new("git");
        command
            .kill_on_drop(true)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .arg("--no-optional-locks")
            .arg("-C")
            .arg(repo)
            .args(["-c", "core.fsmonitor=false"])
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(["-c", "credential.helper="])
            .args(["-c", "diff.external="])
            .args(args);
        command
    }
    let timeout = std::time::Duration::from_secs(60);
    let head = match tokio::time::timeout(
        timeout,
        git(repo, &["rev-parse", "--verify", "HEAD"]).output(),
    )
    .await
    {
        Ok(Ok(output)) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            (!text.is_empty()).then_some(text)
        }
        _ => None,
    };
    let dirty = match tokio::time::timeout(
        timeout,
        git(
            repo,
            &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
        )
        .output(),
    )
    .await
    {
        Ok(Ok(output)) if output.status.success() => {
            let mut paths = Vec::new();
            let mut entries = output.stdout.split(|byte| *byte == 0).peekable();
            while let Some(entry) = entries.next() {
                if entry.len() < 4 {
                    continue;
                }
                let status = &entry[..2];
                paths.push(String::from_utf8_lossy(&entry[3..]).to_string());
                // A rename or copy carries its source as the next entry.
                if status.contains(&b'R') || status.contains(&b'C') {
                    if let Some(source) = entries.next() {
                        paths.push(String::from_utf8_lossy(source).to_string());
                    }
                }
            }
            paths.sort();
            paths.dedup();
            paths
        }
        _ => Vec::new(),
    };
    (head, dirty)
}

/// The URL a `ParamOr` names, with parameters (defaults applied) resolved.
fn param_url(
    value: &ParamOr<String>,
    params: &axocoatl_config::loadout::ParamValues,
) -> Option<String> {
    match value {
        ParamOr::Value(url) => Some(url.clone()),
        ParamOr::Param { param } => params.get(param).cloned(),
    }
}

/// The Session ports a qa run's browser reaches the build under test (and
/// the reference build) through: the port of each URL on `localhost` or a
/// loopback address. Any other host is left to
/// [`crate::loadout::qa::validate_qa_admission`], which checks it against
/// every kind of `browser.allow` entry (host, cidr, preset) in force now.
fn qa_exposed_ports(
    file: &LoadoutFile,
    params: &axocoatl_config::loadout::ParamValues,
) -> Result<Vec<u16>, DaemonError> {
    let Some(qa) = &file.qa else {
        return Ok(Vec::new());
    };
    let mut urls = vec![("qa.target_url", param_url(&qa.target_url, params))];
    if let Some(reference) = &qa.reference_url {
        urls.push(("qa.reference_url", param_url(reference, params)));
    }
    let mut ports = Vec::new();
    for (field, url) in urls {
        let Some(url) = url else {
            if field == "qa.target_url" {
                return Err(DaemonError::InvalidRequest(
                    "qa.target_url has no value".into(),
                ));
            }
            continue;
        };
        if let Some(port) = crate::loadout::qa::session_port(&url) {
            if !ports.contains(&port) {
                ports.push(port);
            }
        }
    }
    Ok(ports)
}

/// A loadout under `network: none` reaches no host, so none of its Agents
/// may list a tool that reaches one from the host (the web and browser
/// tools), whatever the daemon's own `sandbox.network` allows.
fn refuse_hosts_under_network_none(file: &LoadoutFile) -> Result<(), DaemonError> {
    if file.sandbox.network != "none" {
        return Ok(());
    }
    for agent in &file.agents {
        if let Some(tool) = agent.tools.iter().find(|tool| {
            matches!(
                tool.as_str(),
                "web_search" | "web_fetch" | "browser" | "browser_check"
            )
        }) {
            return Err(DaemonError::InvalidRequest(format!(
                "agents.{}.tools lists {tool}, which reaches hosts, but the loadout runs under \
                 network: none; run it under network: egress",
                agent.id
            )));
        }
    }
    Ok(())
}

/// Tools that read the Workspace.
const WORKSPACE_READING_TOOLS: [&str; 5] = ["read_file", "list_dir", "grep", "glob", "bash"];

/// Who of a run reads the repository as the read-only helper user of its
/// hardened Session container, with a tool that reads the Workspace: every
/// Agent of an audit (each of its turns applies a read-only team), any
/// other Agent that may write nothing, and the required reviewer.
fn helper_readers(file: &LoadoutFile) -> Vec<String> {
    let reads = |tools: &[String]| {
        tools
            .iter()
            .any(|tool| WORKSPACE_READING_TOOLS.contains(&tool.as_str()))
    };
    let mut readers: Vec<String> = file
        .agents
        .iter()
        .filter(|agent| {
            (file.kind == LoadoutKind::Audit || agent.writes.as_ref().is_some_and(Vec::is_empty))
                && reads(&agent.tools)
        })
        .map(|agent| agent.id.clone())
        .collect();
    if file
        .review
        .as_ref()
        .is_some_and(|review| reads(&review.tools))
    {
        readers.push("reviewer".into());
    }
    readers
}

/// Why a run cannot start: its read-only Agents (`readers`) run as
/// `helper_user`, and the Session container's probe, which launches its
/// command exactly as theirs are, found that their view of the repository
/// cannot enter or list it, or that this container or kernel cannot give
/// them that view at all, so each of their reads would fail. `None` when it
/// can, when the container has no separate helper user, or when no
/// read-only Agent reads the repository. `mode` is the repository
/// directory's permission bits on the host.
fn helper_access_refusal(
    readers: &[String],
    access: Option<&axocoatl_isolation::HelperWorkspaceAccess>,
    repo: &std::path::Path,
    helper_user: &str,
    mode: Option<u32>,
) -> Option<String> {
    use axocoatl_isolation::HelperWorkspaceAccess;
    if readers.is_empty() {
        return None;
    }
    let agents = format!(
        "the read-only Agents of this run ({}) run as the helper user {helper_user}",
        readers.join(", ")
    );
    let repo = repo.display();
    match access? {
        HelperWorkspaceAccess::Readable => None,
        HelperWorkspaceAccess::Unavailable(refusal) => Some(format!(
            "{agents}, and this Session's container cannot give them their read-only view of \
             the repository {repo}: {refusal}"
        )),
        HelperWorkspaceAccess::Unreadable(printed) => {
            let mut what = Vec::new();
            if let Some(mode) = mode {
                what.push(format!("mode {mode:04o}"));
            }
            if !printed.is_empty() {
                what.push(printed.clone());
            }
            Some(format!(
                "{agents}, which cannot enter or list the repository {repo}{}. A read-only Agent \
                 reads every file of a repository your user owns, whatever its file modes, and \
                 of one owned by another user only what any user may read: run it on a \
                 repository you own, or let other users read this one (chmod -R o+rX {repo}), \
                 and run again",
                if what.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", what.join("; "))
                }
            ))
        }
    }
}

fn valid_request_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}

/// The Outcome of a run that ended before its driver ran: its environment
/// failed, or the daemon restarted during it.
fn ended_outcome(manifest: &RunManifest, error: String, warnings: Vec<RunWarning>) -> RunOutcome {
    let mut outcome = RunOutcome {
        schema: axocoatl_session::run_outcome::RUN_OUTCOME_SCHEMA.into(),
        run_id: manifest.run_id.clone(),
        session_id: manifest.session_id.clone(),
        workspace_id: manifest.workspace_id.clone(),
        loadout: manifest.loadout.clone(),
        task: manifest.task.clone(),
        started_at_ms: manifest.started_at_ms,
        finished_at_ms: now_ms(),
        verdict: RunVerdict::Error,
        exit_code: exit_code::INFRASTRUCTURE,
        attention: Vec::new(),
        turns: Vec::new(),
        checks: Vec::new(),
        review: None,
        adjudications: Vec::new(),
        findings: Vec::new(),
        not_covered: Vec::new(),
        unreadable_findings: Vec::new(),
        notes: Vec::new(),
        warnings,
        usage: RunUsage::default(),
        network: NetworkSummary::default(),
        ollama_versions: Default::default(),
        openrouter_endpoints: Default::default(),
        keep: None,
        error: Some(error),
    };
    outcome.decide(Default::default());
    outcome
}

/// Where a bundle write has got to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BundleCursor {
    Start,
    Turns { index: usize },
    History,
    Network { after: Option<u64> },
    RunEvents { after: Option<u64> },
    Receipt,
    Done,
}

impl AxocoatlDaemon {
    fn user_loadout_dir(&self) -> Option<std::path::PathBuf> {
        let config = self
            .config_path
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()?;
        Some(config.parent()?.join(USER_LOADOUT_DIR))
    }

    fn loadout_registry(&self) -> Vec<RegistryEntry> {
        let mut entries: Vec<RegistryEntry> = builtin_loadouts()
            .into_iter()
            .map(|loadout| RegistryEntry {
                loadout,
                path: None,
            })
            .collect();
        if let Some(dir) = self.user_loadout_dir() {
            match load_user_loadouts(&dir) {
                Ok(users) => entries.extend(users.into_iter().map(|entry| RegistryEntry {
                    loadout: entry.loadout,
                    path: Some(entry.path),
                })),
                Err(error) => entries.push(RegistryEntry {
                    loadout: Err(LoadoutError::Parse {
                        source_name: dir.display().to_string(),
                        reason: format!("the loadout directory cannot be read: {error}"),
                    }),
                    path: Some(dir),
                }),
            }
        }
        entries
    }

    /// The loadout a run of `id` runs. A built-in loadout whose id a user
    /// file also declares is refused, naming the file and both ways out:
    /// Axocoatl never chooses one of the two silently.
    fn find_loadout_to_run(&self, id: &str) -> Result<Loadout, DaemonError> {
        let registry = self.loadout_registry();
        let files = files_declaring_builtin_id(&registry, id);
        if !files.is_empty() {
            return Err(DaemonError::InvalidRequest(builtin_id_refusal(id, &files)));
        }
        find_in_registry(registry, id)
    }
}

/// The user files of `registry` that declare the built-in id `id`.
fn files_declaring_builtin_id(registry: &[RegistryEntry], id: &str) -> Vec<std::path::PathBuf> {
    registry
        .iter()
        .filter(|entry| {
            matches!(&entry.loadout, Err(LoadoutError::BuiltinId { id: declared }) if declared == id)
        })
        .filter_map(|entry| entry.path.clone())
        .collect()
}

fn joined_paths(files: &[std::path::PathBuf]) -> String {
    files
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(" and ")
}

/// Why a run of the built-in loadout `id` is refused while `files` declare
/// that id too.
fn builtin_id_refusal(id: &str, files: &[std::path::PathBuf]) -> String {
    let paths = joined_paths(files);
    format!(
        "loadout {id} is {}built into Axocoatl, and your loadout file {paths} also declares \
         the id {id}, so nothing was started: Axocoatl does not choose between the two. To run \
         your file, give it another id (such as my-{id}) and run that id; to run the \
         built-in, remove {paths}",
        axocoatl_config::loadout::builtin_since(id)
    )
}

/// The warning a built-in loadout's summary carries while `files` declare
/// its id too.
fn builtin_id_warning(
    id: &str,
    files: &[std::path::PathBuf],
) -> axocoatl_config::loadout::LoadoutWarning {
    axocoatl_config::loadout::LoadoutWarning {
        code: "user_loadout_uses_builtin_id".into(),
        field: "id".into(),
        message: format!(
            "your loadout file {} also declares the id {id}, which is {}built in: a run of {id} \
             is refused until you give that file another id (such as my-{id}) or remove it",
            joined_paths(files),
            axocoatl_config::loadout::builtin_since(id)
        ),
    }
}

/// The summary of `loadout` as `registry` lists it: a built-in whose id a
/// user file also declares carries `user_loadout_uses_builtin_id`.
fn registry_summary(registry: &[RegistryEntry], loadout: &Loadout) -> LoadoutSummary {
    let mut summary = loadout_summary(loadout);
    let files = files_declaring_builtin_id(registry, &loadout.file.id);
    if loadout.source == LoadoutSource::Builtin && !files.is_empty() {
        summary
            .warnings
            .push(builtin_id_warning(&loadout.file.id, &files));
    }
    summary
}

/// The usable loadout `id` of `registry`, or why it cannot be used.
fn find_in_registry(registry: Vec<RegistryEntry>, id: &str) -> Result<Loadout, DaemonError> {
    let mut found = None;
    for entry in registry {
        match entry.loadout {
            Ok(loadout) if loadout.file.id == id => return Ok(loadout),
            Ok(_) => {}
            Err(error) => {
                let named = entry
                    .path
                    .as_ref()
                    .and_then(|path| path.file_stem())
                    .and_then(|stem| stem.to_str())
                    == Some(id);
                if named {
                    found = Some(error);
                }
            }
        }
    }
    match found {
        Some(error) => Err(DaemonError::InvalidRequest(format!(
            "loadout {id} cannot be used: {error}"
        ))),
        None => Err(DaemonError::NotFound(format!(
            "no loadout named {id:?}; `axocoatl loadouts list` shows them"
        ))),
    }
}

/// Whether admission is for a run, which may start a stopped Podman machine
/// once nothing else stops it, or a dry run, which only asks Podman and,
/// with `load_models` false, only reads each Ollama model's metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdmissionMode {
    Run,
    DryRun {
        /// Load each Ollama model (no prompt) and run the contract probes,
        /// as a run's admission does.
        load_models: bool,
        /// The request names a task (else the task is not checked).
        task_given: bool,
    },
}

impl AdmissionMode {
    fn dry(self) -> bool {
        matches!(self, Self::DryRun { .. })
    }

    fn loads_models(self) -> bool {
        match self {
            Self::Run => true,
            Self::DryRun { load_models, .. } => load_models,
        }
    }
}

/// What admission checked of a run that can start.
struct CheckedRun {
    loadout: Loadout,
    repo: std::path::PathBuf,
    repo_text: String,
    resolved: axocoatl_config::loadout::ResolvedLoadout,
    credentials: BTreeMap<String, String>,
    agent_contexts: BTreeMap<String, u64>,
    overlay: crate::loadout::egress::LoadoutEgressOverlay,
    /// The run's toolchain, image, setup and check (`loadout::toolchain`).
    plan: crate::loadout::toolchain::EnvironmentPlan,
    /// The recorded id of the run's recipe image, when it runs one.
    image_id: Option<String>,
    image: Option<String>,
    setup: Option<String>,
    exposed_ports: Vec<u16>,
}

/// What admission found for one request: the run it can start, if any, and
/// every problem, with the parameters, defaults, warnings and notes the run
/// would have.
struct AdmissionReport {
    checked: Option<CheckedRun>,
    problems: crate::loadout::admission::Problems,
    params: axocoatl_config::loadout::ParamValues,
    defaults: Vec<axocoatl_config::run_defaults::RunModelDefault>,
    warnings: Vec<axocoatl_config::loadout::LoadoutWarning>,
    notes: Vec<String>,
    sandbox: Option<String>,
    ollama_models: Vec<crate::loadout::api::PreflightOllamaModel>,
}

/// Why a run whose writer and reviewer are the same model is refused when
/// one of the two came from the configured `run.models`: a default never
/// makes a model review its own change (the person who names both on the
/// command line gets the `same_model_reviewer` warning instead).
fn same_model_from_defaults(
    resolved: &axocoatl_config::loadout::ResolvedLoadout,
    defaults: &[axocoatl_config::run_defaults::RunModelDefault],
) -> Option<String> {
    let applied: Vec<&str> = defaults
        .iter()
        .filter(|default| default.skipped.is_none())
        .map(|default| default.source.as_str())
        .collect();
    if applied.is_empty() {
        return None;
    }
    let reviewer = resolved.reviewer_model.as_ref()?;
    let writer = resolved
        .loadout
        .file
        .agents
        .iter()
        .filter(|agent| agent.role == LoadoutRole::Writer)
        .filter_map(|agent| resolved.agent_models.get(&agent.id))
        .find(|writer| writer.same_model(reviewer))?;
    Some(format!(
        "the reviewer {reviewer} is the writer's model ({writer}), with {} from your setup; a \
         run's reviewer must be a different model: pass --model reviewer=provider:model (or \
         --model writer=…) with another model",
        axocoatl_config::loadout::and_list(&applied)
    ))
}

/// One native Ollama model of a run: the callers that run it (`Agent
/// writer`, `the reviewer`) and the roles whose `--model` sets it.
struct OllamaModelCallers {
    model: axocoatl_config::loadout::ModelSpec,
    who: Vec<String>,
    roles: Vec<String>,
}

/// What admission learns of each native Ollama model of a run at
/// `base_url`, as its first call would: the server is reachable, runs an
/// accepted version and has its cloud models off; then each model is
/// pulled, GGUF, loads, passes the contract probes and is loaded with at
/// least [`axocoatl_config::loadout::MIN_RUN_CONTEXT_TOKENS`] tokens of
/// context (a load without a prompt, no inference). With `load` false (a
/// dry run that asked not to load) only the metadata is read, and a model
/// that is not already loaded has no known context. A transient failure (a
/// busy server) is tried once more; Ollama's own reason is kept, and a
/// server that is busy or failing is an infrastructure problem, a model or
/// setup it refuses a usage one. A model whose observation does not finish
/// within [`ADMISSION_CONTEXT_TIMEOUT`] is not refused: its context is
/// unknown (`None`), and its first call reports Ollama's error.
async fn loadout_ollama_contexts(
    base_url: &str,
    models: &[OllamaModelCallers],
    load: bool,
    problems: &mut crate::loadout::admission::Problems,
) -> (
    HashMap<axocoatl_config::loadout::ModelSpec, Option<u64>>,
    Vec<crate::loadout::api::PreflightOllamaModel>,
) {
    use crate::loadout::admission;
    let mut contexts = HashMap::new();
    let mut seen = Vec::new();
    match axocoatl_llm_ollama::check_native_ollama_server(base_url).await {
        Err(error) => {
            problems.usage("ollama", admission::ollama_unreachable(base_url, &error));
            return (contexts, seen);
        }
        Ok(check) => {
            let refused = admission::ollama_server_problems(base_url, &check);
            if !refused.is_empty() {
                for problem in refused {
                    problems.usage("ollama", problem);
                }
                return (contexts, seen);
            }
        }
    }
    let mut small = Vec::new();
    for caller in models {
        let model = &caller.model;
        let observed = tokio::time::timeout(
            ADMISSION_CONTEXT_TIMEOUT,
            crate::session_dispatch::with_provider_retry(|| async {
                if load {
                    axocoatl_llm_ollama::observe_native_ollama_context(base_url, &model.model)
                        .await
                        .map(|observation| Some(observation.context_tokens as u64))
                } else {
                    axocoatl_llm_ollama::inspect_native_ollama_model(base_url, &model.model)
                        .await
                        .map(|context| context.map(|tokens| tokens as u64))
                }
            }),
        )
        .await;
        let (context, loaded) = match observed {
            Ok(Ok(context)) => (context, load),
            Ok(Err(error)) => {
                let problem = admission::ollama_model_problem(&caller.who, model, base_url, &error);
                if admission::ollama_error_is_infrastructure(&error) {
                    problems.infrastructure("ollama", problem);
                } else {
                    problems.usage("ollama", problem);
                }
                (None, false)
            }
            Err(_) => {
                tracing::debug!(model = %model, "admission did not observe the model's context in time");
                (None, false)
            }
        };
        if let Some(context) = context.filter(|context| admission::below_context_floor(*context)) {
            small.push(admission::SmallContext {
                who: caller.who.clone(),
                roles: caller.roles.clone(),
                model: model.clone(),
                context,
            });
        }
        seen.push(crate::loadout::api::PreflightOllamaModel {
            model: model.to_string(),
            loaded,
            context_tokens: context,
        });
        contexts.insert(model.clone(), context);
    }
    if let Some(problem) = admission::context_floor_problem(
        &small,
        base_url,
        admission::OllamaInstall::here(),
        &admission::brew_services_env(),
    ) {
        problems.usage("context", problem);
    }
    (contexts, seen)
}

/// An [`axocoatl_isolation::IsolationError`] in Podman's own words.
fn podman_text(error: &axocoatl_isolation::IsolationError) -> String {
    match error {
        axocoatl_isolation::IsolationError::OciSetupFailed(message) => message.clone(),
        other => other.to_string(),
    }
}

/// Whether Podman can run a loadout Session: it answers and runs rootless.
/// It is asked first (`podman info`), which also works through
/// CONTAINER_HOST or CONTAINER_CONNECTION. When it does not answer and
/// `start` is true (a run that nothing else stops), it is made ready as a
/// Session would make it ([`axocoatl_isolation::podman::ensure_ready`]: an
/// existing, stopped machine is started; nothing is installed or created)
/// and asked again. Otherwise (a dry run, or a run already refused for
/// another problem) it only says what it found: a stopped machine is not a
/// problem, since a run starts it. Returns what Podman said, or the
/// problem.
async fn loadout_podman(start: bool) -> Result<String, String> {
    use crate::loadout::admission;
    use axocoatl_isolation::podman::PodmanReadiness;
    use axocoatl_isolation::session_sandbox::podman_rootless;
    let first = match podman_rootless().await {
        Ok(true) => return Ok("Podman answers and runs rootless".into()),
        Ok(false) => return Err(admission::rootful_podman()),
        Err(error) => podman_text(&error),
    };
    if start {
        axocoatl_isolation::podman::ensure_ready()
            .await
            .map_err(|error| admission::podman_not_ready(&podman_text(&error)))?;
        return match podman_rootless().await {
            Ok(true) => Ok("Podman answers and runs rootless".into()),
            Ok(false) => Err(admission::rootful_podman()),
            Err(error) => Err(admission::podman_unanswered(&podman_text(&error))),
        };
    }
    match axocoatl_isolation::podman::detect().await {
        PodmanReadiness::MachineStopped => {
            Ok("the Podman machine is stopped; a run starts it first".into())
        }
        PodmanReadiness::Ready => Err(admission::podman_unanswered(&first)),
        other => Err(admission::podman_not_ready(&other.summary())),
    }
}

impl AxocoatlDaemon {
    /// `GET /api/loadouts`: built-in loadouts, then user loadouts from
    /// `<config dir>/loadouts/` (invalid ones listed with their error). A
    /// built-in whose id a user file also declares carries the warning
    /// `user_loadout_uses_builtin_id`, and that file's row says why it is
    /// not used.
    pub async fn list_loadouts(&self) -> Result<Vec<LoadoutSummary>, DaemonError> {
        let registry = self.loadout_registry();
        let summaries = registry
            .iter()
            .map(|entry| match (&entry.loadout, &entry.path) {
                (Ok(loadout), _) => registry_summary(&registry, loadout),
                (Err(error), Some(path)) => invalid_summary(path, error),
                (Err(error), None) => invalid_summary(std::path::Path::new("built-in"), error),
            })
            .collect();
        Ok(summaries)
    }

    /// `GET /api/loadouts/{id}`. A built-in whose id a user file also
    /// declares is still shown, with the warning the list gives it.
    pub async fn loadout_view(&self, id: &str) -> Result<LoadoutView, DaemonError> {
        let registry = self.loadout_registry();
        let conflicts = files_declaring_builtin_id(&registry, id);
        let loadout = find_in_registry(registry, id)?;
        let mut summary = loadout_summary(&loadout);
        if loadout.source == LoadoutSource::Builtin && !conflicts.is_empty() {
            summary.warnings.push(builtin_id_warning(id, &conflicts));
        }
        Ok(LoadoutView {
            summary,
            graph: loadout_graph(&loadout.file),
            file: loadout.file.clone(),
            text: loadout.text.clone(),
        })
    }

    /// `POST /api/loadouts/validate`.
    pub async fn validate_loadout_text(
        &self,
        request: ValidateLoadoutRequest,
    ) -> Result<ValidateLoadoutResponse, DaemonError> {
        Ok(validate_text(&request.text))
    }

    /// Check one run as admission does, creating nothing: every problem it
    /// finds is collected (see [`crate::loadout::admission`]), and the run
    /// it can start comes back only when there is none. `mode` says whether
    /// Podman is made ready (a run starts a stopped machine) or only asked
    /// (a dry run). A run with a usage problem never asks Podman.
    async fn check_loadout_run(
        &self,
        request: &RunRequest,
        mode: AdmissionMode,
    ) -> AdmissionReport {
        use crate::loadout::admission;
        use axocoatl_config::run_defaults::RunModelDefault;
        let mut problems = admission::Problems::default();
        let mut report = AdmissionReport {
            checked: None,
            problems: admission::Problems::default(),
            params: request.params.clone(),
            defaults: Vec::new(),
            warnings: Vec::new(),
            notes: Vec::new(),
            sandbox: None,
            ollama_models: Vec::new(),
        };
        let loadout = match self.find_loadout_to_run(&request.loadout) {
            Ok(loadout) => loadout,
            Err(error) => {
                problems.daemon_error("loadout", error);
                report.problems = problems;
                return report;
            }
        };
        let task_given = !matches!(
            mode,
            AdmissionMode::DryRun {
                task_given: false,
                ..
            }
        );
        if !task_given {
            report
                .notes
                .push("no task was given, so the task was not checked".into());
        } else if request.task.trim().is_empty() {
            problems.usage("task", "the task is empty");
        } else if request.task.len() > MAX_RUN_TASK_BYTES {
            problems.usage(
                "task",
                format!("the task is longer than {MAX_RUN_TASK_BYTES} bytes"),
            );
        }
        let repo = match std::fs::canonicalize(&request.repo) {
            Ok(repo) if repo.is_dir() => Some(repo),
            Ok(repo) => {
                problems.usage(
                    "repository",
                    format!("repository {} is not a directory", repo.display()),
                );
                None
            }
            Err(error) => {
                problems.usage(
                    "repository",
                    format!("repository {}: {error}", request.repo),
                );
                None
            }
        };
        // The run's Session mounts the repository read-write, so a run
        // keeps to the Workspace scope rules as Session creation does.
        let repo = match repo {
            Some(repo) => match self.run_workspace_scope(&repo).await {
                Ok(()) => Some(repo),
                Err((code, message)) => {
                    problems.usage(code, message);
                    None
                }
            },
            None => None,
        };
        let repo_text = repo
            .as_ref()
            .map(|repo| repo.display().to_string())
            .unwrap_or_else(|| request.repo.clone());

        // The parameters: the request's, then the configured `run.models`
        // defaults where they fit, then the loadout's own defaults.
        let mut params = request.params.clone();
        let defaults = axocoatl_config::run_defaults::apply_run_model_defaults(
            &loadout.file,
            &self.config.run.models,
            &mut params,
        );
        let mut notes: Vec<String> = report.notes.drain(..).collect();
        notes.extend(defaults.iter().map(RunModelDefault::note));
        // An empty task is already a problem; resolve anyway, so the
        // parameters are checked too.
        let task = if request.task.trim().is_empty() {
            "(no task)"
        } else {
            request.task.as_str()
        };
        // `run.models` in the configuration file now, when it is not what
        // this daemon read at its start: a daemon started before
        // `axocoatl onboard` wrote them does not use them until it restarts.
        let stale_run_models = self.run_models_on_disk().and_then(|on_disk| {
            (on_disk != self.config.run.models).then(|| {
                format!(
                    "the configuration file {} now sets run.models differently from when this \
                     daemon started, and the daemon uses run.models as it read them then: \
                     restart it (`axocoatl dev`, or `axocoatl service restart`) to use them",
                    self.config_path_text()
                )
            })
        });
        let mut parameters_error = None;
        let mut resolved = match resolve_loadout(&loadout, &params, task, &repo_text) {
            Ok(mut resolved) => {
                resolved.notes.append(&mut notes);
                if let Some(stale) = &stale_run_models {
                    resolved.notes.push(stale.clone());
                }
                Some(resolved)
            }
            Err(error) => {
                let message = error.to_string();
                parameters_error = Some(message.clone());
                problems.usage(
                    "parameters",
                    match &stale_run_models {
                        Some(stale) if message.contains("run.models") => {
                            format!("{message}. Note: {stale}")
                        }
                        _ => message,
                    },
                );
                None
            }
        };
        if let Some(problem) = resolved
            .as_ref()
            .and_then(|resolved| same_model_from_defaults(resolved, &defaults))
        {
            problems.usage("parameters", problem);
        }

        // The run's toolchain, image, setup and check, read from the
        // repository's files and the run's flags (`loadout::toolchain`). A
        // plan the run's flags or the repository refuse is a usage problem.
        let environment = loadout.file.environment.clone().unwrap_or_default();
        let plan = match &repo {
            Some(repo) => {
                let setup_params = resolved
                    .as_ref()
                    .map(|resolved| &resolved.params)
                    .unwrap_or(&params);
                let loadout_setup = match &environment.setup {
                    Some(ParamOr::Value(command)) => Some(command.clone()),
                    Some(ParamOr::Param { param }) => setup_params.get(param).cloned(),
                    None => None,
                };
                match crate::loadout::toolchain::plan(
                    repo,
                    crate::loadout::toolchain::PlanInput {
                        file: &loadout.file,
                        request: &request.environment,
                        check_flag: request.check_command.as_deref(),
                        setup_flag: request.setup_command.as_deref(),
                        loadout_setup: loadout_setup.as_deref(),
                    },
                ) {
                    Ok(plan) => Some(plan),
                    Err(message) => {
                        problems.usage("environment", message);
                        None
                    }
                }
            }
            None => None,
        };

        // The repository's own check, for a `detected` check: the plan's,
        // or without a plan the one the repository's files name.
        if let Some(repo) = &repo {
            let detected = match &plan {
                Some(plan) => plan.check.as_ref().map(|(check, _)| check.clone()),
                None => axocoatl_session::detect_check_command(repo),
            };
            match &mut resolved {
                Some(resolved) => {
                    if let Err(error) = crate::loadout::team_plan::fill_detected_checks(
                        resolved,
                        request.check_command.as_deref(),
                        detected.as_deref(),
                    ) {
                        problems.run_error("check", error);
                    }
                }
                None => {
                    if let Some(error) = crate::loadout::team_plan::missing_detected_check(
                        &loadout.file,
                        request.check_command.as_deref(),
                        detected.as_deref(),
                    ) {
                        problems.run_error("check", error);
                    }
                }
            }
        }
        // The credential each external writer's route sends: the one the
        // loadout names, or for `auto` the first of its runtime's that is
        // stored. Either must be stored now (refused, saying how to
        // connect, when it is not). The run's manifest, a note event and
        // the Outcome's notes record it.
        let stored = {
            let base = self.network_policy.current();
            let data = self.data_root.path().to_path_buf();
            move |name: &str| crate::loadout::egress::credential_available(&base, &data, name)
        };
        let mut credentials_ok = true;
        let credentials = match &mut resolved {
            Some(resolved) => match crate::loadout::credentials::choose(resolved, &stored) {
                Ok(credentials) => credentials,
                Err(error) => {
                    credentials_ok = false;
                    problems.run_error("credential", error);
                    BTreeMap::new()
                }
            },
            None => {
                match axocoatl_config::loadout::resolve_credentials(&loadout.file, &params) {
                    Ok(mut chosen) => {
                        let agents: Vec<(String, AgentRuntime)> = loadout
                            .file
                            .agents
                            .iter()
                            .map(|agent| (agent.id.clone(), agent.runtime))
                            .collect();
                        if let Err(error) = crate::loadout::credentials::choose_for(
                            &agents,
                            &mut chosen,
                            &mut notes,
                            &stored,
                        ) {
                            problems.run_error("credential", error);
                        }
                    }
                    // A credential the loadout cannot send, unless it is
                    // the very error resolution already reported.
                    Err(error) => {
                        let message = error.to_string();
                        if parameters_error.as_deref() != Some(message.as_str()) {
                            problems.usage("credential", message);
                        }
                    }
                }
                BTreeMap::new()
            }
        };

        // Each native model's provider: Ollama or OpenRouter, configured,
        // and on Ollama a server and model native runs accept, loaded with
        // enough context.
        let native = axocoatl_config::loadout::native_callers(&loadout.file, &params);
        let mut ollama_models: Vec<OllamaModelCallers> = Vec::new();
        let mut openrouter_callers = Vec::new();
        for caller in &native {
            match caller.model.provider.as_str() {
                "ollama" => {
                    let role = caller
                        .param
                        .as_deref()
                        .and_then(|param| param.strip_suffix("_model"))
                        .map(str::to_string);
                    match ollama_models
                        .iter_mut()
                        .find(|known| known.model == caller.model)
                    {
                        Some(known) => {
                            known.who.push(caller.who.clone());
                            known.roles.extend(role);
                        }
                        None => ollama_models.push(OllamaModelCallers {
                            model: caller.model.clone(),
                            who: vec![caller.who.clone()],
                            roles: role.into_iter().collect(),
                        }),
                    }
                }
                "openrouter" => openrouter_callers.push(caller.who.clone()),
                _ => problems.usage(
                    "model_provider",
                    admission::unsupported_provider(
                        &caller.who,
                        caller.param.as_deref(),
                        &caller.model,
                    ),
                ),
            }
        }
        if !openrouter_callers.is_empty() {
            let reason =
                admission::openrouter_unready_reason(&self.config.providers).or_else(|| {
                    self.configured_native_provider_credentials()
                        .openrouter_key()
                        .err()
                        .map(|reason| reason.to_string())
                });
            if let Some(reason) = reason {
                problems.usage(
                    "model_provider",
                    admission::openrouter_not_ready(&openrouter_callers, &reason),
                );
            }
        }
        let mut ollama_contexts = HashMap::new();
        if !ollama_models.is_empty() {
            match self.config.providers.ollama.as_ref() {
                None => {
                    let who: Vec<String> = ollama_models
                        .iter()
                        .flat_map(|known| known.who.clone())
                        .collect();
                    problems.usage("model_provider", admission::ollama_not_configured(&who));
                }
                Some(ollama) => {
                    let (contexts, seen) = loadout_ollama_contexts(
                        &ollama.base_url,
                        &ollama_models,
                        mode.loads_models(),
                        &mut problems,
                    )
                    .await;
                    ollama_contexts = contexts;
                    report.ollama_models = seen;
                }
            }
        }

        // A tokens budget that cannot hold one model call is refused now, as
        // a usage error naming the budget and the minimum, not after the
        // run's Session started: each model's floor as its provider shows it
        // before the run (`team_plan::call_floor`). OpenRouter's public
        // catalog is read once, for this and for the e2e checks below.
        let catalog = crate::loadout::e2e::OnceCatalog::new(self.loadout_openrouter_catalog());
        let mut agent_contexts = BTreeMap::new();
        if let Some(resolved) = &mut resolved {
            let observed = crate::loadout::team_plan::AdmissionObservations {
                ollama_contexts,
                openrouter_catalog: self
                    .loadout_openrouter_observation(resolved, &catalog)
                    .await,
            };
            if let Err(error) =
                crate::loadout::team_plan::refuse_budgets_below_one_call(resolved, &observed)
            {
                problems.run_error("budget", error);
            }
            agent_contexts = crate::loadout::team_plan::agent_contexts(resolved, &observed);
            // An external writer whose model the pinned table does not list
            // is not checked, and its cost may not be known: the run says so.
            let unpinned =
                crate::external_agent::models::unpinned_warnings(resolved, &self.config.pricing);
            resolved.warnings.extend(unpinned);
        }
        let overlay = match &resolved {
            Some(resolved) if credentials_ok => {
                match crate::loadout::egress::loadout_overlay(
                    &self.network_policy.current(),
                    resolved,
                    self.data_root.path(),
                ) {
                    Ok(overlay) => Some(overlay),
                    Err(error) => {
                        problems.run_error("network", error);
                        None
                    }
                }
            }
            _ => None,
        };
        // A recipe image runs by the exact id `axocoatl recipe build`
        // recorded, which is also what makes it trusted for Sessions. A
        // missing one is built once nothing else stops the run (building
        // needs Podman, so after Podman answered, below), unless the request
        // turned that off.
        let mut image_id = None;
        let mut build_image = false;
        if let Some(plan) = plan
            .as_ref()
            .filter(|plan| plan.image.is_none() && !plan.recipes.is_empty())
        {
            match self.ensure_recipe_image(plan, false).await {
                Ok(record) => image_id = Some(record.image_id),
                Err(_) if request.environment.build_images => build_image = true,
                Err(error) => problems.daemon_error("recipe_image", error),
            }
        }
        let resolved_params = resolved
            .as_ref()
            .map(|resolved| resolved.params.clone())
            .unwrap_or_else(|| params.clone());
        // Without a toolchain the setup is the Session's approved setup, as
        // before; with one it runs after the Session is ready, with its
        // registries open for it alone.
        let setup = plan
            .as_ref()
            .and_then(|plan| plan.plain_setup.as_ref())
            .map(|command| command.trim().to_string())
            .filter(|command| !command.is_empty());
        if let Err(error) = refuse_hosts_under_network_none(&loadout.file) {
            problems.daemon_error("network", error);
        }
        let exposed_ports = match &resolved {
            Some(resolved) => match qa_exposed_ports(&loadout.file, &resolved.params) {
                Ok(ports) => ports,
                Err(error) => {
                    problems.daemon_error("qa", error);
                    Vec::new()
                }
            },
            None => Vec::new(),
        };
        if let (Some(resolved), axocoatl_config::loadout::LoadoutKind::Qa) =
            (&resolved, loadout.file.kind)
        {
            // The lists in force now, so `axocoatl network reload` applies
            // to the next run (the browser: block itself needs a restart).
            let policy = self.network_policy.current();
            let browser = policy
                .browser
                .as_ref()
                .map(|(allow, private)| (allow.as_slice(), private.as_slice()));
            match crate::loadout::qa::validate_qa_admission(resolved, &exposed_ports, browser) {
                Ok(settings) => {
                    if let Some(repo) = &repo {
                        if let Err(error) = crate::loadout::qa::check_repro_dir(repo, &settings) {
                            problems.run_error("qa", error);
                        }
                    }
                }
                Err(error) => problems.run_error("qa", error),
            }
        }
        // An e2e check's agent needs tool calls and image input: refused
        // when OpenRouter's catalog says its model has neither, a warning
        // when the provider's catalog cannot say.
        if let Some(resolved) = &mut resolved {
            match crate::loadout::e2e::verify_e2e_models(resolved, &catalog).await {
                Ok(e2e_warnings) => {
                    for warning in e2e_warnings {
                        if !resolved.warnings.iter().any(|known| {
                            known.code == warning.code && known.message == warning.message
                        }) {
                            resolved
                                .warnings
                                .push(axocoatl_config::loadout::LoadoutWarning {
                                    code: warning.code,
                                    field: "checks".into(),
                                    message: warning.message,
                                });
                        }
                    }
                }
                Err(error) => problems.run_error("e2e", error),
            }
        }

        // A loadout Session runs only where the host can isolate it: local
        // rootless Podman, never a fallback. Podman is asked last, and only
        // when nothing in the request or setup must change first; a run
        // starts a stopped machine only when no other problem was found, so
        // a run that cannot start never starts a Podman machine.
        // Loadout runs need native Session history: a data root still in the
        // 1.0 format is refused now, not after Podman was asked.
        let legacy_root = !matches!(
            &self._data_dir_lease.ownership,
            axocoatl_session::execution_ownership::DataRootFormatOwnership::Upgraded(_)
        );
        if legacy_root {
            problems.infrastructure("data_root", LEGACY_ROOT_REFUSAL);
        }
        let e2b = self.config.sandbox.backend == "e2b";
        if e2b {
            problems.infrastructure("sandbox", LOADOUT_NEEDS_LOCAL_PODMAN);
        } else if !legacy_root && (mode.dry() || !problems.has_usage()) {
            let start = mode == AdmissionMode::Run && problems.is_empty();
            match loadout_podman(start).await {
                Ok(state) => report.sandbox = Some(state),
                Err(problem) => problems.infrastructure("podman", problem),
            }
        }
        // The missing recipe image, built now that nothing else stops the
        // run and Podman answered; a dry run only says a run builds it.
        if let (true, Some(plan)) = (build_image, &plan) {
            if mode == AdmissionMode::Run && problems.is_empty() {
                match self.ensure_recipe_image(plan, true).await {
                    Ok(record) => image_id = Some(record.image_id),
                    Err(error) => problems.daemon_error("recipe_image", error),
                }
            } else if mode.dry() {
                let note = format!(
                    "the run's image {} is not built on this computer; a run builds it first{}",
                    plan.image_text(),
                    plan.build_command()
                        .map(|command| format!(", the same as `{command}`"))
                        .unwrap_or_default()
                );
                match &mut resolved {
                    Some(resolved) => resolved.notes.push(note),
                    None => notes.push(note),
                }
            }
        }
        let image = plan
            .as_ref()
            .and_then(|plan| plan.image.clone())
            .or_else(|| image_id.clone());

        report.params = resolved_params;
        report.defaults = defaults;
        match &resolved {
            Some(resolved) => {
                report.notes = resolved.notes.clone();
                report.warnings = resolved.warnings.clone();
            }
            None => report.notes = notes,
        }
        if problems.is_empty() {
            match (resolved, repo, overlay, plan) {
                (Some(resolved), Some(repo), Some(overlay), Some(plan)) => {
                    report.checked = Some(CheckedRun {
                        loadout,
                        repo,
                        repo_text,
                        resolved,
                        credentials,
                        agent_contexts,
                        overlay,
                        plan,
                        image_id,
                        image,
                        setup,
                        exposed_ports,
                    })
                }
                _ => problems.infrastructure(
                    "admission",
                    "admission could not check this run completely; nothing was started",
                ),
            }
        }
        report.problems = problems;
        report
    }

    /// Whether a run may use `repo` (canonical) as its Workspace, as Session
    /// creation decides ([`Self::check_workspace_scope`]): one of Axocoatl's
    /// own directories, or a folder inside one, never; a folder too broad to
    /// be a Workspace (the file system root, the home folder and the folders
    /// above it, a folder that contains one of Axocoatl's own directories)
    /// only once the person confirmed it with Open workspace…, which its
    /// Workspace records; a broad Workspace registered without asking, as
    /// 1.4 did, is not enough. A refusal is the problem's code and message.
    async fn run_workspace_scope(
        &self,
        repo: &std::path::Path,
    ) -> Result<(), (&'static str, String)> {
        match self.workspace_scope().check(repo) {
            Ok(()) => Ok(()),
            Err(WorkspaceScopeRefusal::Protected(message)) => {
                Err((WORKSPACE_PROTECTED_CODE, message))
            }
            Err(WorkspaceScopeRefusal::Broad(message)) => {
                if self.broad_workspace_confirmed(repo).await {
                    return Ok(());
                }
                Err((
                    WORKSPACE_TOO_BROAD_CODE,
                    format!(
                        "{message} A run's Agents can read and change everything in its \
                         repository, so a run uses a folder this broad only after you opened \
                         it with Open workspace… in the workbench and confirmed it."
                    ),
                ))
            }
        }
    }

    /// `POST /api/runs/preflight`: admission's checks of `request`, with
    /// nothing created, started or recorded, and Podman only asked
    /// ([`RunPreflight`]). Each Ollama model is loaded and probed as a
    /// run's admission does, unless the request says `load_models: false`.
    pub async fn preflight_loadout_run(
        &self,
        request: impl Into<crate::loadout::api::RunPreflightRequest>,
    ) -> RunPreflight {
        let request = request.into();
        let mode = AdmissionMode::DryRun {
            load_models: request.load_models.unwrap_or(true),
            task_given: request.task.is_some(),
        };
        let request = RunRequest {
            loadout: request.loadout,
            task: request.task.unwrap_or_default(),
            repo: request.repo,
            params: request.params,
            keep: request.keep,
            check_command: request.check_command,
            setup_command: request.setup_command,
            environment: request.environment,
            request_id: request.request_id.unwrap_or_default(),
        };
        let report = self.check_loadout_run(&request, mode).await;
        RunPreflight {
            loadout: request.loadout,
            ready: report.problems.is_empty(),
            exit_code: report.problems.exit_code(),
            problems: report.problems.sorted(),
            params: report.params,
            defaults: report.defaults,
            warnings: report
                .warnings
                .into_iter()
                .map(|warning| RunWarning {
                    code: warning.code,
                    message: warning.message,
                })
                .collect(),
            notes: report.notes,
            sandbox: report.sandbox,
            ollama_models: report.ollama_models,
        }
    }

    /// `run.models` as the configuration file this daemon loaded says now;
    /// `None` when the daemon has no file, or it cannot be read or parsed.
    fn run_models_on_disk(&self) -> Option<axocoatl_config::RunModelsYaml> {
        let path = self
            .config_path
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()?;
        let text = std::fs::read_to_string(&path).ok()?;
        axocoatl_config::run_defaults::run_models_in(&text)
    }

    /// The configuration file this daemon loaded, as a refusal names it.
    fn config_path_text(&self) -> String {
        self.config_path
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "of this daemon".into())
    }

    /// Admission of one run. See [`Self::admit_loadout_run`].
    async fn admit_loadout_run_inner(
        &self,
        request: &RunRequest,
    ) -> Result<(RunAccepted, RunContext), DaemonError> {
        let report = self.check_loadout_run(request, AdmissionMode::Run).await;
        let Some(checked) = report.checked else {
            return Err(report.problems.refusal());
        };
        let CheckedRun {
            loadout,
            repo,
            repo_text,
            mut resolved,
            credentials,
            agent_contexts,
            overlay,
            plan,
            image_id,
            image,
            setup,
            exposed_ports,
        } = checked;
        let workspace = self.create_workspace(&repo_text, None).await?;
        let run_id = format!("run-{}", uuid::Uuid::new_v4());
        let loadout_ref = LoadoutRef {
            id: loadout.file.id.clone(),
            version: loadout.file.version,
            kind: loadout.file.kind.to_string(),
            digest: loadout.digest.clone(),
            builtin: loadout.source == LoadoutSource::Builtin,
        };
        let binding = SessionLoadoutBinding {
            run_id: run_id.clone(),
            loadout: loadout_ref.clone(),
            network: loadout.file.sandbox.network.clone(),
            workload: "hardened".into(),
        };
        let task_line: String = request
            .task
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(60)
            .collect();
        let name = format!("{} · {}", loadout.file.id, task_line.trim());
        let started_at_ms = now_ms();
        if crate::loadout::e2e::workspace_mounts(&resolved).read_only_e2e_cache {
            self.loadout_runs
                .e2e_runs
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .insert(run_id.clone());
        }
        let session = match self
            .create_loadout_session(
                &workspace.id,
                &name,
                image,
                setup,
                exposed_ports,
                binding,
                overlay,
            )
            .await
        {
            Ok(session) => session,
            Err(error) => {
                self.loadout_runs
                    .e2e_runs
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .remove(&run_id);
                return Err(error);
            }
        };
        // From here on the Session exists: a run refused after all closes it
        // (`close_refused_run_session`); a run that ends here stops its
        // runtime.
        let (session_id, refused_run) = (session.id.clone(), run_id.clone());
        let admitted = async move {
            let mut environment_facts =
                self.environment_facts(&plan, image_id.as_deref(), &workspace.canonical_path);
            resolved.notes.push(plan.summary());
            if let Some(note) = session
                .environment
                .resource_limits
                .as_ref()
                .and_then(resource_caps_note)
            {
                resolved.notes.push(note);
            }
            let mut toolchain_failure = None;
            if session.environment.state == SessionEnvironmentState::Ready {
                if let (Some(setup), Some(toolchain)) = (&plan.setup, plan.toolchain) {
                    let setup_run = self
                        .run_toolchain_setup(
                            &session.id,
                            &run_id,
                            toolchain,
                            &loadout.file.sandbox.network,
                            setup,
                        )
                        .await;
                    resolved
                        .notes
                        .push(loadout_toolchain::setup_note(&setup_run));
                    toolchain_failure = setup_run.failure;
                    environment_facts.setup = Some(setup_run.facts);
                }
                if request.environment.no_probe && plan.check.is_some() {
                    resolved.notes.push(
                        "the check was not probed before the first model call (--no-probe)".into(),
                    );
                }
                let probe_check = plan
                    .check
                    .as_ref()
                    .filter(|_| toolchain_failure.is_none() && !request.environment.no_probe);
                if let Some((check, _)) = probe_check {
                    let timeout = resolved
                        .checks
                        .iter()
                        .filter(|check| check.argv.is_some())
                        .map(|check| check.timeout_secs)
                        .max()
                        .unwrap_or(180);
                    let setup_note = environment_facts.setup.as_ref().map(|facts| {
                        format!(
                            "`{}`: {}",
                            facts.command,
                            loadout_toolchain::setup_outcome(facts)
                        )
                    });
                    match self
                        .probe_loadout_check(
                            &session.id,
                            &run_id,
                            &plan,
                            check,
                            timeout,
                            &request.task,
                            setup_note.as_deref(),
                        )
                        .await
                    {
                        Ok(loadout_toolchain::ProbeRun::Runs(probe)) => {
                            environment_facts.probe = Some(probe)
                        }
                        // A probe that could not run decides nothing: the run's
                        // own check still runs and says what happened.
                        Err(error) => {
                            tracing::warn!(
                                session = %session.id,
                                %error,
                                "the check probe could not run"
                            )
                        }
                        Ok(loadout_toolchain::ProbeRun::Refused {
                            message,
                            environment,
                        }) => {
                            // Not admitted: the run's Session goes with it.
                            return Err(if environment {
                                DaemonError::Session(message)
                            } else {
                                DaemonError::InvalidRequest(message)
                            });
                        }
                    }
                }
            }
            let (repo_head, dirty_paths) = repository_state(&repo).await;
            let options = RunOptions {
                task: request.task.clone(),
                repo: repo.clone(),
                params: request.params.clone(),
                keep: request.keep,
                check_command: request.check_command.clone(),
                setup_command: request.setup_command.clone(),
            };
            let manifest = RunManifest {
                schema: RUN_MANIFEST_SCHEMA.into(),
                run_id: run_id.clone(),
                session_id: session.id.clone(),
                workspace_id: workspace.id.clone(),
                loadout: loadout_ref,
                loadout_text: loadout.text.clone(),
                params: resolved.params.clone(),
                credentials,
                task: request.task.clone(),
                repo: repo_text,
                repo_head,
                dirty_paths,
                started_at_ms,
                options: serde_json::json!({
                    "request_id": request.request_id,
                    "keep": request.keep,
                    "check_command": request.check_command,
                    "setup_command": request.setup_command,
                    "axocoatl_version": env!("CARGO_PKG_VERSION"),
                    "environment": environment_facts,
                }),
            };
            let store = self.loadout_runs.store()?;
            store.create(&manifest).map_err(record_error)?;
            let warnings: Vec<RunWarning> = resolved
                .warnings
                .iter()
                .map(|warning| RunWarning {
                    code: warning.code.clone(),
                    message: warning.message.clone(),
                })
                .collect();
            for warning in &warnings {
                store
                    .append(
                        &run_id,
                        &RunEvent::Warning {
                            at_ms: now_ms(),
                            warning: warning.clone(),
                        },
                    )
                    .map_err(record_error)?;
            }
            // What admission notes, such as the credential each external
            // writer's route sends: a `note` event, which `axocoatl run` prints
            // as the run starts, and a line of the Outcome's notes.
            for note in &resolved.notes {
                store
                    .append(
                        &run_id,
                        &RunEvent::Phase {
                            at_ms: now_ms(),
                            phase: "note".into(),
                            detail: note.clone(),
                        },
                    )
                    .map_err(record_error)?;
            }
            let ready = session.environment.state == SessionEnvironmentState::Ready;
            store
                .append(
                    &run_id,
                    &RunEvent::Phase {
                        at_ms: now_ms(),
                        phase: "preparing".into(),
                        detail: if ready {
                            "the Session's environment is ready".into()
                        } else {
                            format!(
                                "the Session's environment is {:?}",
                                session.environment.state
                            )
                        },
                    },
                )
                .map_err(record_error)?;
            // A read-only Agent that cannot read the repository would only
            // report that it examined nothing, so such a run does not start.
            let unreadable = if ready && toolchain_failure.is_none() {
                self.loadout_helper_refusal(&session.id, &loadout.file, &repo)
                    .await
            } else {
                None
            };
            if !ready || unreadable.is_some() || toolchain_failure.is_some() {
                // The environment failed (or still needs a person), or the
                // run's read-only Agents cannot read the repository: the run
                // ends here with what the setup printed, or why.
                let detail = match (unreadable, toolchain_failure) {
                    (Some(refusal), _) => refusal,
                    (None, Some(failure)) => failure,
                    (None, None) => {
                        let mut detail = session
                            .environment
                            .error
                            .clone()
                            .unwrap_or_else(|| "the Session's environment is not ready".into());
                        for result in &session.environment.setup_results {
                            detail.push_str(&format!(
                                "\n$ {} (exit {})\n{}{}",
                                result.command, result.exit_code, result.stdout, result.stderr
                            ));
                        }
                        detail
                    }
                };
                self.end_run_at_environment(
                    &manifest,
                    &detail,
                    warnings.clone(),
                    resolved.notes.clone(),
                )
                .await?;
            }
            let wall_clock =
                crate::loadout::team_plan::wall_clock_ms(&resolved).map_err(run_error)?;
            let context = RunContext {
                run_id: run_id.clone(),
                session_id: session.id.clone(),
                workspace_id: workspace.id.clone(),
                resolved,
                options,
                deadline: std::time::Instant::now() + std::time::Duration::from_millis(wall_clock),
                agent_contexts,
            };
            Ok((
                RunAccepted {
                    run_id,
                    session_id: session.id,
                    workspace_id: workspace.id,
                    warnings,
                },
                context,
            ))
        }
        .await;
        if let Err(error) = &admitted {
            self.end_refused_run_record(&refused_run, error);
            self.close_refused_run_session(&session_id, &refused_run)
                .await;
        }
        admitted
    }

    /// `POST /api/runs`: resolve the loadout, authorize the repository as a
    /// Workspace, create the Session bound to the loadout, approve exactly
    /// the loadout's environment, write the run manifest. The server then
    /// starts the driver task. A repeat of the same `request_id` returns the
    /// same run; the same id with another request is refused, and so is a
    /// repeat while the first is being admitted. Admission cleans up what it
    /// made only when it runs to its end, so the server runs it in a task of
    /// its own that a client going away does not drop.
    pub async fn admit_loadout_run(
        &self,
        request: RunRequest,
    ) -> Result<(RunAccepted, crate::loadout::RunContext), DaemonError> {
        if !valid_request_id(&request.request_id) {
            return Err(DaemonError::InvalidRequest(
                "request_id is 1-128 letters, digits, '-', '_', '.' or ':'".into(),
            ));
        }
        let digest = {
            use sha2::{Digest, Sha256};
            format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&request).unwrap_or_default())
            )
        };
        {
            let admitted = self
                .loadout_runs
                .admitted
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some((known, accepted, context)) = admitted.get(&request.request_id) {
                if *known != digest {
                    return Err(DaemonError::SessionConflict(format!(
                        "request {} already started run {} with another request",
                        request.request_id, accepted.run_id
                    )));
                }
                return Ok((accepted.clone(), context.clone()));
            }
            let mut admitting = self
                .loadout_runs
                .admitting
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if !admitting.insert(request.request_id.clone()) {
                return Err(DaemonError::SessionConflict(format!(
                    "request {} is being admitted",
                    request.request_id
                )));
            }
        }
        // The request id is no longer being admitted once this ends, however
        // it ends; an admitted one is recorded as admitted first.
        let _admitting = Admitting {
            runs: &self.loadout_runs,
            request_id: &request.request_id,
        };
        let (accepted, context) = self.admit_loadout_run_inner(&request).await?;
        self.loadout_runs
            .admitted
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(
                request.request_id.clone(),
                (digest, accepted.clone(), context.clone()),
            );
        Ok((accepted, context))
    }

    /// OpenRouter's public model catalog, which admission reads for the
    /// floor of a native OpenRouter call and for an e2e check's model.
    fn loadout_openrouter_catalog(&self) -> crate::loadout::e2e::OpenRouterCatalog {
        #[cfg(test)]
        if let Some(base) = self
            .loadout_runs
            .openrouter_catalog
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
        {
            return crate::loadout::e2e::OpenRouterCatalog::new(base);
        }
        crate::loadout::e2e::OpenRouterCatalog::default()
    }

    /// OpenRouter's public catalog when a native caller of the run runs an
    /// OpenRouter model ([`crate::loadout::team_plan::AdmissionObservations`]).
    /// A catalog that cannot be read leaves those callers the smallest
    /// native context; Team & budget then checks their call against the
    /// endpoint it selects.
    async fn loadout_openrouter_observation(
        &self,
        resolved: &axocoatl_config::loadout::ResolvedLoadout,
        catalog: &crate::loadout::e2e::OnceCatalog,
    ) -> Option<serde_json::Value> {
        use crate::loadout::e2e::ModelCatalog;
        let openrouter = crate::loadout::team_plan::resolved_call_budgets(resolved)
            .iter()
            .any(|(budget, model)| {
                budget.runtime == AgentRuntime::Native
                    && model
                        .as_ref()
                        .is_some_and(|model| model.provider == "openrouter")
            });
        if !openrouter {
            return None;
        }
        match catalog.openrouter_models().await {
            Ok(catalog) => Some(catalog),
            Err(error) => {
                tracing::debug!(%error, "admission could not read OpenRouter's model catalog");
                None
            }
        }
    }

    /// Create the native Session of a loadout run in `workspace_id`, bind it
    /// to the run before its environment is prepared, and prepare that
    /// environment with exactly `setup` approved (no detected command is
    /// ever approved by a run). Returns the Session as prepared: Ready, or
    /// Failed with the setup's output. A Session it made and could not
    /// bind or prepare is closed again.
    #[allow(clippy::too_many_arguments)]
    async fn create_loadout_session(
        &self,
        workspace_id: &str,
        name: &str,
        image: Option<String>,
        setup: Option<String>,
        exposed_ports: Vec<u16>,
        binding: SessionLoadoutBinding,
        overlay: crate::loadout::egress::LoadoutEgressOverlay,
    ) -> Result<Session, DaemonError> {
        let axocoatl_session::execution_ownership::DataRootFormatOwnership::Upgraded(ownership) =
            &self._data_dir_lease.ownership
        else {
            return Err(DaemonError::Session(LEGACY_ROOT_REFUSAL.into()));
        };
        let workspace = self
            .get_workspace(workspace_id)
            .await
            .ok_or_else(|| DaemonError::Session(format!("workspace '{workspace_id}' not found")))?;
        // Never wait for the Workspace: its owner can be a turn that needs a
        // person, which holds it until someone continues, stops or closes
        // it. A run refuses at once and names who holds it.
        let operation = self.attempt_operation_for_workspace(workspace_id).await;
        let _operation = match operation.try_lock() {
            Ok(guard) => guard,
            Err(_) => {
                return Err(self
                    .workspace_in_use(workspace_id, &workspace.canonical_path)
                    .await)
            }
        };
        // Named while it holds the Workspace (its Session's environment is
        // prepared under it), for other requests' busy refusals.
        let _named = self.workspace_operation_labels.name(
            &super::workspace_attempt_operation_key(workspace_id),
            format!("the admission of loadout run {}", binding.run_id),
        );
        if let Some((owner, set_id)) = self
            .unresolved_attempt_owner_for_workspace_id(workspace_id)
            .await?
        {
            return Err(DaemonError::AttemptConflict(format!(
                "attempt set '{set_id}' in session '{owner}' owns this Workspace; keep or discard it before a loadout run"
            )));
        }
        // No configured Agent runs in a loadout Session: the run applies the
        // loadout's own team before the first turn.
        let mode = SessionMode::Custom { agents: Vec::new() };
        let setup_approved = setup.is_some();
        let run_id = binding.run_id.clone();
        let (session_id, bound) = {
            let mut sessions = self.session_store.lock().await;
            let (session, receipt) = sessions
                .create_native_with_environment(
                    ownership,
                    name,
                    workspace_id,
                    &workspace.canonical_path,
                    mode,
                    Vec::new(),
                    exposed_ports,
                    image,
                    setup,
                    setup_approved,
                    true,
                )
                .map_err(|error| DaemonError::Session(error.to_string()))?;
            let bound = (|| {
                self.session_dispatch_lifecycles
                    .retain_native_session(ownership.clone(), receipt)?;
                sessions
                    .bind_loadout(&session.id, binding)
                    .map_err(|error| DaemonError::Session(error.to_string()))
            })();
            (session.id, bound)
        };
        let error = match bound {
            Ok(session) => {
                self.egress_points.set_loadout_overlay(&session.id, overlay);
                match self.prepare_new_session_environment(session.clone()).await {
                    Ok(session) => return Ok(session),
                    Err(error) => {
                        // A failed preparation is recorded on the Session;
                        // return it as it stands so the run reports the
                        // setup's output.
                        match self.get_session(&session.id).await {
                            Some(current)
                                if current.environment.state == SessionEnvironmentState::Failed =>
                            {
                                return Ok(current)
                            }
                            _ => error,
                        }
                    }
                }
            }
            Err(error) => error,
        };
        // Not admitted: the Session goes with the run, once this admission
        // no longer holds the Workspace that closing it takes.
        drop(_named);
        drop(_operation);
        self.close_refused_run_session(&session_id, &run_id).await;
        Err(error)
    }

    /// The refusal a run gets when another operation holds its Workspace
    /// (exit code 7): the open Sessions of the Workspace whose turn is
    /// running or needs a person (each such turn holds the Workspace until
    /// it ends), or, when none has one, every open Session of the Workspace.
    async fn workspace_in_use(&self, workspace_id: &str, path: &std::path::Path) -> DaemonError {
        let holders = self.workspace_holders(workspace_id, None).await;
        let label = self
            .workspace_operation_labels
            .get(&super::workspace_attempt_operation_key(workspace_id));
        let held_by = match label {
            Some(label) if holders.turns.is_empty() => {
                format!("is held by another operation: {label}")
            }
            _ => holders.held_by(),
        };
        DaemonError::WorkspaceBusy(format!(
            "the Workspace {} {held_by}. A loadout run needs the Workspace to itself: let that \
             turn finish, or stop it or close its Session, then run again",
            path.display()
        ))
    }

    /// Whether the loadout that created `session` has an e2e check, so its
    /// container mounts `.e2e/cache` read-only (workstream e2e passes this to
    /// the Session container's policy).
    pub fn session_has_e2e_check(&self, session: &Session) -> bool {
        let Some(binding) = &session.loadout else {
            return false;
        };
        if self
            .loadout_runs
            .e2e_runs
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .contains(&binding.run_id)
        {
            return true;
        }
        self.loadout_runs
            .store()
            .ok()
            .and_then(|store| store.manifest(&binding.run_id).ok())
            .and_then(|manifest| parse_loadout(&manifest.loadout_text, LoadoutSource::Builtin).ok())
            .is_some_and(|loadout| {
                loadout
                    .file
                    .checks
                    .iter()
                    .any(|check| check.run.e2e.is_some())
            })
    }

    /// Whether this call is the first to start a driver for `run_id`. A run
    /// that has ended (its environment failed at admission) has none.
    pub fn claim_loadout_run_driver(&self, run_id: &str) -> bool {
        let finished = self
            .loadout_runs
            .store()
            .and_then(|store| store.is_finished(run_id).map_err(record_error))
            .unwrap_or(true);
        !finished
            && self
                .loadout_runs
                .drivers
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .insert(run_id.to_string())
    }

    /// Record that a person asked to stop `run_id`, and stop its Session's
    /// active turn.
    pub async fn request_loadout_run_stop(&self, run_id: &str) -> Result<(), DaemonError> {
        self.stop_loadout_run_because(run_id, "a person asked to stop the run")
            .await
    }

    /// Stop `run_id`, which admission accepted after the client that asked
    /// for it went away (Ctrl-C while `axocoatl run` waited for admission):
    /// nobody follows the run, so it stops before its first turn, as Ctrl-C
    /// after admission stops it, and its Session's runtime stops with it.
    pub async fn stop_unanswered_loadout_run(&self, run_id: &str) -> Result<(), DaemonError> {
        self.stop_loadout_run_because(
            run_id,
            "the client that asked for the run went away before admission answered, so \
             the run stops before its first turn",
        )
        .await
    }

    /// Record that `run_id` is to stop, and why, and stop its Session's
    /// active turn.
    async fn stop_loadout_run_because(&self, run_id: &str, why: &str) -> Result<(), DaemonError> {
        let store = self.loadout_runs.store()?;
        let manifest = store.manifest(run_id).map_err(record_error)?;
        if store.is_finished(run_id).map_err(record_error)? {
            return Ok(());
        }
        self.loadout_runs
            .stops
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(run_id.to_string());
        let _ = store.append(
            run_id,
            &RunEvent::Phase {
                at_ms: now_ms(),
                phase: "stopping".into(),
                detail: why.into(),
            },
        );
        if let Some(active) = self.active_session_turn(&manifest.session_id).await? {
            self.stop_session_turn(&manifest.session_id, &active.turn_id)
                .await?;
        }
        Ok(())
    }

    /// Whether a person asked to stop `run_id`.
    pub fn loadout_run_stop_requested(&self, run_id: &str) -> bool {
        self.loadout_runs
            .stops
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .contains(run_id)
    }

    /// Append one event to `run_id`'s record.
    pub fn record_loadout_run_event(
        &self,
        run_id: &str,
        event: &RunEvent,
    ) -> Result<u64, DaemonError> {
        self.loadout_runs
            .store()?
            .append(run_id, event)
            .map_err(record_error)
    }

    /// Every event recorded for `run_id`.
    pub fn loadout_run_recorded_events(&self, run_id: &str) -> Result<Vec<RunEvent>, DaemonError> {
        Ok(self
            .loadout_runs
            .store()?
            .events(run_id, None, axocoatl_session::run_record::MAX_RUN_EVENTS)
            .map_err(record_error)?
            .into_iter()
            .map(|(_, event)| event)
            .collect())
    }

    /// Stop the runtime of the Session of a run that has ended: its
    /// containers, egress sidecar and browser stop, as when the daemon
    /// stops, and the Session stays open with its record, History, team and
    /// network record, so Keep, the record bundle and the workbench work as
    /// before; what needs its container again (Files, Terminal, a turn)
    /// starts it again, as after a restart. A Session whose own turn runs,
    /// or whose Workspace another operation holds, keeps its runtime, and
    /// the refusal says why. A Session closed, gone or never prepared has
    /// none to stop.
    pub async fn stop_loadout_run_runtime(&self, session_id: &str) -> Result<(), DaemonError> {
        match self.get_session(session_id).await {
            Some(session) if session.status != axocoatl_session::SessionStatus::Closed => {}
            _ => return Ok(()),
        }
        let refused = format!("The runtime of Session {session_id} was not stopped");
        let _operation = self
            .take_session_workspace_operation(
                session_id,
                workspace_operation::WorkspaceRequest {
                    doing: format!("the end of a loadout run in Session {session_id}"),
                    refused: refused.clone(),
                },
            )
            .await?;
        let _start = self
            .lock_session_start_for_lifecycle(session_id, &refused)
            .await?;
        if let Some(active) = self.active_session_turn(session_id).await? {
            return Err(DaemonError::SessionConflict(format!(
                "{refused}: its turn {} is running",
                active.turn_id
            )));
        }
        self.stop_session_actors_checked(session_id).await?;
        self.stop_session_sandbox_checked(session_id).await
    }

    /// End `manifest`'s run at its environment, before any turn, with
    /// `detail` (what the setup printed, or why the environment cannot run
    /// it): the Session's runtime stops, as at the end of every run, since
    /// a toolchain setup or a helper check may have left its container and
    /// egress sidecar running; then what the Session's record holds, setup
    /// included, is summed up and the Outcome sealed and written. A stop
    /// that fails is the warning `session_runtime_not_stopped`.
    async fn end_run_at_environment(
        &self,
        manifest: &RunManifest,
        detail: &str,
        warnings: Vec<RunWarning>,
        notes: Vec<String>,
    ) -> Result<RunOutcome, DaemonError> {
        let store = self.loadout_runs.store()?;
        let (run_id, session_id) = (&manifest.run_id, &manifest.session_id);
        let mut outcome = ended_outcome(manifest, head(detail, 16 * 1024), warnings);
        outcome.notes = notes;
        if let Err(error) = self.stop_loadout_run_runtime(session_id).await {
            let warning =
                crate::loadout::driver::session_runtime_not_stopped(session_id, &error.to_string());
            let _ = store.append(
                run_id,
                &RunEvent::Warning {
                    at_ms: now_ms(),
                    warning: warning.clone(),
                },
            );
            outcome.warnings.push(warning);
        }
        outcome.network = self.loadout_network_summary(session_id).await;
        if let Some(warning) = self.seal_or_warn(run_id, &outcome).await {
            let _ = store.append(
                run_id,
                &RunEvent::Warning {
                    at_ms: now_ms(),
                    warning: warning.clone(),
                },
            );
            outcome.warnings.push(warning);
        }
        let _ = store.append(
            run_id,
            &RunEvent::Ended {
                at_ms: now_ms(),
                outcome: Box::new(outcome.clone()),
            },
        );
        store.finish(run_id, &outcome).map_err(record_error)?;
        Ok(outcome)
    }

    /// End the record of `run_id`, which admission refused with `error`
    /// after the record was made (a later write failed), so the run is
    /// listed as failed with that reason instead of preparing until the
    /// daemon restarts. A run with no record, or one that already ended, is
    /// left; a record that cannot be written now is logged.
    fn end_refused_run_record(&self, run_id: &str, error: &DaemonError) {
        let Ok(store) = self.loadout_runs.store() else {
            return;
        };
        let Ok(manifest) = store.manifest(run_id) else {
            return;
        };
        if !matches!(store.outcome(run_id), Ok(None)) {
            return;
        }
        let outcome = ended_outcome(
            &manifest,
            format!("the run was refused after its record was made: {error}"),
            Vec::new(),
        );
        let _ = store.append(
            run_id,
            &RunEvent::Ended {
                at_ms: now_ms(),
                outcome: Box::new(outcome.clone()),
            },
        );
        if let Err(error) = store.finish(run_id, &outcome) {
            tracing::warn!(run = %run_id, %error, "ending a refused run's record failed");
        }
    }

    /// Close the Session of a run that admission refused after creating it
    /// (the check probe, or a record that could not be written): the
    /// Session goes with the run. Why it could not be closed is logged.
    async fn close_refused_run_session(&self, session_id: &str, run_id: &str) {
        self.loadout_runs
            .e2e_runs
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(run_id);
        let open = self
            .get_session(session_id)
            .await
            .is_some_and(|session| session.status != axocoatl_session::SessionStatus::Closed);
        if open {
            if let Err(error) = self.close_session(session_id).await {
                tracing::warn!(
                    session = %session_id,
                    %error,
                    "closing the refused run's Session failed"
                );
            }
        }
    }

    /// Write `run_id`'s Outcome once.
    pub fn finish_loadout_run(
        &self,
        run_id: &str,
        outcome: &RunOutcome,
    ) -> Result<(), DaemonError> {
        self.loadout_runs
            .store()?
            .finish(run_id, outcome)
            .map_err(record_error)
    }

    fn run_status(&self, run_id: &str) -> Result<RunStatusView, DaemonError> {
        let store = self.loadout_runs.store()?;
        let manifest = store.manifest(run_id).map_err(record_error)?;
        let outcome = store.outcome(run_id).map_err(record_error)?;
        let events = store
            .events(run_id, None, axocoatl_session::run_record::MAX_RUN_EVENTS)
            .map_err(record_error)?;
        let phase = events
            .iter()
            .rev()
            .find_map(|(_, event)| match event {
                RunEvent::Phase { phase, .. } if phase == crate::keep_pr::KEEP_PHASE => None,
                RunEvent::Phase { phase, detail, .. } => Some(if detail.is_empty() {
                    phase.clone()
                } else {
                    format!("{phase}: {detail}")
                }),
                _ => None,
            })
            .unwrap_or_default();
        let started = events
            .iter()
            .any(|(_, event)| matches!(event, RunEvent::TurnStarted { .. }));
        let state = match &outcome {
            Some(outcome) if outcome.verdict == RunVerdict::Error => "failed",
            Some(_) => "finished",
            None if started => "running",
            None => "preparing",
        };
        Ok(RunStatusView {
            run_id: manifest.run_id,
            session_id: manifest.session_id,
            loadout: format!("{}@{}", manifest.loadout.id, manifest.loadout.version),
            state: state.into(),
            phase,
            started_at_ms: manifest.started_at_ms,
            outcome,
            keep: events
                .iter()
                .rev()
                .find_map(|(_, event)| crate::keep_pr::keep_result_of(event)),
            receipt: self.loadout_run_receipt_view(run_id),
        })
    }

    /// `GET /api/runs`.
    pub async fn list_loadout_runs(&self) -> Result<Vec<RunStatusView>, DaemonError> {
        let store = self.loadout_runs.store()?;
        let mut out = Vec::new();
        for run_id in store.list().map_err(record_error)? {
            match self.run_status(&run_id) {
                Ok(status) => out.push(status),
                Err(error) => {
                    tracing::warn!(run = %run_id, %error, "a loadout run record cannot be read")
                }
            }
        }
        Ok(out)
    }

    /// `GET /api/runs/{run_id}`.
    pub async fn loadout_run(&self, run_id: &str) -> Result<RunStatusView, DaemonError> {
        self.run_status(run_id)
    }

    /// `GET /api/runs/{run_id}/events`.
    pub async fn loadout_run_events(
        &self,
        run_id: &str,
        after: Option<u64>,
        limit: usize,
    ) -> Result<RunEventsPage, DaemonError> {
        let limit = limit.clamp(1, 1000);
        let store = self.loadout_runs.store()?;
        // Read whether the run has ended before its events: the Outcome is
        // written after the last event, so a page that says finished holds
        // every event up to the end (or the next page does, when `limit`
        // cut it).
        let ended = store.is_finished(run_id).map_err(record_error)?;
        let events = store.events(run_id, after, limit).map_err(record_error)?;
        let next_after = events.last().map(|(seq, _)| *seq).or(after);
        let finished = ended && events.len() < limit;
        Ok(RunEventsPage {
            events,
            next_after,
            finished,
        })
    }

    /// `GET /api/runs/{run_id}/junit`.
    pub async fn loadout_run_junit(&self, run_id: &str) -> Result<String, DaemonError> {
        let store = self.loadout_runs.store()?;
        let manifest = store.manifest(run_id).map_err(record_error)?;
        let outcome = store
            .outcome(run_id)
            .map_err(record_error)?
            .ok_or_else(|| {
                DaemonError::SessionConflict(format!("run {run_id} has not finished"))
            })?;
        let fails = parse_loadout(&manifest.loadout_text, LoadoutSource::Builtin)
            .map(|loadout| fail_on_findings(&loadout.file))
            .unwrap_or(false);
        axocoatl_session::run_junit::render_junit_with(&outcome, fails)
            .map_err(|error| DaemonError::Session(error.to_string()))
    }

    /// The header of `run_id`'s record bundle. Its `created_at_ms` is when
    /// the run finished (the Outcome's `finished_at_ms`), never the time of
    /// the download, so every download of a finished run whose record and
    /// Session did not change in between is the same file, byte for byte:
    /// `axocoatl run --record`, `GET /api/runs/{run_id}/record` and the Run
    /// outcome panel's download. A run that has not finished has no such
    /// time yet; its bundle, a snapshot of a record still growing, carries
    /// the time it was read.
    pub fn record_bundle_header(&self, run_id: &str) -> Result<BundleHeader, DaemonError> {
        let store = self.loadout_runs.store()?;
        let manifest = store.manifest(run_id).map_err(record_error)?;
        let finished_at_ms = store
            .outcome(run_id)
            .map_err(record_error)?
            .map(|outcome| outcome.finished_at_ms);
        Ok(BundleHeader {
            schema: RECORD_BUNDLE_SCHEMA.into(),
            run_id: manifest.run_id,
            session_id: manifest.session_id,
            created_at_ms: finished_at_ms.unwrap_or_else(now_ms),
            axocoatl_version: env!("CARGO_PKG_VERSION").into(),
        })
    }

    /// The turns `run_id` started, in order.
    fn run_turn_ids(&self, run_id: &str) -> Result<Vec<String>, DaemonError> {
        Ok(self
            .loadout_run_recorded_events(run_id)?
            .into_iter()
            .filter_map(|event| match event {
                RunEvent::TurnStarted { turn_id, .. } => Some(turn_id),
                _ => None,
            })
            .collect())
    }

    /// The next sections of `run_id`'s record bundle after `cursor`, in
    /// `BUNDLE_SECTIONS` order, and where to continue. Each step reads one
    /// bounded part, so a caller can release the daemon between steps.
    pub async fn record_bundle_step(
        &self,
        run_id: &str,
        cursor: BundleCursor,
    ) -> Result<(Vec<(&'static str, serde_json::Value)>, BundleCursor), DaemonError> {
        let store = self.loadout_runs.store()?;
        let manifest = store.manifest(run_id).map_err(record_error)?;
        let value = |result: Result<serde_json::Value, serde_json::Error>| {
            result.map_err(|error| DaemonError::Session(format!("record bundle: {error}")))
        };
        match cursor {
            BundleCursor::Start => {
                let outcome = store.outcome(run_id).map_err(record_error)?;
                let session = self.get_session(&manifest.session_id).await;
                // The team as applied: each slot's reset_history, inline
                // definition and tools, not the choices the team view offers.
                let team = match self.session_team_record(&manifest.session_id).await {
                    Ok(team) => team,
                    Err(error) => serde_json::json!({ "unavailable": error.to_string() }),
                };
                Ok((
                    vec![
                        ("manifest", value(serde_json::to_value(&manifest))?),
                        (
                            "loadout",
                            serde_json::json!({
                                "text": manifest.loadout_text,
                                "digest": manifest.loadout.digest,
                            }),
                        ),
                        ("outcome", value(serde_json::to_value(&outcome))?),
                        ("session", value(serde_json::to_value(&session))?),
                        ("team", team),
                    ],
                    BundleCursor::Turns { index: 0 },
                ))
            }
            BundleCursor::Turns { index } => {
                let turns = self.run_turn_ids(run_id)?;
                let Some(turn_id) = turns.get(index) else {
                    return Ok((Vec::new(), BundleCursor::History));
                };
                let projection = match self
                    .session_turn_control_plane(&manifest.session_id, turn_id)
                    .await
                {
                    Ok(view) => value(serde_json::to_value(view))?,
                    Err(error) => serde_json::json!({
                        "turn_id": turn_id,
                        "unavailable": error.to_string(),
                    }),
                };
                Ok((
                    vec![("turn", projection)],
                    BundleCursor::Turns { index: index + 1 },
                ))
            }
            BundleCursor::History => {
                let history = match self.loadout_session_export(&manifest.session_id).await {
                    Ok(text) => {
                        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text))
                    }
                    Err(error) => serde_json::json!({ "unavailable": error.to_string() }),
                };
                Ok((
                    vec![("history", history)],
                    BundleCursor::Network { after: None },
                ))
            }
            BundleCursor::Network { after } => {
                let page = self
                    .session_network_records
                    .read_after(&manifest.session_id, after, NETWORK_PAGE)
                    .await;
                let page = match page {
                    Ok(page) => page,
                    // A Session without a network record has no events.
                    Err(_) => return Ok((Vec::new(), BundleCursor::RunEvents { after: None })),
                };
                if page.events.is_empty() {
                    return Ok((Vec::new(), BundleCursor::RunEvents { after: None }));
                }
                let next = page.events.last().map(|line| line.seq);
                let sections = page
                    .events
                    .into_iter()
                    .map(|line| serde_json::to_value(line).map(|line| ("network", line)))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|error| DaemonError::Session(format!("record bundle: {error}")))?;
                Ok((sections, BundleCursor::Network { after: next }))
            }
            BundleCursor::RunEvents { after } => {
                let events = store
                    .events(run_id, after, RUN_EVENT_PAGE)
                    .map_err(record_error)?;
                if events.is_empty() {
                    return Ok((Vec::new(), BundleCursor::Receipt));
                }
                let next = events.last().map(|(seq, _)| *seq);
                let sections = events
                    .into_iter()
                    .map(|(seq, event)| {
                        (
                            "run_event",
                            serde_json::json!({ "seq": seq, "event": event }),
                        )
                    })
                    .collect();
                Ok((sections, BundleCursor::RunEvents { after: next }))
            }
            // The signed receipt of a finished run, as written: its
            // envelope as JSON. A run without one has no receipt line.
            BundleCursor::Receipt => {
                let receipt = store.receipt(run_id).map_err(record_error)?;
                let sections = match receipt {
                    Some(bytes) => vec![(
                        axocoatl_session::record_bundle::RECEIPT_SECTION,
                        serde_json::from_slice(&bytes).map_err(|error| {
                            DaemonError::Session(format!(
                                "the run's receipt is unreadable: {error}"
                            ))
                        })?,
                    )],
                    None => Vec::new(),
                };
                Ok((sections, BundleCursor::Done))
            }
            BundleCursor::Done => Ok((Vec::new(), BundleCursor::Done)),
        }
    }

    /// The Session export of a record bundle's `history` section: the
    /// versioned export when the Session's History holds native execution
    /// (every loadout Session's turns are native, which the legacy rows
    /// cannot represent), the legacy export otherwise.
    async fn loadout_session_export(&self, session_id: &str) -> Result<String, DaemonError> {
        if self.session_history_is_versioned(session_id).await {
            self.export_versioned_session_json(session_id).await
        } else {
            self.export_session_json(session_id).await
        }
    }

    /// `GET /api/runs/{run_id}/record`: the record bundle, written to `out`.
    pub async fn write_record_bundle(
        &self,
        run_id: &str,
        out: &mut (dyn std::io::Write + Send),
    ) -> Result<(), DaemonError> {
        let header = self.record_bundle_header(run_id)?;
        let bundle_error = |error: axocoatl_session::record_bundle::BundleError| {
            DaemonError::Session(error.to_string())
        };
        let mut writer = axocoatl_session::record_bundle::BundleWriter::new(out, &header)
            .map_err(bundle_error)?;
        let mut cursor = BundleCursor::Start;
        while cursor != BundleCursor::Done {
            let (sections, next) = self.record_bundle_step(run_id, cursor).await?;
            for (section, data) in sections {
                writer.section(section, &data).map_err(bundle_error)?;
            }
            cursor = next;
        }
        writer.finish().map_err(bundle_error)?;
        Ok(())
    }

    /// What `session_id`'s network record holds: events, allowed and refused
    /// connections, and route requests per host.
    /// The Ollama versions that served the Session's native calls, by model
    /// (the run's Outcome and receipt name them).
    pub fn loadout_ollama_versions(
        &self,
        session_id: &str,
    ) -> std::collections::BTreeMap<String, Vec<String>> {
        self.loadout_runs.ollama_versions(session_id)
    }

    /// The OpenRouter endpoints that answered the Session's native calls,
    /// by model (the run's Outcome, notes and receipt name them).
    pub fn loadout_openrouter_endpoints(
        &self,
        session_id: &str,
    ) -> std::collections::BTreeMap<String, Vec<ServedEndpoint>> {
        self.loadout_runs.openrouter_endpoints(session_id)
    }

    pub async fn loadout_network_summary(&self, session_id: &str) -> NetworkSummary {
        use axocoatl_session::network_record::{Decision, NetworkEvent};
        let mut summary = NetworkSummary::default();
        let mut routes: std::collections::BTreeMap<String, u64> = Default::default();
        let mut after = None;
        loop {
            let Ok(page) = self
                .session_network_records
                .read_after(session_id, after, NETWORK_PAGE)
                .await
            else {
                break;
            };
            if page.events.is_empty() {
                break;
            }
            after = page.events.last().map(|line| line.seq);
            for line in page.events {
                summary.events += 1;
                match line.event {
                    NetworkEvent::Open { decision, .. } => match decision {
                        Decision::Allow => summary.allowed_connections += 1,
                        Decision::Deny => summary.refused_connections += 1,
                    },
                    NetworkEvent::Request {
                        host,
                        decision: Decision::Allow,
                        ..
                    } => {
                        summary.route_requests += 1;
                        *routes.entry(host).or_default() += 1;
                    }
                    _ => {}
                }
            }
        }
        summary.routes = routes.into_iter().collect();
        summary
    }

    /// One turn of a loadout run as the driver observes it, or `None` when
    /// the turn has no projection yet.
    pub async fn loadout_turn_observation(
        &self,
        session_id: &str,
        turn_id: &str,
        checks: &[CheckLabel],
        reviewer: Option<&ModelIdentity>,
    ) -> Result<Option<TurnObservation>, DaemonError> {
        Ok(self
            .loadout_turn_observation_with_retries(session_id, turn_id, checks, reviewer)
            .await?
            .map(|(observation, _)| observation))
    }

    /// [`Self::loadout_turn_observation`] with the turn's provider retries
    /// as run events (`provider_retry::run_events`), for the run record.
    pub async fn loadout_turn_observation_with_retries(
        &self,
        session_id: &str,
        turn_id: &str,
        checks: &[CheckLabel],
        reviewer: Option<&ModelIdentity>,
    ) -> Result<Option<(TurnObservation, Vec<RunEvent>)>, DaemonError> {
        let Some(view) = self.session_turn_control_plane(session_id, turn_id).await? else {
            return Ok(None);
        };
        let measured = self.loadout_turn_provider_usage(session_id, turn_id);
        let mut observation = observation_from_control_plane(&view, checks, reviewer, &measured);
        // Cost is charged to grants, one per call: the turn's cost is what
        // its grants were charged (settled calls, a Codex writer's at the
        // cost computed from its reported tokens, and the reservations of
        // calls still running or whose cost is not known, such as a Codex
        // writer's on a model without a price, which `cost_known` then
        // says). Without the grants the cost is not known, and the usage is
        // a known subtotal.
        match self.session_control_grants(session_id, turn_id).await {
            Ok(grants) => {
                observation.usage.cost_microunits = grants
                    .grants
                    .iter()
                    .map(|grant| grant.usage.cost_microunits)
                    .fold(0u64, u64::saturating_add);
            }
            Err(_) => {
                observation.usage.complete = false;
                observation.usage.cost_known = false;
            }
        }
        Ok(Some((
            observation,
            crate::provider_retry::run_events(&view),
        )))
    }

    /// Every tool call of `turn_id` its Session recorded, with arguments
    /// and outcome ([`crate::loadout::RunHost::tool_calls`]), read through
    /// the Session's current controller; `None` when the turn is not one of
    /// its turns. A Session without a current controller (closing, or only
    /// recovered) is an error, which the audit reports as not known.
    pub fn loadout_turn_tool_calls(
        &self,
        session_id: &str,
        turn_id: &str,
    ) -> Result<Option<Vec<crate::loadout::ToolCallRecord>>, DaemonError> {
        let token = self
            .session_dispatch_lifecycles
            .session_team_token(session_id)?;
        self.session_dispatch_lifecycles
            .with_session_team_controller(&token, |controller| {
                controller
                    .turn_tool_calls(turn_id)
                    .map_err(|error| DaemonError::Session(error.to_string()))
            })
    }

    /// What each started activation of `turn_id` measured over its provider
    /// calls, by activation id, from the turn's control authority: the held
    /// authority of the Session's current turn, or a closed turn's retained
    /// one. Every settled call counts, so a call that succeeded before its
    /// activation failed is in the usage, and so does an external writer's
    /// one admitted call, whose cost for Codex is computed from its reported
    /// tokens, or not known (`cost_known: false`) for a model without a
    /// price. An activation the authority does not account,
    /// or a turn whose authority cannot be read, is left out; the
    /// observation then keeps the projection's usage for it.
    pub(crate) fn loadout_turn_provider_usage(
        &self,
        session_id: &str,
        turn_id: &str,
    ) -> HashMap<String, RunUsage> {
        use axocoatl_session::control_authority::ControlAuthority;
        use axocoatl_session::execution_namespace::ExecutionComponent;
        use axocoatl_session::turn_contract::{ActivationState, LogicalTurnId};
        let Ok(turn) = LogicalTurnId::new(turn_id) else {
            return HashMap::new();
        };
        let Ok(token) = self
            .session_dispatch_lifecycles
            .session_team_token(session_id)
        else {
            return HashMap::new();
        };
        self.session_dispatch_lifecycles
            .with_session_team_grant_stores(&token, |canonical, _, held| {
                let snapshot = canonical
                    .snapshot(&turn)
                    .map_err(|error| DaemonError::Session(error.to_string()))?;
                let held = held
                    .filter(|(current, _)| **current == turn)
                    .map(|(_, authority)| authority);
                let mut measured = HashMap::new();
                for item in snapshot.contract().activations() {
                    if item.state == ActivationState::Unstarted {
                        continue;
                    }
                    let usage = match held {
                        Some(authority) => authority.provider_usage(&item.activation).ok(),
                        None => canonical
                            .existing_component_namespace(
                                ExecutionComponent::ControlAuthority {
                                    turn_id: turn.clone(),
                                },
                                std::path::Path::new("control-authority.v1.json"),
                            )
                            .ok()
                            .and_then(|namespace| {
                                ControlAuthority::read_provider_usage_owned(
                                    namespace,
                                    std::slice::from_ref(&item.activation),
                                )
                                .ok()
                            }),
                    };
                    let Some(usage) = usage else {
                        continue;
                    };
                    measured.insert(
                        item.activation.activation_id.as_str().to_string(),
                        RunUsage {
                            input_tokens: usage.tokens.usage.input_tokens as u64,
                            output_tokens: usage.tokens.usage.output_tokens as u64,
                            cost_microunits: usage.cost_microunits,
                            complete: usage.tokens.complete,
                            cost_known: usage.cost_known,
                            cost_computed: false,
                            retries: 0,
                            unreported: (usage.unreported_calls > 0)
                                .then(|| {
                                    format!(
                                        "{} of {} model calls",
                                        usage.unreported_calls, usage.calls
                                    )
                                })
                                .into_iter()
                                .collect(),
                        },
                    );
                }
                Ok(measured)
            })
            .unwrap_or_default()
    }

    /// Preview and apply `edit` on the Session's current configuration
    /// revision.
    pub async fn apply_loadout_team(
        &self,
        session_id: &str,
        mut edit: SessionTeamEdit,
    ) -> Result<(), DaemonError> {
        edit.expected_configuration_revision =
            self.session_team(session_id).await?.configuration_revision;
        let preview = self.preview_session_team(session_id, edit.clone()).await?;
        self.apply_session_team(
            session_id,
            session_team::SessionTeamApply {
                edit,
                review_digest: preview.review_digest,
            },
        )
        .await?;
        Ok(())
    }

    /// Why the run of `file` in the Session `session_id` cannot start: its
    /// read-only Agents run as the helper user, whose view of `repo` the
    /// Session's Ready container found cannot enter or list it, or cannot
    /// give them at all ([`helper_access_refusal`]).
    /// `None` when they can, or when it could not be found out (logged).
    async fn loadout_helper_refusal(
        &self,
        session_id: &str,
        file: &LoadoutFile,
        repo: &std::path::Path,
    ) -> Option<String> {
        let readers = helper_readers(file);
        if readers.is_empty() {
            return None;
        }
        let sandbox = self
            .session_sandboxes
            .lock()
            .await
            .get(session_id)
            .cloned()?;
        let access = match sandbox.helper_workspace_access().await {
            Ok(access) => access,
            Err(error) => {
                tracing::warn!(
                    session_id,
                    %error,
                    "could not find out whether the read-only Agents can read the repository"
                );
                return None;
            }
        };
        let helper_user = axocoatl_config::workload::workload_settings(&self.config.sandbox)
            .map(|settings| settings.helper_user())
            .unwrap_or_else(|_| "of the Session".into());
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(repo)
                .ok()
                .map(|metadata| metadata.permissions().mode() & 0o7777)
        };
        #[cfg(not(unix))]
        let mode = None;
        helper_access_refusal(&readers, access.as_ref(), repo, &helper_user, mode)
    }

    /// Read a file from the Session's Ready container as the writer user,
    /// at most `max_bytes`; `None` when it does not exist.
    pub async fn loadout_read_sandbox_file(
        &self,
        session_id: &str,
        path: &str,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, DaemonError> {
        if !path.starts_with('/') || path.contains('\0') || path.split('/').any(|part| part == "..")
        {
            return Err(DaemonError::InvalidRequest(format!(
                "{path:?} is not an absolute container path"
            )));
        }
        let sandbox = self
            .session_sandboxes
            .lock()
            .await
            .get(session_id)
            .cloned()
            .ok_or_else(|| {
                DaemonError::Session(format!("Session {session_id} has no running container"))
            })?;
        let limit = max_bytes.saturating_add(1).to_string();
        let script = "if [ ! -e \"$1\" ]; then exit 44; fi; if [ -L \"$1\" ] || [ ! -f \"$1\" ]; then exit 45; fi; exec head -c \"$2\" -- \"$1\"";
        let result = sandbox
            .exec_observed(
                &["sh", "-c", script, "sh", path, &limit],
                std::time::Duration::from_secs(60),
                max_bytes.saturating_add(1),
                4096,
            )
            .await
            .map_err(|error| DaemonError::Session(format!("reading {path}: {error}")))?;
        match result.exit_code {
            Some(0) => {
                if result.stdout.retained.len() > max_bytes || !result.stdout.complete {
                    return Err(DaemonError::Session(format!(
                        "{path} is larger than {max_bytes} bytes"
                    )));
                }
                Ok(Some(result.stdout.retained))
            }
            Some(44) => Ok(None),
            Some(45) => Err(DaemonError::Session(format!(
                "{path} is not a regular file"
            ))),
            other => Err(DaemonError::Session(format!(
                "reading {path} failed ({other:?}): {}",
                String::from_utf8_lossy(&result.stderr.retained)
            ))),
        }
    }

    /// At startup: a run left without an Outcome was cut off by a restart;
    /// it ends failed, never resumed silently (the restart already stopped
    /// its Session's runtime). Loadout Sessions get their loadout's network
    /// additions back.
    pub(crate) async fn recover_loadout_runs(&self) {
        let Ok(store) = self.loadout_runs.store() else {
            return;
        };
        match store.unfinished() {
            Ok(runs) => {
                for run_id in runs {
                    let Ok(manifest) = store.manifest(&run_id) else {
                        continue;
                    };
                    let mut outcome = ended_outcome(
                        &manifest,
                        "the daemon restarted during the run; it was not resumed".into(),
                        Vec::new(),
                    );
                    if let Some(warning) = self.seal_or_warn(&run_id, &outcome).await {
                        let _ = store.append(
                            &run_id,
                            &RunEvent::Warning {
                                at_ms: now_ms(),
                                warning: warning.clone(),
                            },
                        );
                        outcome.warnings.push(warning);
                    }
                    let _ = store.append(
                        &run_id,
                        &RunEvent::Ended {
                            at_ms: now_ms(),
                            outcome: Box::new(outcome.clone()),
                        },
                    );
                    if let Err(error) = store.finish(&run_id, &outcome) {
                        tracing::warn!(run = %run_id, %error, "ending an interrupted loadout run failed");
                    }
                }
            }
            Err(error) => tracing::warn!(%error, "listing loadout runs failed"),
        }
        let base = self.network_policy.current();
        for session in self.list_sessions().await {
            let Some(binding) = &session.loadout else {
                continue;
            };
            let overlay = store
                .manifest(&binding.run_id)
                .map_err(|error| error.to_string())
                .and_then(|manifest| {
                    let loadout = parse_loadout(&manifest.loadout_text, LoadoutSource::Builtin)
                        .map_err(|error| error.to_string())?;
                    let mut resolved =
                        resolve_loadout(&loadout, &manifest.params, &manifest.task, &manifest.repo)
                            .map_err(|error| error.to_string())?;
                    // The credentials admission chose, not a new choice:
                    // the stored secrets may have changed since.
                    crate::loadout::credentials::apply_recorded(
                        &mut resolved,
                        &manifest.credentials,
                    );
                    crate::loadout::egress::loadout_overlay(&base, &resolved, self.data_root.path())
                        .map_err(|error| error.to_string())
                });
            match overlay {
                Ok(overlay) => self.egress_points.set_loadout_overlay(&session.id, overlay),
                Err(error) => tracing::warn!(
                    session = %session.id,
                    %error,
                    "a loadout Session's network additions cannot be restored; it keeps only the configured lists"
                ),
            }
        }
    }
}

/// Validate one loadout text without the daemon (also `axocoatl loadouts
/// validate`).
pub fn validate_text(text: &str) -> ValidateLoadoutResponse {
    if text.len() > MAX_VALIDATE_BYTES {
        return ValidateLoadoutResponse {
            valid: false,
            error: Some(format!(
                "the text is larger than {MAX_VALIDATE_BYTES} bytes"
            )),
            warnings: Vec::new(),
            summary: None,
        };
    }
    match parse_loadout(
        text,
        LoadoutSource::User {
            path: "validate".into(),
        },
    ) {
        Ok(loadout) => {
            let builtin_id =
                axocoatl_config::loadout::BUILTIN_LOADOUT_IDS.contains(&loadout.file.id.as_str());
            let mut summary = loadout_summary(&loadout);
            summary.path = None;
            ValidateLoadoutResponse {
                valid: !builtin_id,
                error: builtin_id.then(|| {
                    LoadoutError::BuiltinId {
                        id: loadout.file.id.clone(),
                    }
                    .to_string()
                }),
                warnings: loadout.warnings.clone(),
                summary: Some(summary),
            }
        }
        Err(error) => ValidateLoadoutResponse {
            valid: false,
            error: Some(error.to_string()),
            warnings: Vec::new(),
            summary: None,
        },
    }
}

/// The run's note when its Session's container did not get every resource
/// cap, naming those it runs without; `None` when it got them all.
pub(crate) fn resource_caps_note(
    limits: &axocoatl_session::SessionResourceLimits,
) -> Option<String> {
    (!limits.not_applied.is_empty()).then(|| {
        format!(
            "The Session's container runs without its {} cap: this computer does not delegate \
             that cgroup controller to rootless Podman (`axocoatl doctor` says how to). With \
             sandbox.require_resource_limits: true the Session refuses to start instead.",
            limits.not_applied.join(", ")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builtin(id: &str) -> Loadout {
        builtin_loadouts()
            .into_iter()
            .map(Result::unwrap)
            .find(|loadout| loadout.file.id == id)
            .unwrap()
    }

    #[test]
    fn the_fix_graph_runs_agents_then_checks_then_review() {
        let graph = loadout_graph(&builtin("fix").file);
        let ids: Vec<&str> = graph.nodes.iter().map(|node| node.id.as_str()).collect();
        assert_eq!(ids, ["agent:writer", "check:tests", "review"]);
        assert_eq!(graph.nodes[0].detail[0], "param writer_model");
        let edges: Vec<(&str, &str)> = graph
            .edges
            .iter()
            .map(|edge| (edge.from.as_str(), edge.to.as_str()))
            .collect();
        assert_eq!(
            edges,
            [("agent:writer", "check:tests"), ("check:tests", "review")]
        );
    }

    #[test]
    fn the_audit_graph_shows_area_workers_between_plan_and_integration() {
        let graph = loadout_graph(&builtin("audit").file);
        let worker = graph
            .nodes
            .iter()
            .find(|node| node.id == "agent:worker")
            .unwrap();
        assert_eq!(worker.kind, "area_workers");
        assert!(graph
            .edges
            .iter()
            .any(|edge| edge.from == "agent:planner" && edge.to == "agent:worker"));
        assert!(graph
            .edges
            .iter()
            .any(|edge| edge.from == "agent:worker" && edge.to == "agent:integrator"));
    }

    #[test]
    fn validation_reports_errors_warnings_and_builtin_ids() {
        let fix = builtin("fix");
        let response = validate_text(&fix.text);
        assert!(!response.valid, "a user loadout cannot reuse the fix id");
        let mine = fix.text.replace("id: fix", "id: my-fix");
        let response = validate_text(&mine);
        assert!(response.valid, "{:?}", response.error);
        assert_eq!(response.summary.unwrap().id, "my-fix");
        let response = validate_text("schema: nope\n");
        assert!(!response.valid);
        assert!(response.error.is_some());
        let same = mine.replace(
            "model: { param: reviewer_model }",
            "model: { param: writer_model }",
        );
        let response = validate_text(&same);
        assert!(response
            .warnings
            .iter()
            .any(|warning| warning.code == "same_model_reviewer"));
    }

    #[test]
    fn summaries_carry_params_and_invalid_files_their_path() {
        let summary = loadout_summary(&builtin("qa"));
        assert!(summary.builtin);
        assert!(summary
            .params
            .iter()
            .any(|param| param.name == "explorer_model" && param.required));
        let error = LoadoutError::Invalid {
            field: "id".into(),
            reason: "bad".into(),
        };
        let row = invalid_summary(std::path::Path::new("/c/loadouts/broken.yaml"), &error);
        assert_eq!(row.id, "broken");
        assert_eq!(row.path.as_deref(), Some("/c/loadouts/broken.yaml"));
        assert!(row.error.unwrap().contains("bad"));
    }

    /// A qa URL on localhost or a loopback address is a Session port; any
    /// other host exposes nothing here and is left to the qa admission
    /// check, which reads every kind of browser.allow entry.
    #[test]
    fn qa_targets_on_loopback_are_session_ports() {
        let qa = builtin("qa");
        let mut params = axocoatl_config::loadout::ParamValues::new();
        params.insert("target_url".into(), "http://localhost:3000".into());
        params.insert("reference_url".into(), "http://127.0.0.1:3001/app".into());
        assert_eq!(
            qa_exposed_ports(&qa.file, &params).unwrap(),
            vec![3000, 3001]
        );
        params.insert("reference_url".into(), "https://staging.example.com".into());
        assert_eq!(qa_exposed_ports(&qa.file, &params).unwrap(), vec![3000]);
        params.insert("target_url".into(), "http://192.168.1.5:8766".into());
        assert!(qa_exposed_ports(&qa.file, &params).unwrap().is_empty());
        assert!(qa_exposed_ports(&builtin("fix").file, &params)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn network_none_refuses_tools_that_reach_hosts() {
        let mut file = builtin("qa").file.clone();
        assert!(refuse_hosts_under_network_none(&file).is_ok());
        file.sandbox.network = "none".into();
        assert!(matches!(
            refuse_hosts_under_network_none(&file),
            Err(DaemonError::InvalidRequest(_))
        ));
        let mut fix = builtin("fix").file.clone();
        fix.sandbox.network = "none".into();
        assert!(refuse_hosts_under_network_none(&fix).is_ok());
    }

    #[test]
    fn the_read_only_agents_that_read_the_repository_are_named() {
        // Every audit Agent runs read-only, whatever its `writes` says.
        let mut audit = builtin("audit").file.clone();
        assert_eq!(helper_readers(&audit), ["planner", "worker", "integrator"]);
        for agent in &mut audit.agents {
            agent.writes = None;
        }
        assert_eq!(helper_readers(&audit), ["planner", "worker", "integrator"]);
        // The fix writer writes; its reviewer reads as the helper.
        let mut fix = builtin("fix").file.clone();
        assert_eq!(helper_readers(&fix), ["reviewer"]);
        fix.review.as_mut().unwrap().tools = vec!["web_search".into()];
        assert!(helper_readers(&fix).is_empty());
        // A read-only Agent of another kind counts when it reads the Workspace.
        let mut qa = builtin("qa").file.clone();
        assert!(helper_readers(&qa).is_empty());
        let mut scout = qa.agents[0].clone();
        scout.id = "scout".into();
        scout.writes = Some(Vec::new());
        scout.tools = vec!["browser".into()];
        qa.agents.push(scout.clone());
        assert!(helper_readers(&qa).is_empty());
        scout.tools.push("grep".into());
        qa.agents.push(scout);
        assert_eq!(helper_readers(&qa), ["scout"]);
    }

    #[test]
    fn a_repository_the_helper_cannot_list_refuses_its_read_only_agents() {
        use axocoatl_isolation::HelperWorkspaceAccess;
        let readers = vec!["planner".to_string(), "worker".into(), "integrator".into()];
        let repo = std::path::Path::new("/tmp/axocoatl-audit-repo-6Gvg5C");
        // Its view cannot enter it: the repository's owner is not the user
        // the container maps to the writer.
        let denied = HelperWorkspaceAccess::Unreadable(
            "sh: cd: line 0: can't cd to /tmp/axocoatl-audit-repo-6Gvg5C: Permission denied".into(),
        );
        let refusal =
            helper_access_refusal(&readers, Some(&denied), repo, "1001:1001", Some(0o700)).unwrap();
        assert_eq!(
            refusal,
            "the read-only Agents of this run (planner, worker, integrator) run as the helper \
             user 1001:1001, which cannot enter or list the repository \
             /tmp/axocoatl-audit-repo-6Gvg5C (mode 0700; sh: cd: line 0: can't cd to \
             /tmp/axocoatl-audit-repo-6Gvg5C: Permission denied). A read-only Agent reads every \
             file of a repository your user owns, whatever its file modes, and of one owned by \
             another user only what any user may read: run it on a repository you own, or let \
             other users read this one (chmod -R o+rX /tmp/axocoatl-audit-repo-6Gvg5C), and run \
             again"
        );
        // The container or kernel cannot give them their view at all: the
        // supervisor's refusal names what is missing.
        let unavailable = HelperWorkspaceAccess::Unavailable(
            "helper view unavailable: Landlock is not available: Function not implemented; a \
             read-only helper's view needs Landlock (Linux 5.13 or later)"
                .into(),
        );
        assert_eq!(
            helper_access_refusal(&readers, Some(&unavailable), repo, "1001:1001", Some(0o700))
                .unwrap(),
            "the read-only Agents of this run (planner, worker, integrator) run as the helper \
             user 1001:1001, and this Session's container cannot give them their read-only view \
             of the repository /tmp/axocoatl-audit-repo-6Gvg5C: helper view unavailable: \
             Landlock is not available: Function not implemented; a read-only helper's view \
             needs Landlock (Linux 5.13 or later)"
        );
        let bare = HelperWorkspaceAccess::Unreadable(String::new());
        assert!(
            helper_access_refusal(&readers, Some(&bare), repo, "1001:1001", None)
                .unwrap()
                .contains("cannot enter or list the repository /tmp/axocoatl-audit-repo-6Gvg5C. ")
        );
        // A helper that can list it, a container without a helper user, and
        // a run without read-only readers start.
        let readable = HelperWorkspaceAccess::Readable;
        assert!(
            helper_access_refusal(&readers, Some(&readable), repo, "1001:1001", None).is_none()
        );
        assert!(helper_access_refusal(&readers, None, repo, "1001:1001", None).is_none());
        assert!(helper_access_refusal(&[], Some(&denied), repo, "1001:1001", None).is_none());
    }

    /// A native turn's projection with one writer node whose single
    /// activation ended in `state`, with `reason` and `usage` as recorded.
    fn projection(
        turn_state: &str,
        state: &str,
        reason: crate::session_control_plane::EvidenceValue<String>,
        usage: crate::session_control_plane::EvidenceValue<serde_json::Value>,
    ) -> crate::session_control_plane::SessionTurnControlPlane {
        use crate::session_control_plane::*;
        use axocoatl_session::turn_contract::{
            ActivationId, ActivationRef, ExecutionEpochId, LogicalTurnId, SessionId, TurnNodeId,
        };
        let unavailable = || ControlPlaneCapability {
            enabled: false,
            requires_revalidation: false,
            reason: "test".into(),
        };
        let activation = ControlPlaneActivation {
            reference: ControlPlaneActivationRef::Exact {
                activation: ActivationRef {
                    session_id: SessionId::new("ses-1").unwrap(),
                    turn_id: LogicalTurnId::new("turn-1").unwrap(),
                    execution_epoch_id: ExecutionEpochId::new("epoch-1").unwrap(),
                    node_id: TurnNodeId::new("node-0").unwrap(),
                    generation: 1,
                    activation_id: ActivationId::new("activation-1").unwrap(),
                },
            },
            generation: EvidenceValue::Available { value: 1 },
            state: state.into(),
            reason,
            started_at: EvidenceValue::NotRecorded,
            completed_at: EvidenceValue::NotRecorded,
            input: EvidenceValue::NotRecorded,
            output: EvidenceValue::NotRecorded,
            partial_outputs: Vec::new(),
            usage,
            capabilities: ControlPlaneCapabilities {
                inspect: true,
                human_responses: Vec::new(),
                stop: unavailable(),
                retry: unavailable(),
                guide: unavailable(),
                revise: unavailable(),
                revise_invalidates: Vec::new(),
            },
            evidence: Vec::new(),
        };
        SessionTurnControlPlane {
            schema_version: 1,
            history_version: "execution_v2".into(),
            superseded_conversation: false,
            session_id: "ses-1".into(),
            turn_id: "turn-1".into(),
            state: turn_state.into(),
            stop_requested: None,
            turn_revision: EvidenceValue::NotRecorded,
            graph_revision: EvidenceValue::NotRecorded,
            request: EvidenceValue::NotRecorded,
            nodes: vec![ControlPlaneNode {
                node_id: "node-0".into(),
                definition_id: "writer".into(),
                label: "writer".into(),
                definition: EvidenceValue::NotRecorded,
                dependencies: Vec::new(),
                activations: vec![activation],
            }],
            edges: Vec::new(),
            epochs: EvidenceValue::NotRecorded,
            accepted_inputs: EvidenceValue::NotRecorded,
            invocations: EvidenceValue::NotRecorded,
            conditions: EvidenceValue::NotRecorded,
            commands: EvidenceValue::NotRecorded,
            turn_controls: None,
            required_checks: Vec::new(),
            required_check_readiness: None,
            required_review: None,
            review_rounds: Vec::new(),
            decisions: EvidenceValue::NotRecorded,
            warnings: Vec::new(),
        }
    }

    /// Each check that ran names the tree its readiness review judged (a
    /// check's own view names none), which the run's receipt looks up; a
    /// check that did not run names none.
    #[test]
    fn a_check_that_ran_names_the_tree_its_readiness_judged() {
        use crate::session_control_plane::EvidenceValue;
        let mut view = projection(
            "completed",
            "accepted",
            EvidenceValue::NotRecorded,
            EvidenceValue::NotRecorded,
        );
        let mut ran = axocoatl_session::turn_checks::TurnCheckView::pending(vec!["sh".into()]);
        ran.state = "passed".into();
        ran.exit_code = Some(0);
        let pending = axocoatl_session::turn_checks::TurnCheckView::pending(vec!["true".into()]);
        view.required_checks = vec![ran, pending];
        view.required_check_readiness = Some(axocoatl_session::turn_checks::TurnCheckReadiness {
            state: "passed".into(),
            reason: "Every check passed on the current tree and left it unchanged.".into(),
            candidate_sha256: Some("e".repeat(64)),
        });
        let observed = observation_from_control_plane(&view, &[], None, &HashMap::new());
        assert_eq!(
            observed.checks[0].candidate_sha256.as_deref(),
            Some("e".repeat(64).as_str())
        );
        assert_eq!(observed.checks[1].candidate_sha256, None);
        // A readiness that has not judged the current result names no tree.
        view.required_check_readiness = Some(axocoatl_session::turn_checks::TurnCheckReadiness {
            state: "not_run".into(),
            reason: String::new(),
            candidate_sha256: Some("e".repeat(64)),
        });
        let observed = observation_from_control_plane(&view, &[], None, &HashMap::new());
        assert_eq!(observed.checks[0].candidate_sha256, None);
    }

    /// A turn that needs attention because its checks' readiness failed
    /// carries that reason in words, without the workbench's hint to
    /// Continue, which a run does not offer; a completed turn, or one whose
    /// readiness did not fail, carries none.
    #[test]
    fn a_turn_needing_attention_carries_why_its_checks_are_not_ready() {
        use crate::session_control_plane::EvidenceValue;
        let mut view = projection(
            "needs_attention",
            "accepted",
            EvidenceValue::NotRecorded,
            EvidenceValue::NotRecorded,
        );
        view.required_check_readiness = Some(axocoatl_session::turn_checks::TurnCheckReadiness {
            state: "failed".into(),
            reason: "The repository could not be captured around the checks, so they establish \
                     nothing: its state could not be recorded (repository command did not \
                     complete normally). Continue runs them again."
                .into(),
            candidate_sha256: None,
        });
        let observed = observation_from_control_plane(&view, &[], None, &HashMap::new());
        assert_eq!(observed.state, TurnState::NeedsAttention);
        assert_eq!(
            observed.attention_reason.as_deref(),
            Some(
                "The repository could not be captured around the checks, so they establish \
                 nothing: its state could not be recorded (repository command did not complete \
                 normally)."
            )
        );
        view.required_check_readiness = Some(axocoatl_session::turn_checks::TurnCheckReadiness {
            state: "failed".into(),
            reason: "A check failed. Fix the cause, then Continue to run the checks again.".into(),
            candidate_sha256: None,
        });
        let observed = observation_from_control_plane(&view, &[], None, &HashMap::new());
        assert_eq!(
            observed.attention_reason.as_deref(),
            Some("A check failed.")
        );
        view.required_check_readiness.as_mut().unwrap().state = "not_run".into();
        let observed = observation_from_control_plane(&view, &[], None, &HashMap::new());
        assert_eq!(observed.attention_reason, None);
        let mut completed = projection(
            "completed",
            "accepted",
            EvidenceValue::NotRecorded,
            EvidenceValue::NotRecorded,
        );
        completed.required_check_readiness = view.required_check_readiness.clone();
        completed.required_check_readiness.as_mut().unwrap().state = "failed".into();
        let observed = observation_from_control_plane(&completed, &[], None, &HashMap::new());
        assert_eq!(observed.attention_reason, None);
    }

    /// A turn that needs attention because its current review ended without
    /// a verdict carries why, such as a reviewer whose request did not fit
    /// its model's context, without the hint to Continue; a review that asked
    /// for changes, or one about an earlier result, carries none: its
    /// verdict and findings say it.
    #[test]
    fn a_turn_needing_attention_carries_why_its_review_did_not_finish() {
        use crate::session_control_plane::EvidenceValue;
        let mut view = projection(
            "needs_attention",
            "accepted",
            EvidenceValue::NotRecorded,
            EvidenceValue::NotRecorded,
        );
        let reason = "The reviewer did not finish, so nothing approved this result: its request \
                      needed 34,440 tokens of its model's context, more than the 27,852 one \
                      request may take with its output allowance, so the change, the Agents' \
                      answers and its instructions did not fit. Select the reviewer and \
                      Continue to run it again, or Finish.";
        view.required_review = Some(axocoatl_session::turn_review::TurnReviewView {
            reviewer: "reviewer".into(),
            state: "failed".into(),
            reason: reason.into(),
            verdict: Some(axocoatl_session::turn_review::ReviewVerdict::Unreadable),
            findings: String::new(),
            round: Some(1),
            max_rounds: 3,
            current: true,
            candidate_sha256: None,
        });
        let observed = observation_from_control_plane(&view, &[], None, &HashMap::new());
        assert_eq!(
            observed.attention_reason.as_deref(),
            Some(
                "The reviewer did not finish, so nothing approved this result: its request \
                 needed 34,440 tokens of its model's context, more than the 27,852 one request \
                 may take with its output allowance, so the change, the Agents' answers and its \
                 instructions did not fit."
            )
        );
        // Failed readiness says why first: the review never ran.
        view.required_check_readiness = Some(axocoatl_session::turn_checks::TurnCheckReadiness {
            state: "failed".into(),
            reason: "A check failed. Fix the cause, then Continue to run the checks again.".into(),
            candidate_sha256: None,
        });
        let observed = observation_from_control_plane(&view, &[], None, &HashMap::new());
        assert_eq!(
            observed.attention_reason.as_deref(),
            Some("A check failed.")
        );
        view.required_check_readiness = None;
        for (state, current) in [("changes", true), ("failed", false)] {
            let review = view.required_review.as_mut().unwrap();
            review.state = state.into();
            review.current = current;
            let observed = observation_from_control_plane(&view, &[], None, &HashMap::new());
            assert_eq!(observed.attention_reason, None, "{state} {current}");
        }
    }

    /// An activation that failed with an empty recorded reason ends with
    /// "<node> ended without a result", never an empty reason: as stopped
    /// when its turn was stopped, as other otherwise.
    #[test]
    fn an_empty_reason_falls_back_to_the_node_ending_without_a_result() {
        use crate::session_control_plane::EvidenceValue;
        use axocoatl_session::run_outcome::FailureClass;
        let empty = || EvidenceValue::Available {
            value: String::new(),
        };
        let unknown = || EvidenceValue::Unknown {
            reason: "No complete usage record is attached to the accepted output.".into(),
        };
        let failure = |view| {
            observation_from_control_plane(&view, &[], None, &HashMap::new()).nodes[0].generations
                [0]
            .failure
            .clone()
            .unwrap()
        };
        let stopped = failure(projection("cancelled", "failed", empty(), unknown()));
        assert_eq!(stopped.message, "writer ended without a result");
        assert_eq!(stopped.class, FailureClass::Stopped);
        let failed = failure(projection("needs_attention", "failed", empty(), unknown()));
        assert_eq!(failed.message, "writer ended without a result");
        assert_eq!(failed.class, FailureClass::Other);
        // A recorded reason is kept, and a stopped turn does not reclassify
        // a failure that has one.
        let real = failure(projection(
            "cancelled",
            "failed",
            EvidenceValue::Available {
                value: "the provider's safety classifier stopped the stream".into(),
            },
            unknown(),
        ));
        assert_eq!(
            real.message,
            "the provider's safety classifier stopped the stream"
        );
        assert_ne!(real.class, FailureClass::Stopped);
    }

    /// A writer the host stopped because its program went quiet is recorded
    /// with that reason, and the run reads it back as its own class, whether
    /// or not the program had reported usage: its not-covered entry says the
    /// writer stopped responding, which the verdict and the exit code are
    /// decided from. A program the host stopped for another reason keeps its
    /// class.
    #[test]
    fn a_writer_stopped_for_going_quiet_is_recorded_as_unresponsive() {
        use crate::session_control_plane::EvidenceValue;
        use crate::session_dispatch::stall_reason;
        use axocoatl_session::execution_content::HOST_STOPPED_PROGRAM;
        use axocoatl_session::run_outcome::FailureClass;
        let unknown = || EvidenceValue::Unknown {
            reason: "No complete usage record is attached to the accepted output.".into(),
        };
        let stall = stall_reason(std::time::Duration::from_secs(15 * 60), 8);
        assert_eq!(
            stall,
            "the writer stopped responding: its program made no model request, and awaited no \
             response, for 15m (run.writer_idle_timeout), after 8 model requests"
        );
        let observe = |recorded: String| {
            observation_from_control_plane(
                &projection(
                    "needs_attention",
                    "failed",
                    EvidenceValue::Available { value: recorded },
                    unknown(),
                ),
                &[],
                None,
                &HashMap::new(),
            )
        };
        for recorded in [
            format!(
                "Activation failed: LLM provider error: Streaming error: \
                 {HOST_STOPPED_PROGRAM}{stall}"
            ),
            format!(
                "Activation failed: LLM provider error: anthropic returned a response that \
                 was refused: {HOST_STOPPED_PROGRAM}{stall}"
            ),
        ] {
            let observed = observe(recorded.clone());
            assert_eq!(observed.state, TurnState::NeedsAttention);
            let failure = observed.nodes[0].generations[0].failure.clone().unwrap();
            assert_eq!(
                failure.class,
                FailureClass::WriterUnresponsive,
                "{recorded}"
            );
            assert_eq!(failure.message, recorded);
            let not_covered =
                crate::loadout::driver::scan_not_covered(std::slice::from_ref(&observed), false);
            assert_eq!(not_covered.len(), 1);
            assert_eq!(not_covered[0].class, FailureClass::WriterUnresponsive);
            assert_eq!(not_covered[0].area, "writer");
            assert_eq!(not_covered[0].detail, recorded);
        }
        let allowance = observe(format!(
            "Activation failed: LLM provider error: Streaming error: {HOST_STOPPED_PROGRAM}it \
             made 31 model requests and its grant allowed 30"
        ));
        assert_ne!(
            allowance.nodes[0].generations[0]
                .failure
                .as_ref()
                .unwrap()
                .class,
            FailureClass::WriterUnresponsive
        );
    }

    /// The fix re-smoke's interrupted run: the writer streamed part of an
    /// answer, the person pressed Ctrl-C, and the activation failed with
    /// its reserved output as evidence, so the projection's reason was the
    /// half-written answer and the run reported "writer: other: I can see
    /// the issue now. ...". That text is no reason: the writer ended
    /// without a result, because of the stop.
    #[test]
    fn a_partial_answer_is_not_the_reason_a_node_ended() {
        use crate::session_control_plane::{ControlPlaneOutput, EvidenceValue};
        use axocoatl_session::run_outcome::FailureClass;
        let partial = "I can see the issue now. The `pageCount` function is using \
                       `Math.floor(total / pageSize)` which truncates the result.\n\nLet me \
                       also look at the tests to better";
        let streamed = |turn_state: &str, reason: &str| {
            let mut view = projection(
                turn_state,
                "failed",
                EvidenceValue::Available {
                    value: reason.into(),
                },
                EvidenceValue::Unknown {
                    reason: "No complete usage record is attached to the accepted output.".into(),
                },
            );
            view.nodes[0].activations[0]
                .partial_outputs
                .push(ControlPlaneOutput {
                    text: partial.into(),
                    truncated: false,
                    original_byte_len: EvidenceValue::Available {
                        value: partial.len() as u64,
                    },
                    reference: EvidenceValue::Available {
                        value: "content-3534dcb05e85".into(),
                    },
                });
            observation_from_control_plane(&view, &[], None, &HashMap::new()).nodes[0].generations
                [0]
            .clone()
        };
        let stopped = streamed("cancelled", partial);
        let failure = stopped.failure.unwrap();
        assert_eq!(failure.message, "writer ended without a result");
        assert_eq!(failure.class, FailureClass::Stopped);
        // The partial answer is still the generation's answer.
        assert_eq!(stopped.answer.as_deref(), Some(partial));
        // Without a stop the node still ended without a result, never with
        // its half-written answer as the reason.
        let failure = streamed("needs_attention", partial).failure.unwrap();
        assert_eq!(failure.message, "writer ended without a result");
        assert_eq!(failure.class, FailureClass::Other);
        // A reason of its own is kept beside a partial answer.
        let failure = streamed("needs_attention", "LLM provider stream ended early")
            .failure
            .unwrap();
        assert_eq!(failure.message, "LLM provider stream ended early");
        // An activation that failed with an error keeps the error as its
        // output, which the projection shows as its reason and as its
        // partial output: that is a reason.
        let error = "Activation failed: LLM provider error: error parsing tool call: raw='{\"c'";
        let mut view = projection(
            "needs_attention",
            "failed",
            EvidenceValue::Available {
                value: error.into(),
            },
            EvidenceValue::NotRecorded,
        );
        view.nodes[0].activations[0]
            .partial_outputs
            .push(ControlPlaneOutput {
                text: error.into(),
                truncated: false,
                original_byte_len: EvidenceValue::Available {
                    value: error.len() as u64,
                },
                reference: EvidenceValue::Available {
                    value: "content-1".into(),
                },
            });
        let failure = observation_from_control_plane(&view, &[], None, &HashMap::new()).nodes[0]
            .generations[0]
            .failure
            .clone()
            .unwrap();
        assert_eq!(failure.message, error);
    }

    /// A failed activation has no usage attached to an accepted answer, but
    /// its provider calls were measured: the observation counts them (the
    /// first call that succeeded before the provider failed included) and
    /// the usage is complete, not a zero "known subtotal".
    #[test]
    fn a_failed_activation_counts_the_calls_it_measured() {
        use crate::session_control_plane::EvidenceValue;
        let view = projection(
            "needs_attention",
            "failed",
            EvidenceValue::Available {
                value: "Activation failed: LLM provider stream ended early".into(),
            },
            EvidenceValue::Unknown {
                reason: "No complete usage record is attached to the accepted output.".into(),
            },
        );
        let without = observation_from_control_plane(&view, &[], None, &HashMap::new());
        assert_eq!(without.usage.input_tokens, 0);
        assert!(!without.usage.complete);
        let measured: HashMap<String, RunUsage> = [(
            "activation-1".to_string(),
            RunUsage {
                input_tokens: 1200,
                output_tokens: 80,
                cost_microunits: 0,
                complete: true,
                cost_known: true,
                cost_computed: false,
                retries: 0,
                unreported: Vec::new(),
            },
        )]
        .into_iter()
        .collect();
        let with = observation_from_control_plane(&view, &[], None, &measured);
        assert_eq!(with.usage.input_tokens, 1200);
        assert_eq!(with.usage.output_tokens, 80);
        assert!(with.usage.complete);
        assert!(with.usage.cost_known);
    }

    /// `view` with its node's retained definition naming `provider` and
    /// `model`.
    fn defined(
        mut view: crate::session_control_plane::SessionTurnControlPlane,
        provider: &str,
        model: &str,
    ) -> crate::session_control_plane::SessionTurnControlPlane {
        use crate::session_control_plane::{ControlPlaneDefinition, EvidenceValue};
        let text = |value: &str| EvidenceValue::Available {
            value: value.to_string(),
        };
        view.nodes[0].definition = EvidenceValue::Available {
            value: ControlPlaneDefinition {
                name: text("writer"),
                role: text("Autonomous"),
                provider: text(provider),
                model: text(model),
                instructions: EvidenceValue::NotRecorded,
                tools: EvidenceValue::Available {
                    value: vec!["bash".into()],
                },
                configuration_revision: EvidenceValue::NotRecorded,
                snapshot: EvidenceValue::NotRecorded,
            },
        };
        view
    }

    /// An external writer's retained definition names its runtime as the
    /// provider. The Outcome names it as the loadout does
    /// (`team_plan::model_identity`): the model API's provider, the
    /// program's model and the runtime, never `{provider: codex, runtime:
    /// native}`.
    #[test]
    fn an_external_writer_is_named_as_the_loadout_names_it() {
        use crate::session_control_plane::EvidenceValue;
        use axocoatl_config::loadout::ModelSpec;
        let accepted = || {
            projection(
                "completed",
                "accepted",
                EvidenceValue::NotRecorded,
                EvidenceValue::NotRecorded,
            )
        };
        for (runtime, provider, model_provider, model) in [
            (
                AgentRuntime::ClaudeCode,
                "claude-code",
                "anthropic",
                "claude-sonnet-5.5",
            ),
            (AgentRuntime::Codex, "codex", "openai", "gpt-5.6-codex"),
        ] {
            let view = defined(accepted(), provider, model);
            let observed = observation_from_control_plane(&view, &[], None, &HashMap::new());
            let expected = crate::loadout::team_plan::model_identity(
                &ModelSpec {
                    provider: model_provider.into(),
                    model: model.into(),
                },
                runtime,
            );
            assert_eq!(observed.nodes[0].model, expected);
            assert_eq!(observed.nodes[0].model.runtime, provider);
        }
        let native = defined(accepted(), "ollama", "qwen3-coder:30b");
        let observed = observation_from_control_plane(&native, &[], None, &HashMap::new());
        assert_eq!(
            observed.nodes[0].model,
            ModelIdentity {
                provider: "ollama".into(),
                model: "qwen3-coder:30b".into(),
                runtime: "native".into(),
            }
        );
    }

    /// A Codex activation on a model without a price is measured with
    /// complete token usage but no cost: the turn's usage says its cost is
    /// not known, while a native call that settled with its cost keeps it
    /// known. A Codex activation whose cost was computed from its reported
    /// tokens is known and marked computed; a Claude Code one, which reports
    /// its own cost, is not.
    #[test]
    fn a_call_without_a_cost_makes_the_turns_cost_unknown() {
        use crate::session_control_plane::EvidenceValue;
        let view = projection(
            "completed",
            "accepted",
            EvidenceValue::NotRecorded,
            EvidenceValue::NotRecorded,
        );
        let measured = |cost_known| -> HashMap<String, RunUsage> {
            [(
                "activation-1".to_string(),
                RunUsage {
                    input_tokens: 600,
                    output_tokens: 18,
                    cost_microunits: if cost_known { 3_540 } else { 0 },
                    complete: true,
                    cost_known,
                    cost_computed: false,
                    retries: 0,
                    unreported: Vec::new(),
                },
            )]
            .into_iter()
            .collect()
        };
        let codex = observation_from_control_plane(
            &defined(view.clone(), "codex", "gpt-7"),
            &[],
            None,
            &measured(false),
        );
        assert!(codex.usage.complete);
        assert!(!codex.usage.cost_known);
        assert!(!codex.usage.cost_computed);
        let native = observation_from_control_plane(&view, &[], None, &measured(true));
        assert!(native.usage.cost_known);
        assert!(!native.usage.cost_computed);
        let priced = observation_from_control_plane(
            &defined(view.clone(), "codex", "gpt-5.5"),
            &[],
            None,
            &measured(true),
        );
        assert!(priced.usage.cost_known && priced.usage.cost_computed);
        let reported = observation_from_control_plane(
            &defined(view.clone(), "claude-code", "claude-haiku-4-5"),
            &[],
            None,
            &measured(true),
        );
        assert!(reported.usage.cost_known && !reported.usage.cost_computed);
        // Without the authority's measure, the projection carries no cost: a
        // call whose usage is not known has no known cost either.
        let unknown = observation_from_control_plane(&view, &[], None, &HashMap::new());
        assert!(!unknown.usage.complete && !unknown.usage.cost_known);
    }

    /// A container without every resource cap is said in the run's notes,
    /// naming each cap it runs without; one with every cap says nothing.
    #[test]
    fn a_run_notes_the_resource_caps_its_container_did_not_get() {
        use axocoatl_isolation::container_host::ResourceCaps;
        let all = crate::bootstrap::recorded_resource_limits(ResourceCaps::ALL);
        assert_eq!(all.memory.as_deref(), Some("2g"));
        assert_eq!(all.cpus.as_deref(), Some("2"));
        assert_eq!(all.pids, Some(512));
        assert_eq!(resource_caps_note(&all), None);
        let without_cpu = crate::bootstrap::recorded_resource_limits(ResourceCaps {
            memory: true,
            cpus: false,
            pids: true,
        });
        assert_eq!(without_cpu.cpus, None);
        let note = resource_caps_note(&without_cpu).unwrap();
        assert!(
            note.contains("runs without its CPU (2 CPUs, cgroup controller cpu) cap"),
            "{note}"
        );
        assert!(
            note.contains("sandbox.require_resource_limits: true"),
            "{note}"
        );
    }

    #[test]
    fn request_ids_are_bounded() {
        assert!(valid_request_id("req-1:2.3_x"));
        assert!(!valid_request_id(""));
        assert!(!valid_request_id("a b"));
        assert!(!valid_request_id(&"x".repeat(129)));
    }
}

#[cfg(all(test, unix))]
#[path = "bootstrap_loadout_runs_tests.rs"]
mod daemon_tests;

#[cfg(all(test, unix))]
#[path = "bootstrap_loadout_audit_tests.rs"]
mod audit_tests;

#[cfg(all(test, unix))]
#[path = "bootstrap_loadout_admission_tests.rs"]
mod admission_tests;
