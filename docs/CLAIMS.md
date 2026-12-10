# Claims ledger

Every public sentence about how well Axocoatl, a model or a setup performs is listed here
with the evidence behind it, the setup it was measured in, and its status. `BRAND.md`
sets the rule: a performance or quality claim needs a measured result, stated with its
setup and limits. This file is how a reader, or a reviewer of a change, checks that.

Covered surfaces: `README.md`, `llms.txt`, `docs/` (product, architecture and
troubleshooting documents), the documentation site (`sites/docs`) and the marketing site
(`sites/marketing`, except the release history on its changelog page). Text the product
itself shows, such as a warning message or a built-in loadout's description, is listed
too.

`sites/docs/scripts/check-content.mjs` enforces part of this on every docs build: each
`measured:` block on a public surface must have its id in this file, a withdrawn claim
must not reappear, a page that cites Claude Opus results must label them as Claude Code
subagents and not Axocoatl, and a page that cites measured review results next to
OpenRouter must say that OpenRouter reviewers were not measured.
`sites/marketing/scripts/validate.mjs` also refuses the withdrawn claim.
`scripts/check-copy-paste.mjs`, in the same docs gate, refuses "stronger" within five lines
of `gpt-oss:20b` outside a `measured:` block, `gpt-oss:120b` without its 96 GB note, and
the claims withdrawn for 1.5.0 below.

## Terms

- **Evidence** paths are in the `axocoatl-growth` repository, under `evidence/`, with
  the pre-registrations under `experiments/`. Each evidence directory holds the raw runs,
  logs and the analysis the numbers come from.
- **Harness** is what ran the agents:
  - *Axocoatl X.Y.Z*: a release build of Axocoatl, native Sessions, tools in rootless
    Podman, host-run checks. Only these are Axocoatl results.
  - *Plain loop*: a minimal agent loop written for the benchmark, calling Ollama
    directly, without Axocoatl.
  - *Claude Code subagents*: Claude Opus (`claude-opus-5-5`) agents started as workflow
    subagents of one Claude Code session, on the host, without Axocoatl. These are never
    Axocoatl results, and every public mention says so.
- **Status**:
  - *measured*: the number is what the evidence shows, for the setup stated;
  - *measured, exploratory*: measured, but the study was not pre-registered and says
    itself that it makes no claim; published only with that label;
  - *sensitivity analysis*: the pre-registered analysis could not decide it, and the
    number comes from an analysis the study names as such;
  - *withdrawn*: removed from public surfaces because nothing measured it;
  - *not measured*: a setup the product supports that has no measurement; public pages
    say so where it matters.

## Measured blocks

Public surfaces state measured numbers between markers (`<!-- measured: id -->` in
Markdown and HTML, `{/* measured: id */}` in MDX) so a block can be found and replaced in
one edit. Each id:

| Block id | Appears on | Claims |
| --- | --- | --- |
| `axocoatl-1.1.0 2026-10-01` | `README.md`, `llms.txt`, docs `understand/what-we-measured`, docs `workbench/fix-qa-audit`, marketing home, concepts and why pages | R1–R12 |
| `claude-code-subagents single-vs-multi 2026-10-06` | `llms.txt`, docs `understand/what-we-measured`, docs `workbench/fix-qa-audit` | S1–S6 |
| `claude-code-subagents qa 2026-10-04..06` | docs `understand/what-we-measured`, docs `workbench/fix-qa-audit` | Q1–Q6 |

## Review benchmark (R)

Pre-registered bank of 6 Python maintenance tasks, frozen 2026-09-22, scored by 25
withheld tests the agents never see. Writer qwen3-coder 30B on local Ollama, temperature
0, one run per task (n = 6 tasks × 1 run per arm). Evidence directory:
`evidence/benchmark-2026-10-01/` (its `README.md` maps each published sentence to a file).

