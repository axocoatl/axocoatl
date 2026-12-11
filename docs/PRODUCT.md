# Axocoatl product model

This document is the contributor-facing source of truth for what Axocoatl is as a product.
Implementation remains the final authority for what ships. `BRAND.md` defines how the
product speaks and looks; `ARCHITECTURE.md` explains the runtime beneath it.

## One product

Axocoatl runs coding agents unattended. Agents write the code; Axocoatl writes the
receipt. Choose Claude Code, Codex, a local model or an OpenRouter model to make a
change, and a different model to review it. The built-in fix loadouts run the writer
in a sandbox, keep its model credential on the host, and have the host run required
checks on the exact final files. An exit code reports the outcome; a signed receipt
lets someone verify the recorded facts and covered files offline (receipt positioning
approved 2026-10-14, claim scope clarified 2026-10-27; `BRAND.md`).
Required review is a fix-loadout or configured-team contract, not a property of every
loadout. Finished native dashboard turns expose a signed receipt of their retained
turn evidence in Conversation and History; Download signs that retained evidence
on request. Checks and review remain opt-in through Team & budget; a receipt does
not imply either was required. Pre-admission refusals have no receipt. If signing
or storage fails after an admitted loadout run finishes, the Outcome records
`receipt_unavailable` without changing its verdict; verify the receipt separately.
Behind the receipt are three pillars, stated as evidence rather than as the pitch:
isolation built in, a complete record of every step, and any model per Agent, local or
hosted. Each of those is a mechanism, not an adjective: native Session repository tools
run in a rootless Podman container (compatibility Sessions can opt into E2B Cloud),
read-only helpers are blocked from writing by the kernel or get no shell, write scopes
are checked against digest-verified snapshots, the host runs
required checks on the exact final files, approved budgets are charged with actual
usage, every model call, tool call, budget decision and check is recorded, and each
Agent has its own provider and model. Public performance claims come only from measured
results (`BRAND.md`).

Concretely, Axocoatl is a local-first harness for coding agents: a Rust daemon that
runs Agents against a repository and records their work, and the browser app at `/`
through which a person uses it. It is not a collection of dashboards for runtime subsystems. The actors,
Session ledger, grants, isolation, tools, MCP, and automation machinery are the engine.

A new Session starts with one Agent, the lead that writes. Read-only helpers it can
delegate to (Scout and Reviewer) are opt-in, and a team can require checks and a review
that the host runs before a turn completes. Per-Agent write scopes, grants, and budgets
bound what each activation may do, and the Session records every activation, tool call,
and budget decision. The native path retries a stream that ends early and a transient
provider failure once, masks stale tool output, and fits requests to the model's context
window; what still fails is recorded and shown, never dropped. Public claims about how
well any model or setup works come only from measured results, listed with their evidence
in `docs/CLAIMS.md`.

A folder-anchored session is the unit of work. Its conversation is the permanent spine.
Files/editor/Source Control, Preview, comparison, and agent graph open as focused tools;
Ways is a contextual inspector and Terminal remains in its bottom dock.

Installation and onboarding configure one Axocoatl product for the current OS user.
Onboarding never manufactures a project, repository, Workspace, or Session directory.
The app starts with no authorized Workspace until the person chooses **Open workspace…**.
The normal configuration and durable data live in platform user directories; a
project-local YAML configuration is an explicit operator override and is never selected
merely because it exists in the current working directory.

## Public product presentation

The website and first-run documentation show the browser workbench through actual
screenshots and UI recordings. The primary entry is installation, onboarding, then
**Open workspace…** and a Session. Command-line runs remain documented as a separate
headless workflow. Finished native dashboard turns expose **Signed receipt** in
Conversation and History, with **Download signed receipt** for offline verification.
A loadout-created Session exposes its checks, required review, record and signed
receipt in **Run outcome**. These remain separate execution paths in the same app.

## The primary loop

1. Start Axocoatl and open the local app.
2. Resume the last session or open a project directory as a named Workspace, then start a
   Session inside it.
3. Add any files needed as **Once** or **Session** context, review **Team & budget**, then
   ask for one result. The lead reads and edits the repository and may delegate read-only
   tasks to approved helper templates; each helper's activation, grant, and answer remain
   in the same turn history. If the team has required checks or a required review, the
   host runs them after the Agents finish, and the turn completes only when they pass on
   the exact final tree.