| Id | Claim as published | Where | Evidence | Harness | Status |
| --- | --- | --- | --- | --- | --- |
| R1 | One Agent, one pass: 17 / 25 withheld tests | README, llms.txt, what-we-measured, fix-qa-audit, marketing home, concepts and why | `axocoatl-1.1.0/RESULTS-X32k.md`, arm A | Axocoatl 1.1.0 | measured |
| R2 | The same writer with a Required review by a stronger local model, gpt-oss 120B (up to 2 rounds): 19 / 25 at 2.6× the tokens (1,324,504 against 515,217) | same; the marketing why page as "a stronger, different reviewer took the same writer to 19 of 25, at 2.6 times the tokens" | `axocoatl-1.1.0/RESULTS-X32k.md`, arm X (reviewer `gpt-oss:axocoatl-review`, 32k context) | Axocoatl 1.1.0 | measured |
| R3 | The reviewer reported 15 defects and 14 were real; the writer applied the one false alarm, which cost a test; 6 real findings came in the last round, after which Axocoatl stops revising; one task went from 1/4 to 4/4 | README, llms.txt, what-we-measured, marketing home and concepts | `axocoatl-1.1.0/NOTES-X32k.md` (per-round table and totals) | Axocoatl 1.1.0 | measured |
| R4 | The same Agent reviews its own work: 17 / 25 at 3.5×; final files byte-identical to one pass | README, llms.txt, what-we-measured, marketing home and why ("Grading its own work added nothing") | `plain-loop/RESULTS.md`, arm B | Plain loop | measured |
| R5 | A fresh reviewer on the same model: 17 / 25 at 2.3×; it approved every change, including three with real defects | README, llms.txt, what-we-measured, marketing home, concepts and why (the why page gives the score and the approvals, not the token ratio) | `plain-loop/RESULTS.md`, arm C | Plain loop | measured |
| R6 | The same model writes its own tests (4 of 6 tasks run): one more test at 9× to 15×; when its tests failed it often rewrote the tests, not the code | README, what-we-measured | `plain-loop/FOLLOWUP.md`, arm D | Plain loop | measured |
| R7 | A stronger reviewer (gpt-oss 120B): 20 / 25 at 3.3×; 9 real defects, 2 false alarms | README, llms.txt, what-we-measured | `plain-loop/FOLLOWUP.md`, arm E | Plain loop | measured |
| R8 | A panel of three same-model critics: 17 / 25 at 4.7×; together with R4 and R5, "another look by the same model added nothing … at 2.3× to 4.7× the tokens" | fix-qa-audit | `walled-tests/panel-P-Q/PANEL.md`, arm P | Plain loop | measured |
| R9 | "Extra tokens helped when they bought a stronger model's judgment, not more looks from the same model." In README and on the marketing home also: "A stronger, different reviewer helped a small local writer; a second look from the same model didn't." | README, llms.txt, what-we-measured, marketing home | R1–R8 | Axocoatl 1.1.0 and plain loop | measured, for this bank and these two local models only |
| R10 | Axocoatl's token counts are higher than the plain loop's for the same work | what-we-measured | `axocoatl-1.1.0/NOTES-X32k.md`; `README.md` of the directory | Both | measured |
| R11 | Historical demo: a real Axocoatl 1.1.0 Session from the benchmark, trimmed and cropped to the conversation and agent graph but otherwise unedited; the poster shows round 1 asking for changes at 2:30. Retained as historical evidence. The homepage's current 1.5.3 dashboard demonstration is a separate functional example and does not extend the benchmark results. | Retired marketing clip `assets/demo/cross-model-review.mp4` and `.jpg`; current section `#cross-model-review` has its own recording provenance and artifact evidence | `axocoatl-1.1.0/NOTES-X32k.md` (invoice_settlement arm X, start and end trimmed); frames in `axocoatl-1.1.0/screens/`; current demonstration: `sites/marketing/assets/demo/dashboard-flow-1.5.3/`; earlier 1.5.0 demonstration retained at `sites/marketing/assets/demo/required-review-1.5/` | Historical benchmark: Axocoatl 1.1.0; current functional demonstration: Axocoatl 1.5.3 | Historical measured provenance retained; current demonstration makes no comparative result claim |
| R12 | Product text: the same-model warning, "A same-model second look measured no gain; choose a different reviewer model" (run warning) and "a same-model second look measured no gain" (loadout validation) | `crates/axocoatl-session/src/run_outcome.rs`, `crates/axocoatl-config/src/loadout.rs`; shown by the API, Settings, Team and budget, `axocoatl run` and the record | R4, R5, R8 | Plain loop | measured, for this bank only |