4. When an implementation decision needs independent evidence, turn on **Explore several
   ways** and choose the Agent and model for each attempt. Attempts execute in isolated working
   copies, and their running, blocked, failed, cancelled, and complete states remain visible
   while the decision is unresolved.
5. Compare **Outcome** and **Route**, inspect the actual diff and cost, run the repository's
   **Checks**, and use **Judge** when useful.
6. If several Ways ran, choose **Keep this one**. The selected changes return to the session
   checkout and the other attempts are cleaned up.
7. For a finished native turn, inspect **Signed receipt** beneath it and download
   its recorded facts and captured file hashes. Review **Last turn** through Git, stage or discard
   deliberately, and commit.

Native Sessions retain a Ways decision after Keep or finishing without keeping. Configure
explicit History storage limits before starting Ways. The record keeps each candidate's
bounded Outcome, Route, diff, Checks, usage, optional Judge, human choice, and cleanup state;
unavailable and truncated evidence remain labeled. Runtime cleanup removes clones and
containers, not this decision record. History can search, export, or attach the retained
decision as context. Deleting it is a separate explicit action. The Ways graph groups live and retained
candidates beneath one decision node; only unresolved work can open the existing
comparison flow. A closed graph never offers another Keep. Legacy decisions made before
this retention path do not gain evidence retroactively.

**Last turn** is an attribution filter over the repository's current Git status and diff. It
shows current changes on paths attributed to the latest durable turn, not a frozen per-turn
snapshot or a permanent copy of the kept candidate diff.

At any point, **Stop** addresses the exact active turn. **History** keeps completed,
failed, stopped, and interrupted work reachable for search and export. Native turns expose
exact generation controls and explicit continuation; legacy single-Agent history retains its
separate rewind behavior. These are Session actions, not alternate places to work.

The ordinary path is one turn of the lead and its helpers, or of one Agent, under approved
grants and any required checks and review. Parallel attempts add independent evidence when
the task merits them.

## Information architecture

- **Left rail:** the selected named Workspace and only the Sessions it owns. The Workspace
  switcher lists every authorized Workspace, including one with no open Session; its canonical
  path is secondary identity rather than its display name. A Session row may show live attempt
  state. The rail is not a list of features. Below 720 px it becomes an off-canvas sheet so the
  conversation keeps the full working width.
- **Main area:** the active Session conversation is the resting canvas. Transcript and
  composer share a readable centered measure; supporting tools do not shrink it into a pane.
- **Contextual right inspector:** planning, live roster, and cost for several ways. It opens
  only when Explore is being configured, watched, or explicitly requested, and overlays at
  compact widths instead of reserving empty space.
- **Bottom dock:** terminal.
- **Focused review:** Files/editor/Source Control, Preview, comparison, and agent graph replace
  the center stage temporarily with a visible return to Conversation. Wide-screen side-by-side
  pinning remains an explicit secondary action under More; compact widths always show one
  usable center surface.
- **Settings:** Agents, Skills, MCP servers, and Automations.

The app should resume the last active Session in the last selected Workspace. **Open
workspace…** authorizes and names a folder without manufacturing a Session. **New session**
is always scoped to the selected Workspace and never changes directories. A global **All
sessions** surface may switch both Workspace and Session, but must name that cross-Workspace
transition explicitly. The Finder-style folder browser remains a deliberate secondary action
for opening or locating a Workspace.

A Session does not become executable merely because its record exists. The selected runtime
image and any repository setup command pass through a visible environment review first. A
detected command such as `npm ci` is a proposal, never consent: the person must approve that
exact command or explicitly continue without it. Conversation Send, Files, Source Control,
Preview, Terminal, and Ways operations that start work or inspect a live checkout remain
gated until the durable environment state is **Ready**. Durable History, unresolved Attempt
evidence, and the exact Keep/Discard recovery path remain available so failure can be resolved.
Preparing and failed states stay visible with the exact command, bounded setup output, and a
path to review or rebuild. Session startup may start an existing Podman VM, but it must never
install host software or create a VM implicitly.

Under local Podman, the review accepts a fixed set of curated runtime references without the
arbitrary-image trust flag. Curated means accepted by policy, not guaranteed to contain every
project dependency: Axocoatl verifies its own repository command surface before Ready and fails
if the image cannot provide it. A root Node project masks host `node_modules` behind a
Session-owned Linux volume. Under E2B, the review shows the daemon-global template instead;
per-Session and devcontainer OCI images are rejected rather than silently replaced. A Ready
remote Session owns one durable provider identity and working root: Close pauses it, Reopen
and restart recovery reconnect to it, and a missing runtime fails visibly rather than silently
starting a fresh clone. Delete Session and Change/Rebuild runtime are the explicit destructive
transitions.

The daemon operator may configure the exact `devcontainer.json` post-create command to appear
approved by default. That policy is visible in the environment review and applies only to an
unreviewed Session; checking or unchecking the Session control is authoritative. It never
preapproves an independently detected command such as `npm ci` or an edited command.

There is one interactive page route: `/`. API routes can use internal names and remain
independently addressable; they do not become additional product shells.

## Session-owned conversation and context

The canonical user-visible conversation is a sequence of durable Session turns. A turn owns
the request text, stable identity, structured context references, per-agent output, lifecycle,
and error state. It is accepted before execution starts. Actor session memory and checkpoints
remain execution state and crash-recovery caches; they are not the product's only transcript
authority.

Files used as model context are attached from the composer. **Once** means the reference is
consumed after the next normal Session turn is durably accepted. **Session** keeps it selected
for later normal turns. Removing an attachment stops its future selection. If a turn already
used it, the inactive historical relation and blob pin remain so durable history can still open
the exact bytes. Uploads are bounded (10 MiB for declared
image types and 25 MiB for other documents), cached extracted or OCR text is capped at 256 KiB,
and the turn records an immutable context snapshot. Parallel Attempts do not currently receive
these attachments. Each receives the same task and isolated repository snapshot plus the same
provider-safe projection of prior Session context: prior User and plain Assistant text remain
ordered, while historical System and provider-native tool-transaction groups are omitted from
the Way's model-facing history. History retains the full canonical turn record, with bounded
tool evidence. Replaying an old
turn must preserve its attachment snapshot: the browser must not silently
resend only the request text when its attachment or structured composer context cannot be
reconstructed. Inline Retry is therefore unavailable for a context-bearing historical turn;
the person composes a new turn and reattaches the needed context. Rewind-to-edit restores the
request text but likewise does not reselect historical context automatically.

Stop is cooperative and exact. The request includes a durable turn id and a stop request must
match both the Session and active turn. Provider streaming may stop immediately. A tool that
has already begun—especially one with filesystem or external side effects—is allowed to finish
to a safe boundary; cancelled state does not claim that its effects were rolled back.

History can run case-insensitive literal text search over the current Session or all Sessions;
it is not semantic search. Native turns retain immutable generation history: Guide, Retry,
Revise, Continue, and Finish use exact current capabilities. Normal Finish requires the
declared work and checks. **Finish partial result** is a separate human confirmation: select
the accepted results to keep as context and review the work being stopped, work never started,
and missing checks. It waits for safe settlement, retains incurred usage and evidence, and
records a partial finish rather than a successful check or completed request.
A message sent while a turn needs attention never starts work on its own: the person
chooses to continue the turn with it (a Revise of an Agent with an accepted answer) or
to finish the turn as it is, carrying every accepted final answer, and send it as a new
request. Work of an Agent that failed or was interrupted is not accepted and does not
carry forward.
Existing legacy data can be converted explicitly with `axocoatl session upgrade --confirm`
after stopping the daemon and making a cold backup. The command preserves history and usage.
When the old Agent role was not recorded, its private state and conversation remain archived;
future work begins with a reviewed Team & budget instead of guessing that historical role.

The following rewind and legacy
checkpoint behavior applies only to the compatibility storage format. It exports one Session as Markdown or JSON. Rewind marks later
canonical turns superseded in the append-only ledger. It is a logical history operation, not
secure erasure. It currently requires a single-agent Session so the daemon can reconstruct that
actor's checkpoint from retained turns, and is blocked while a turn or unresolved Attempt set
owns the Session. It does not roll back tool, filesystem, or external effects. For this
single-Agent rewind, the ledger and checkpoint are separate durable stores: checkpoint
preparation and ledger commit use compensation rather than one cross-store atomic write. A
returned ledger error removes the prepared checkpoint; if an uncatchable process death lands
between the writes, bootstrap converges the checkpoint from the authoritative ledger before
serving again.