Limits stated on the public pages: one run per task, 6 tasks, one language, two local
models; tokens, not time or money; no estimate of run-to-run variance.

## Default team against one Agent (T)

| Id | Claim as published | Where | Evidence | Setup | n | Status |
| --- | --- | --- | --- | --- | --- | --- |
| T1 | On one small test task (two short modules with documented contracts; a local qwen3-coder 30B-class model; single runs), a single Agent was as accurate as the lead with helpers and used the fewest tokens | docs `understand/coordination`, `understand/what-we-measured`; `BRAND.md` | `evidence/launch-eval-1.1.0-2026-09-30/README.md` (results table and "Honest reading") | `qwen3-coder:30b` on local Ollama, temperature 0; Axocoatl `release/1.1.0` builds | 4 runs, one per arm per build | measured |
| T2 | When the lead asked the reviewer helper to check its change, the reviewer found real defects the tests did not catch, though not every time | docs `understand/coordination` | same | same | same | measured |
| T3 | One Agent is the cheaper choice for small tasks; helpers and review cost extra tokens | README, llms.txt, docs index, `configure/agents`, `understand/coordination`, `understand/what-we-measured`, marketing home | T1; R4–R8 | same | same | measured, for small tasks with a local 30B-class model |
| T4 | A single Agent that reviewed its own work matched the best stigmergic team's score at 28–48% of the tokens | docs `understand/what-we-measured`, `docs/PRODUCT.md` (non-goals) | `evidence/signal-field-live-2026-09-28/README.md`, `solo-review-control/SUMMARY.md` (407,280 tokens against runs 6 and 10) | `qwen3-coder:axocoatl-launch` on local Ollama; Axocoatl development build (`codex/session-coordination-lattice`) | single runs | measured |

## One agent or several, same model (S)

Pre-registered study (`experiments/single-vs-multi/PREREGISTRATION.md`, Amendments 1 and
2). One agent (SOLO) against a planning agent, 2 to 6 parallel workers in isolated copies
and an integrating agent (ORCH), every agent Claude Opus (`claude-opus-5-5`, effort
`xhigh`) in Claude Code 2.1.286 as workflow subagents. Evidence:
`evidence/single-vs-multi/RESULTS.md`. Harness: **Claude Code subagents, not Axocoatl.**

| Id | Claim as published | Where | Evidence | n | Status |
| --- | --- | --- | --- | --- | --- |
| S1 | On work that fits in one context (research, independent modules, a coupled feature change), one agent and several both scored 100%; what-we-measured names the research work as 40 questions | llms.txt, what-we-measured, fix-qa-audit | Tables 2 and 4 (40/40 research answers per run) | research 5 pairs; parallel-code 2 pairs; coupled-code 2 pairs (protocol analysis; Table 5 with 5 pairs each agrees) | measured (a tie at the ceiling: it cannot show a difference either way) |
| S2 | There, several agents took 1.6× to 4.9× as long | same | Table 4: 1.58× (parallel-code), 3.59× (research), 4.93× (coupled-code) | same | measured; the parallel-code and coupled-code verdicts rest on 2 pairs each |
| S3 | …and used 4× to 5.5× the tokens | same | Table 4, tokens without cache reads: 4.04×, 5.20×, 5.53× | same | measured |
| S4 | On an audit larger than one context (5.2 to 5.7 million characters of source, 150 planted defects over 5 instances), recall was 11 points higher (99% against 87%; interval +4 to +19 points); fix-qa-audit adds that the planning agent used six workers there | same; in words without numbers in `CHANGELOG.md` (1.3.0, `audit`) | "The answer" and "Large-audit" sections: recall 0.987 against 0.873, +11.3 points, 97.06% interval [+4.0, +19.3]; the split ORCH chose: 6 workers on the large audit | 5 blocks with the excluded attempts put back; 0 valid pairs under the protocol | **sensitivity analysis**: the pre-registered exclusion rule excluded 9 of 10 attempts |
| S5 | …precision 8 points lower, about 3× the tokens and the same wall-clock time | same; "about three times the tokens" in `CHANGELOG.md` (1.3.0, `audit`) and the `audit` built-in's description (P1) | precision 0.853 against 0.937 (−8.4 points [−17.8, +1.4]); tokens without cache reads 3.01× [2.66, 3.68]; wall-clock 0.92× [0.85, 1.03] | same | sensitivity analysis |
| S6 | "Several agents paid off only where one agent could not hold the work, and there they traded precision and tokens for recall." | what-we-measured | S1–S5, Q1–Q5 | as above | measured interpretation, Claude Code subagents only |