Legacy Lattice and Custom Session turns, plus a single-Agent Session whose selected Agent
is a Coordinator, use a different boundary. After the canonical Begin is durable, every
Session-owned Agent checkpoint write stages beneath that exact turn, including Coordinator and
declared Worker state. A durable Completed terminal promotes each Agent's own causal
transcript. Failed, Cancelled, Interrupted, and restart-recovered turns restore the prior
committed transcript, clear private behavior or orchestration state, and retain incurred
cumulative provider usage. Bootstrap reconciles any unfinished checkpoint phase from canonical
History before an Agent can resume. On the first transaction-aware startup, older Lattice and
Custom Agent caches become accounting-only. For a legacy single-Agent Coordinator, Axocoatl first
imports any checkpoint-only conversation into canonical History, clears unsafe private behavior
and Worker state, then rebuilds only the Coordinator's completed conversation from that History.
The one-time adoption preserves cumulative usage and is marked durable only after the rebuild.
In compatibility execution, Tier 2–4 durable memory remains readable during transaction-scoped
turns, but is mutation read-only: automatic semantic storage, daily-log archive writes, personal or shared core edits,
and core consolidation are suppressed even for Completed work until those tiers have their own
transactional promotion.

Turn history also records bounded tool start/result evidence before live broadcast. This keeps
Route evidence available after reconnect and in exports without allowing an unbounded tool
payload to become transcript state. Values above the canonical cap remain truncated audit
previews and are not replayed into later provider history.

The lightweight Chat, Chat attachment, and global FileStore APIs remain for compatibility
clients. They do not restore a directoryless Chat destination or a cross-chat Files browser.
The workbench behavior belongs to the Session chat spine.

A configured Agent is a template, not one memory identity shared by every Workspace. In a legacy
Session, an autonomous Agent owns model-facing conversation, checkpoint, daily log, core memory,
and semantic memory under `{session}:{agent}` and retains them across actor restart. A Coordinator
owns scoped Tier-1 conversation plus its live orchestration checkpoint; each declared Worker owns
its own scoped Tier 1–4 identity beneath `{session}:{coordinator}:worker:{worker}`. Ad-hoc Workers
are run-scoped and ephemeral. Another Session using the same template starts with separate local
memory; only core blocks explicitly marked `shared: true` cross Agent or Session scopes. Attempt
memory is set-scoped and removed with the Attempt runtime. Axocoatl records a terminal Completed,
Cancelled, Failed, or Interrupted Coordinator turn in canonical Session History before reconciling
its scoped checkpoint transaction. It will not start the next turn until reconciliation durably
commits the completed checkpoint or clears resumable orchestration state for Cancelled, Failed,
or Interrupted work. A completed checkpoint is marked nonresumable, so terminal work is never
silently resumed as a new request.

Native activations retain accepted conversation checkpoints and exact input lineage without
attaching the compatibility daily, core, or semantic stores. Workspace knowledge supplies a
separate, versioned cross-Session reference store; its notes and source context are retained in
native requests under the ordinary authority and acceptance rules.

## Workspace knowledge

**Knowledge** opens around the active Session. It contains versioned Markdown
notes owned by the Workspace: decisions, architecture, conventions, findings,
pitfalls, and general context. Another Session in that Workspace can retrieve them
without inheriting the original conversation. Opening a repository does not create
or commit a knowledge folder in that repository.

The inspector supports search, note editing, source references, typed links,
backlinks, proposal review, source navigation, and a focused knowledge graph.
The graph connects notes and source/evidence references; it is distinct from the
execution graph's work, dependencies, and controls. Exported Markdown is portable;
internal immutable revision files are not an ambient filesystem-edit interface.

**Attach to chat** selects an exact note revision for context. **Investigate in
chat** also prepares a request to examine its evidence; the user still sends that
request. Native Agents can search/read knowledge and propose revisions through a
Workspace-scoped tool. Acceptance and expected-revision checks govern publication.
For isolated Ways, automatic publication additionally requires the exact candidate
selected by the retained Keep decision. Other successful candidates remain pending
unless a person explicitly accepts their proposals.
A stopped or superseded contribution cannot publish automatically, and a conflict
must not overwrite a newer human decision.

Each Session retains a bounded code index exposing file identities, definitions,
and import syntax for supported languages. Source freshness is relative to that Session's observed source;
the user can refresh and open the file. A changed or missing source is a reason to
review the note, not a verdict that the note is false. Parsed source, human decisions,
model interpretations, accepted execution, and passing checks remain distinct facts.

## Loadouts and headless runs

A loadout is a versioned YAML file (`axocoatl.loadout/1`) that declares one run: its
Agents with roles and models, required checks with per-check timeouts, an optional
required reviewer, an egress allowlist and routes, budgets and the prompt. Five are
built into the executable: `fix`, `fix-claude-code`, `fix-codex`, `qa` and `audit`
(opt-in, run only when named). A person's own loadouts are files in the `loadouts/`
directory beside the user configuration; a built-in id cannot be reused, and while a
person's file declares one, a run of that id is refused, naming the file, so neither is
chosen silently.

`axocoatl run <loadout> --task "…"` runs one headless against the running daemon. The
daemon creates an ordinary Session for the repository, bound to the loadout, and that
Session always runs under `network: egress` (or `none`) with the `hardened`, non-root
workload; global defaults stay as the person set them, and a host that cannot provide
that refuses the run instead of weakening it. The run drives one turn (three for an
audit) through the same Team and budget, grant, check, review and record machinery as
the workbench, then decides an Outcome and an exit code: 0 pass, 1 required checks
failed, 2 needs attention, 3 usage, 4 daemon unavailable, 5 infrastructure, 6
interrupted, 7 busy, 8 the writer stopped responding. It can write JUnit and a single-file record bundle, and Keep as PR commits a
passing run to a new branch and, opt-in, opens a pull request with host `git` and `gh`.

After an admitted loadout run finishes, whatever its verdict, the daemon attempts to
sign a receipt (workbench turns get none): a small statement of
the covered files and their SHA-256 hashes, where those hashes were captured and any
coverage limits, what the host
enforced (sandbox, network policy, checks, review, adjudications), which programs and
models wrote and reviewed, and the verdict, signed with an Ed25519 key kept in this
computer's data directory. `axocoatl run --receipt` writes it, the Run outcome panel
downloads it, the record bundle and the pull request Keep opens carry it, and Keep
commits only the files it covers. Anyone can check it offline with `axocoatl receipt
verify` against the public key lines they trust and a checkout. Verification establishes
which key signed the facts and whether the covered files match the recorded hashes.
The receipt distinguishes captures from the checked tree, the last writer's tree and
files read at finish, including individual paths read after a capture. It does not
prove that the change is correct. Signing or storage failure records
`receipt_unavailable` without changing the run verdict.

The built-in loadouts follow what was measured (`docs/CLAIMS.md`; the one-agent-or-several
and QA studies ran with Claude Code subagents, not through Axocoatl):

- `fix`: one writer, the repository's check command as a required check, and a required
  review by `reviewer_model`, up to 3 rounds. Onboarding requires different writer and
  reviewer models. Runs refuse a same-model pair inherited from setup; explicitly
  choosing both models permits it with a warning. The writer answers every review finding with accept
  or reject and a reason; each answer is an adjudication, recorded and shown, and an
  unanswered finding needs attention.
- `fix-claude-code` and `fix-codex`: `fix` with the pinned Claude Code or Codex CLI as
  the writer, from its recipe image. The writer's model has a default
  (`anthropic:sonnet`, `openai:gpt-6.1-sol`), so a run names only the reviewer. A Codex
  writer's `credential: auto` sends an OpenAI API key when one is stored, else the
  ChatGPT sign-in, and refuses the run when neither is; the run records which one it
  sent.
- `qa`: one browser explorer, no scouts, merge or verifier. Each finding names a
  Playwright reproduction the host re-runs on the build under test and, when configured,
  a clean reference: confirmed only when it fails on the first and passes on the second;
  failing on both is "fails on clean build", not confirmed. Areas not reached or blocked
  (provider refusal or classifier stop, provider failure, budget) are not covered and
  need attention.
- `audit`: a planner splits the scope into 2 to 8 areas, one read-only worker per area
  runs in parallel with a fresh context, and an integrator merges the findings.

The workbench shows loadouts in Settings (YAML, parameters and a read-only lattice that
displays the graph and never executes it), and beside them the receipt signing key's
public line to copy; it shows a run's Session with a loadout badge and a Run outcome panel
that includes the run's receipt. Runs start from `axocoatl run`, not from the workbench.

External coding agents (the Claude Code CLI and the Codex CLI) can be a loadout's writer,
in the built-in `fix-claude-code` and `fix-codex` or in a person's own loadout. They run
as programs inside the Session container as the non-root writer user; their model
credential, stored by the browser sign-in of `axocoatl connect claude-code` or
`axocoatl connect codex` (or `axocoatl secret set` from stdin in automation), is added
by an egress route on the host, and the container holds a placeholder. Every model call is in the
network record, and their output is parsed into the Session record. tester-army/e2e can
run as a required check, with its report parsed into the Outcome.

## Product language