## QA studies (Q)

Harness: **Claude Code subagents, not Axocoatl**; model Claude Opus (`claude-opus-5-5`).
Every finding had to come with an executable reproduction that a validator re-ran.

| Id | Claim as published | Where | Evidence | n | Status |
| --- | --- | --- | --- | --- | --- |
| Q1 | On a web app with 16 planted bugs, one explorer found 97.5% of the bugs at 98.8% precision | what-we-measured, fix-qa-audit | `evidence/qa-web-bench-frontier/RESULTS.md`, arm CS | 5 runs | measured, exploratory |
| Q2 | Adding a verifier gave 100% and 100%, but it removed nothing: the reports were already at 100% and 100% before it ran | same | same, arms CV and CVP (CV's reports before the verifier) | 5 runs | measured, exploratory |
| Q3 | A lead with two scouts found 98.8% at 95.7% precision with 2.1× the tokens | same | same, arm CT (10,678,788 against 5,162,563 mean tokens per run) | 5 runs | measured, exploratory |
| Q4 | On a larger app with 66 planted bugs, a lead with three scouts found 2.3 points more than one explorer, not significant (p = 0.77) | same | `evidence/qa-team-scale/RESULTS.md`, block 2 primary test: +0.023, 95% CI [−0.038, 0.094], exact permutation p = 0.7742; pre-registration `experiments/qa-team-scale/PREREGISTRATION.md` | SOLO 10 runs, TEAM 5 runs (11 TEAM attempts set aside, mostly for running on two models) | measured |
| Q5 | …and used 31% more tokens | same | same: 20.14 M against 15.38 M tokens per run | same | measured |
| Q6 | In every setup each finding had to come with an executable reproduction | fix-qa-audit | the two studies' designs (`experiments/qa-web-bench/FRONTIER-ADDENDUM.md`, `experiments/qa-team-scale/PREREGISTRATION.md`) | — | design fact |

## Product text that cites a measurement (P)

| Id | Text | Where | Basis | Status |
| --- | --- | --- | --- | --- |
| P1 | `audit` built-in description: "Measured with Claude Code subagents, not Axocoatl: about three times the tokens of one agent (a sensitivity analysis)" | `crates/axocoatl-config/loadouts/audit.yaml`, shown by `GET /api/loadouts`, Settings and `axocoatl loadouts` | S4, S5 | sensitivity analysis, Claude Code subagents; the description carries the label itself, as do the docs page `workbench/fix-qa-audit` and the file's header comment. |
| P2 | The same-model warning | see R12 | R4, R5, R8 | measured, plain loop |

## Withdrawn claims

| Claim | Where it was | Why withdrawn | Replaced by |
| --- | --- | --- | --- |
| "Small local models are a first-class target." | `README.md` (Any model, per Agent), `docs/PRODUCT.md` (One product); repeated as the `llms.txt` bullet "Small local models:", the docs heading "Reliability for small local models" (`understand/architecture`), "Small local models get specific handling" (marketing home), "Native execution handles small local models specifically" (marketing concepts), "Native activations are built to keep working on small local models" (`docs/ARCHITECTURE.md`) and the advice "short, plain instructions suit small local models" (docs `configure/agents`) | Nothing measured that small local models do well in Axocoatl. The measurements that exist point the other way for hard work: through Axocoatl, a local gpt-oss 120B explorer found 1% to 4% of 16 planted bugs in every QA setup tried (`evidence/qa-web-bench/RESULTS.md`, arms A0–A4, 3 to 6 runs each, pre-registered). | The mechanisms, stated as mechanisms: an early stream end and a transient provider failure are retried once, older tool output is masked, an overflowing request is trimmed, and what still fails is recorded as not covered. |
| An example `axocoatl run` summary: a `pages.py` fix "approved after 2 of 3 rounds by ollama:gpt-oss:20b", 412,907 input tokens | `README.md`, marketing home | It was written to show the format; no run printed it. | A summary labelled as the format, not a measurement (see Not measured). |
| "A local writer. A stronger reviewer." and "a local writer can be reviewed by a stronger model" for the setup the commands use | marketing home, `README.md`, `llms.txt`, docs index card, `configure/cross-model-review` (also "Bigger local model", "Strong reviewer") | The commands' reviewer, `gpt-oss:20b`, is smaller than the 30B writer and unmeasured; only the gpt-oss 120B reviewer was measured (R2, R7). | "A different reviewer"; the measured 120B results keep their wording. |
| "If the project stopped tomorrow, the executable you have would keep running" | marketing why page | 1.4.0 refused the Ollama Homebrew installed within days, because native Ollama Sessions accepted only the audited release line; 1.5.0 still refuses a new major Ollama release. | "Your receipts keep verifying offline with the executable you have" and the Ollama version policy as it is: 0.40.6 and later 0.x releases, a newer minor only through the contract probes, a new major release needing a newer Axocoatl. |
| `axocoatl run` "from a shell or a CI job", and "every finished run gets a receipt" | docs index, `configure/loadouts`, marketing install, `README.md`, `llms.txt`, marketing home and concepts | When it was withdrawn, no hosted CI runner had run `axocoatl run`. The 1.5.0 release gate's CI leg now runs it on GitHub's Ubuntu runners, but only against a scripted model server, so a CI job with real models is still not verified. Workbench turns in those releases got no receipt. | "From your shell"; loadout receipts are verified separately. A pre-admission refusal has none; signing/storage failure records `receipt_unavailable` without changing the run verdict. |
| A hosted reviewer through OpenRouter presented as part of the measured cross-model result | docs `configure/cross-model-review` (description and introduction), `understand/what-we-measured` ("How this maps to Axocoatl"), docs index card, `README.md` and `llms.txt` measured sections, marketing home and concepts pages | The measured cross-model result (R2, R7) used a local gpt-oss 120B reviewer. No OpenRouter reviewer was measured. | How to configure an OpenRouter reviewer stays documented; every page that cites the measured result says the reviewer was local and that OpenRouter reviewers were not measured. |

## Public copy corrections (2026-10-27)

The marketing and first-run documentation revision keeps the receipt positioning
and changes no runtime behavior. Claims were checked against the released 1.5.0
implementation:

- `bootstrap_receipts.rs::seal_or_warn` records signing/storage failures separately
  from a run's verdict. Public copy no longer promises a receipt for every run.
- Required writer/check/reviewer behavior is scoped to the fix family; `qa` and
  `audit` use their own roles and acceptance rules. Onboarding requires different
  writer and reviewer models. Runs refuse a same-model pair inherited from setup;
  explicitly choosing both models permits it with a warning.
- Native context fitting can still return `ContextLimitExceeded` when protected
  context cannot fit. Trimming is described as conditional, not a guarantee.
- First-run examples use `onboard --start none` before doctor/dev; interactive
  onboarding otherwise defaults to starting the foreground daemon itself.
- Provider examples retain repository tools, introductory Agent examples do not
  refer to an undefined planner, and source builds include an installation step.
- On this date, the homepage showed actual 1.5 dashboard screenshots and a UI navigation
  recording of the saved local fixture run
  `run-a2c57675-d55d-4abb-9993-d0c27d4a6fd3`. The installed capture binary matches
  the frozen release binary. The request, changed file, host check, required review
  and receipt belong to that same run. No model was rerun for capture; the recording
  shows navigation of completed work, not execution time. It was launched from the
  CLI, then opened in the dashboard. The Qwen3-Coder 30B writer and GPT-OSS 20B
  reviewer used no helpers; two recovered reviewer tool errors remain disclosed.
  Screenshot bytes, capture times, actual frame timings and media hashes are bound
  by `sites/marketing/assets/demo/dashboard-1.5/provenance.json`. This is one
  functional example, not comparative evidence of model quality.
- On this date, the first-Session docs used the original signed 1.5 Safari workbench captures:
  one native OpenRouter GPT-OSS 120B Agent, no helpers, required review or host-run
  required checks. They are distinct from the local headless run on the homepage.
  Captions do not present the Agent's test claim as a host-enforced check or add a
  receipt to that historical Session.

## Receipt capture wording correction (2026-10-28)

General receipt descriptions must not say all covered file hashes came from the tree
the checks judged. `run_attribution.rs::receipt_files` selects a judged capture, an
after capture or a workspace-at-finish read. Individual `files.read_at_finish` paths
can also differ in capture timing. Verification compares covered files with the
signed digests; the receipt's source and coverage fields describe what those digests
represent. Marketing, README, product guidance and the receipt documentation now
state that boundary. The published paging demonstration has complete
`judged_capture` coverage with no paths read at finish; its recorded result is unchanged.

The same review reproduced a separate restart-recovery defect in the released
runtime: a staged passing receipt could remain visible beside a recovered error
Outcome when resealing failed. The local correction retains staged bytes privately
and suppresses receipt reads whenever the final Outcome records
`receipt_unavailable`, including legacy records. The 1.5.1 implementation contains
this correction;
the original demonstrated receipt's valid signature and covered-file result do not
establish that restart behavior was correct.

## Native dashboard turn receipts (2026-10-29)

The new native receipt path exposes **Signed receipt** beneath a finished dashboard
turn and in History. Download signs retained terminal turn evidence on request and
binds the statement to the turn, its revision and graph revision. It does not read current
checkout bytes when someone downloads a receipt later. Required checks and review
remain opt-in and are recorded according to what actually ran; a signature does not
make an unconfigured check pass. Missing captured hashes remain incomplete.

The supporting product-seam regression starts the request with the visible
Conversation Send control, runs a real repository edit and host check against a
scripted provider, downloads the actual receipt and checks its signature and files
with the offline CLI. That is a mechanism regression, not model-quality evidence.
Existing 1.5.0 recordings and their provenance remain historical and are not
relabelled as demonstrations of this added receipt path.

## Current dashboard walkthrough (2026-10-29)

The current marketing, first-Session, required-review and receipt videos, plus
README posters and chapter links, use
`sites/marketing/assets/demo/dashboard-flow-1.5.3/`. The actual released 1.5.3 app
was operated in explicit Dark mode from Workspace opening and Session/team setup
through the request, work, file inspection and receipt download. The recording is
edited; source frames, timing and render hashes remain in its provenance.

This prepared pagination task uses a local GPT-OSS 20B Lead and local Qwen3-Coder
30B required read-only reviewer, with the host-required `npm run test` check and
no helpers or hosted model calls. The first attempt removed an existing test and
its reviewer failed on malformed tool output. The operator explicitly finished
that attempt, inspected the files and requested a correction. The corrected task
passed its host check and was approved in its required review's second round.
An offscreen configuration change was attempted, but the Session retained its
original Qwen reviewer definition; the record does not claim a same-model review.

The capture preserves the failed attempt and its partial receipt separately from
the corrected task and its downloaded receipt. `artifact-evidence.json` retains
both attempted artifacts and independent assessment; the media verifier binds
the signed receipts to their own evidence and covered files. The final receipt
covers `test/paginate.test.js`, the file changed in the corrected turn. The earlier
receipt covers the earlier source and test changes; neither is relabelled as a
receipt for all work in the Session. This is one recovered
functional demonstration. It is not a one-prompt success, performance measurement,
or evidence that this model pair improves quality. Historical 1.5.0 recordings and
the 1.1.0 comparison retain their original versions and provenance.

## Not measured

These are supported and documented, and have no measurement. Public pages do not make
quality or performance claims about them.

- Runs of the built-in `fix`, `qa` and `audit` loadouts through Axocoatl 1.3.0 or 1.4.0,
  of the built-in `fix-claude-code` and `fix-codex` (1.4.0), and of any `custom` loadout.
  The S and Q studies shaped their design; they were not run through Axocoatl. The
  built-ins' default writer models (`anthropic:sonnet`, `openai:gpt-6.1-sol`) and
  budgets are choices, not measurements.
- External agents (Claude Code CLI, Codex CLI) run inside an Axocoatl Session.
- The dashboard receipt shown on the marketing homepage belongs to the current
  1.5.3 task recorded above. It illustrates the workflow and recorded facts, not
  model quality.
- The e2e check (tester-army/e2e) as a required check.
- Any reviewer or Agent through OpenRouter.
- `gpt-oss:20b` as the reviewer of a `qwen3-coder:30b` writer, the pair the commands use and
  onboarding offers on a 48 GB Mac. It is smaller than its writer. How well it reviews has
  not been measured, and each page that presents it as the reviewer onboarding offers
  says so: the README, `llms.txt`, the docs' install, onboarding, loadouts, providers,
  Fix/QA/Audit and cross-model review pages, and the marketing home, install and
  changelog pages (reference pages that show it in an example command or configuration
  do not). The 1.5.0 release gate requires `axocoatl run fix` with the local models
  onboarding sets up to pass end to end on a Mac on Apple silicon (path `C1-local` in
  `docs/RELEASE_GATE.md`; the signed evidence bundle goes under
  `release-evidence/1.5.0/`; onboarding installs Podman with Homebrew, one of the path's
  required steps, only on Apple silicon). Its steps check neither which models
  onboarding chose nor the Mac's memory: the evidence records both (each run's receipt
  names its models, the path's host record the memory), and no page says what they
  were. Such a pass would show that those models run there, not how well the reviewer
  reviews.
- What the 1.5.0 release gate's other paths ran on beyond what their steps checked: the
  Linux path (`D1`) was to run as a new user made with `adduser` in a new Ubuntu 24.04
  VM, as the gate's instructions say, but its steps checked only that the account
  started without Axocoatl, its data or stored secrets, or Podman, not that the user was
  new, nor the system or its architecture. So the pages name the new user and Ubuntu
  24.04 only as what the instructions use; the evidence records the system and the
  account.
- A record for every run: the 1.5.0 gate verified the receipt and the record of each
  run on the fixtures, but of each timed run on a real repository (`C1-real-repo`) only
  the receipt, and of the `--keep pr` run only the receipt, which the verify-receipt
  Action checked. The pages say which.
- The `axocoatl run` summary on the README and the marketing home page is an example of
  the format `axocoatl run fix` prints (a small Go repository whose check is
  `go test ./...`, `qwen3-coder:30b` writing and `gpt-oss:20b` reviewing), not a
  measurement.
- Speed of helpers or of parallel workers through Axocoatl (no speed claims).
- `axocoatl run` in a hosted CI job with real models. It is not built for 1.5.0 either:
  there is no action that runs it and no way to import a CI signing key; only the
  verify-receipt Action, which checks a receipt in a pull request on GitHub, is.
- Whether the default team, or any team, beats one Agent through Axocoatl beyond T1.

## Adding a claim

1. Measure it, with the setup written down before the run where possible.
2. Put the evidence in `axocoatl-growth/evidence/<study>/`, with a `README.md` that maps
   each sentence you intend to publish to a file.
3. Add a row here: the exact claim, where it appears, the evidence file, the model and
   harness, n and status.
4. On the public surface, put the numbers between `measured:` markers with an id listed
   above, state the setup and limits next to them, and label anything not run through
   Axocoatl with its harness.
5. Run `npm run check:content` in `sites/docs` and `node sites/marketing/scripts/validate.mjs`.


## Sandbox and receipt-runtime scope correction (2026-10-30)

Native Session repository tools and headless loadout runs use local rootless Podman.
Compatibility Sessions can use the opt-in E2B Cloud backend. Public copy must not
say that every Session uses Podman. The implementation distinguishes both backends
in `crates/axocoatl-isolation/src/session_sandbox.rs`; the compatibility path is
documented in `sites/docs/src/content/docs/configure/sandboxes.mdx`.

Loadout receipts can retain the unaudited marker for accepted Ollama versions newer
than the audited 0.40 line. Native dashboard-turn receipts do not retain runtime
versions (`crates/axocoatl-daemon/src/bootstrap_native_receipts.rs`, program version
projection), as stated in the receipt reference. Do not generalize the loadout
marker to native-turn receipts. These corrections change copy only; they do not
change sandbox behavior, version acceptance or receipt generation.