| Product term | Meaning |
|---|---|
| Workspace | A durable, user-named identity for one authorized project directory; the path remains visible as secondary context. |
| Session | Persistent work and conversation owned by one Workspace and anchored to its directory. |
| Session environment | The reviewed runtime image and optional exact setup command that must become Ready before repository tools run. |
| Attempt / way | One candidate solution produced in parallel with others. |
| Outcome | What changed and whether the result passed checks. |
| Route | The observable path an attempt took: tool calls, files, commands, failures, and normalized trajectory. |
| Keep | Select one attempt and return its changes to the session checkout. |
| Lead | The Agent in a native team that owns the change and may delegate. |
| Helper | A read-only Agent a lead delegates one task to; it starts in an empty conversation. |
| Grant | The activation, invocation, token, cost, and expiry limits a person applies in Team & budget. |
| Required check | A command the host runs after the Agents finish; the turn completes only when it passes. |
| Required review | A read-only reviewer the host runs after the checks pass; its verdict gates completion. |
| Loadout | A versioned YAML file that declares a whole run: Agents and models, checks, reviewer, network, budgets and prompt. |
| Run | One headless execution of a loadout through `axocoatl run`: its Session, record, Outcome and exit code. |
| Adjudication | The writer's answer to one review finding: accept or reject, with a reason. |
| Receipt | A finished run's signed statement of the files it changed, what the host enforced, which models worked, and the verdict; verified against keys a person trusts. |
| Not covered | An area, Agent, helper or QA reproduction that ended without a result, with its reason; never counted as a pass. A check that did not run makes the run need attention too. |

Use internal words such as variant, lane, fan-out, worktree, branch, adopt, and discard in
code and APIs. On the product surface, prefer plain language. Git implementation details
must remain easy to reveal because they make the work inspectable and trustworthy.

## Runtime relationship

The one app does not replace Axocoatl's runtime strengths. It makes them legible:

- Actors provide durable agent execution and supervision.
- Memory and checkpoints let work survive beyond one request or process lifetime.
- The Session turn ledger preserves the canonical user-visible request, context, outcome, and
  lifecycle independently of the actor checkpoint cache.
- Session isolation bounds repository file, shell, and terminal tool execution to the chosen workspace.
- Heterogeneous providers let each attempt use a different local or remote model.
- A native turn runs its approved team in the Session controller: exact named
  dependencies activate Agents, direct-parent handoffs become durable causal evidence,
  and one requested revision can reactivate the affected downstream graph. A lead,
  including a Coordinator template, delegates tasks to read-only helper activations
  from approved Worker templates; each helper's limits are reserved from the lead's grant.
- Required checks and required review are completion conditions the host evaluates on
  the exact final tree; the lead cannot skip or answer them.
- Write scopes bound which paths an Agent's file tools may change. Read-only helpers run
  their shell under Linux Landlock (no writing, creating, renaming or deleting repository
  files, no TCP) on Linux 6.7+ and otherwise get no shell; run as root, or on macOS, that
  shell can still change permission bits and timestamps. A path-scoped writer's changes
  are checked after it finishes.
- The process-wide event feed carries the events Skills publish to triggers, webhooks,
  and retained API/WebSocket observers.
- MCP, Skills, and Automations extend what sessions and agents can do.

These are capabilities of one product. They should not compete as peer navigation
destinations.

## Definition of shipped

A feature is shipped in the app only when a person can discover it from the session,
complete it end to end, receive honest error and reconnect states, and return to the
session without changing products.

The following are necessary but not sufficient:

- a Rust type or store exists;
- a server endpoint exists;
- a custom element is defined or imported;
- a hidden legacy panel still contains the old controls;
- a unit test passes below the product seam.

Before deleting an older surface, inventory its capabilities and prove that each one is
reachable in `/`, or record an explicit product decision to remove it. Visual fusion without
runtime, state, and lifecycle fusion is not one product.

## Non-goals

- A generic consumer assistant or hosted account-first SaaS.
- A collection of framework primitives that requires users to assemble their own product.
- A second app for comparison, agents, automations, or the Agent graph.
- Pheromone/stigmergic coordination, evaluated and dropped 2026-09-29. It was the founding
  thesis and was built and measured; a single self-reviewing Agent matched the best team
  at 28–48% of the tokens.
- Hiding failures, git state, cost, or model choice to make the interface look simpler.
- Replacing the local-first default with a vendor-controlled runtime or data path.

Axocoatl can remain serious developer infrastructure and still have a first-class workbench.
The app is the operational face of the infrastructure, not a departure from it.
