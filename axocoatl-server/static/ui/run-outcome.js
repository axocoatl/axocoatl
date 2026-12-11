import { adopt } from './sheets.js';

/**
 * `<ax-run-outcome>` — the Outcome of one loadout run, as `axocoatl run`
 * reports it: verdict and exit code, the required checks with their report
 * test cases, the review rounds, the writer's adjudications (missing ones in
 * red), findings with their reproduction classification ("fails on clean
 * build" as its own label), everything not covered and why, audit areas
 * whose findings could not be read (with the worker's answers), the run's notes
 * (what was neither a gap nor a warning), warnings (the same-model reviewer
 * warning included), usage (a known subtotal when
 * incomplete, naming the calls that did not report, and a cost the run does not know as such), the network summary, the run's signed receipt
 * (the key that signed it, the files it covers and a download link, or why there is none), a link to
 * download the record bundle and Keep as PR (`<ax-keep-pr>`, workstream keep).
 *
 * @element ax-run-outcome
 * @attr {string} run-id  The run to show; the panel reads `/api/runs/{id}`.
 * @prop {object} status  A `RunStatusView` to show without fetching.
 */

const CSS = `
:host { display: block; color: var(--text); font: var(--fs-sm)/var(--lh-body) var(--font-sans); }
* { box-sizing: border-box; }
section { margin: 0 0 var(--sp-4); }
h3 { margin: 0 0 var(--sp-2); font-size: var(--fs-xs); letter-spacing: .06em; text-transform: uppercase; color: var(--muted); }
.verdict { display: flex; flex-wrap: wrap; align-items: center; gap: var(--sp-2); margin-bottom: var(--sp-3); }
.verdict strong { font-size: var(--fs-lg); font-weight: var(--fw-medium); }
.badge { display: inline-flex; padding: 2px 8px; border-radius: var(--r-pill); background: var(--bg-3); color: var(--muted); font-size: var(--fs-xs); }
.badge.pass { color: var(--ok); background: rgba(var(--axo-jade-rgb), .16); }
.badge.fail, .badge.error { color: var(--err); background: rgba(226, 106, 106, .13); }
.badge.attention, .badge.interrupted { color: var(--warn); background: rgba(var(--axo-bronze-rgb), .16); }
.badge.clean { color: var(--muted); background: var(--bg-3); }
ul { margin: 0; padding-left: 1.2em; }
li { margin: 2px 0; overflow-wrap: anywhere; }
table { width: 100%; border-collapse: collapse; font-size: var(--fs-sm); }
th, td { padding: 5px var(--sp-2); border-bottom: 1px solid var(--border); text-align: left; vertical-align: top; overflow-wrap: anywhere; }
th { color: var(--muted); font-size: var(--fs-xs); font-weight: var(--fw-medium); }
tr.missing td { color: var(--err); }
tr.missing td.decision { font-weight: var(--fw-medium); }
.mono { font-family: var(--font-mono); font-size: var(--fs-xs); }
.muted { color: var(--muted); }
.warning { padding: var(--sp-2) var(--sp-3); border-radius: var(--r-md); color: var(--warn); background: rgba(var(--axo-bronze-rgb), .12); margin-bottom: var(--sp-1); }
.error { padding: var(--sp-2) var(--sp-3); border-radius: var(--r-md); color: var(--err); background: rgba(226, 106, 106, .1); white-space: pre-wrap; overflow-wrap: anywhere; }
details { margin: var(--sp-1) 0; }
summary { cursor: pointer; }
pre { white-space: pre-wrap; overflow-wrap: anywhere; background: var(--bg); padding: var(--sp-2); border-radius: var(--r-sm); max-height: 240px; overflow: auto; font: var(--fs-xs) var(--font-mono); }
.actions { display: flex; flex-wrap: wrap; gap: var(--sp-2); align-items: center; }
a.download, a.receipt-download { color: var(--accent); }
.receipt .mono, .actions .mono { min-width: 0; overflow-wrap: anywhere; }
`;

const el = (tag, className, text) => {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined && text !== null) node.textContent = String(text);
  return node;
};

const VERDICT = {
  pass: ['Pass', 'pass'],
  checks_failed: ['Checks failed', 'fail'],
  needs_attention: ['Needs attention', 'attention'],
  interrupted: ['Interrupted', 'interrupted'],
  writer_unresponsive: ['Writer stopped responding', 'attention'],
  error: ['Could not run', 'error'],
};

const REPRO = {
  confirmed: ['confirmed', 'fail'],
  fails_on_clean_build: ['fails on clean build', 'clean'],
  reproduced: ['reproduced (no reference build)', 'attention'],
  not_reproduced: ['not reproduced', 'clean'],
  repro_error: ['reproduction error', 'error'],
  missing: ['no reproduction', 'error'],
};

/** Where a receipt's file digests come from (`predicate.files.source`). */
const RECEIPT_SOURCE = {
  judged_capture: 'as the required checks judged them',
  after_capture: 'as the last writer left them',
  workspace_at_finish: 'as read when the run finished',
};

/** The first 16 hex characters of a `sha256:<hex>` key id. */
export function shortKeyId(keyId = '') {
  return String(keyId).replace(/^sha256:/, '').slice(0, 16);
}

const CHECK = {
  passed: ['passed', 'pass'],
  failed: ['failed', 'fail'],
  timed_out: ['timed out', 'fail'],
  not_run: ['not run on the final result', 'attention'],
  unavailable: ['record unavailable', 'attention'],
};

/**
 * The cost in words: what the run cost, marked when part of it is computed
 * from reported tokens at list prices (`cost_computed`, a Codex writer's),
 * or, when a call's cost is not known (`cost_known: false`, such as a Codex
 * writer on a model without a price), what the run's grants reserved for
 * it, never shown as a price.
 */
export function costText(usage = {}) {
  const cost = Number(usage.cost_microunits) || 0;
  const dollars = `$${(cost / 1e6).toFixed(4)}`;
  if (usage.cost_known !== false) {
    return usage.cost_computed === true
      ? `${dollars} (includes cost computed from reported tokens at list prices)`
      : dollars;
  }
  return cost > 0 ? `cost unknown (reserved up to ${dollars})` : 'cost unknown';
}

/** Most calls the usage line names among those that reported no usage. */
const UNREPORTED_SHOWN = 3;

/**
 * Usage in words, saying when the numbers are only a known subtotal and,
 * when the Outcome names them (`unreported`), which calls reported no
 * usage or no cost. This mirrors `RunUsage::text`
 * (crates/axocoatl-session/src/run_outcome.rs), as the run summary and
 * JUnit print it.
 */
export function usageText(usage = {}) {
  const text = `${usage.input_tokens || 0} input + ${usage.output_tokens || 0} output tokens, ${costText(usage)}`;
  const retries = usage.retries ? `, ${usage.retries} provider retr${usage.retries === 1 ? 'y' : 'ies'}` : '';
  const unreported = Array.isArray(usage.unreported) ? usage.unreported.map(String) : [];
  if (usage.complete !== false) return `${text}${retries}`;
  if (unreported.length === 0) return `${text}${retries} (known subtotal: some usage was not reported)`;
  const named = unreported.slice(0, UNREPORTED_SHOWN);
  if (unreported.length > UNREPORTED_SHOWN) named.push(`and ${unreported.length - UNREPORTED_SHOWN} more`);
  return `${text}${retries} (known subtotal: usage or cost not reported for ${named.join('; ')})`;
}

const asciiLower = (text) => text.replace(/[A-Z]/g, (letter) => letter.toLowerCase());
const asClass = (text) => text.replace(/[ -]/g, '_');

/**
 * Why an area was not covered, in one line: `<class>: <detail>`. This
 * mirrors `NotCovered::reason` (crates/axocoatl-session/src/run_outcome.rs),
 * the one rendering the run summary, its progress lines, JUnit and Keep as
 * PR use: the class is said once (a detail that already starts with it is
 * not prefixed again), and an empty detail leaves the class alone.
 */
export function notCoveredReason(entry = {}) {
  const cls = String(entry.class || 'other');
  let detail = String(entry.detail ?? '').trim();
  const colon = detail.indexOf(':');
  if (colon >= 0 && asClass(asciiLower(detail.slice(0, colon).trim())) === cls) {
    detail = detail.slice(colon + 1).trim();
  } else if (asciiLower(asClass(detail)) === asciiLower(cls)) {
    detail = '';
  }
  return detail ? `${cls}: ${detail}` : cls;
}

export class AxRunOutcome extends HTMLElement {
  static get observedAttributes() { return ['run-id']; }

  #root;
  #status = null;
  #error = '';
  #generation = 0;
  #keepLoaded = null;

  constructor() {
    super();
    this.#root = this.attachShadow({ mode: 'open' });
    adopt(this.#root, CSS);
  }

  get runId() { return this.getAttribute('run-id') || ''; }
  set runId(value) { if (value) this.setAttribute('run-id', value); else this.removeAttribute('run-id'); }

  get status() { return this.#status; }
  set status(value) {
    this.#status = value || null;
    this.#error = '';
    this.#render();
  }

  attributeChangedCallback() { if (this.isConnected) void this.refresh(); }
  connectedCallback() { if (this.runId && !this.#status) void this.refresh(); else this.#render(); }

  /** Read the run again. */
  async refresh() {
    const id = this.runId;
    if (!id) return;
    const generation = ++this.#generation;
    try {
      const response = await fetch(`/api/runs/${encodeURIComponent(id)}`);
      const body = await response.json().catch(() => null);
      if (generation !== this.#generation) return;
      if (!response.ok) throw new Error(body?.error || `HTTP ${response.status}`);
      this.#status = body;
      this.#error = '';
    } catch (error) {
      if (generation !== this.#generation) return;
      this.#error = error.message || String(error);
    }
    this.#render();
  }

  #section(title) {
    const section = el('section');
    section.dataset.section = title.toLowerCase().replace(/[^a-z]+/g, '-');
    section.append(el('h3', '', title));
    this.#root.append(section);
    return section;
  }

  /**
   * The Receipt line: the key that signed the run, the files it covers and
   * a download of the envelope, or why the run has none.
   */
  #renderReceipt(status, outcome) {
    const section = this.#section('Receipt');
    const receipt = status.receipt;
    if (!receipt) {
      const unavailable = outcome.warnings?.find((warning) => warning.code === 'receipt_unavailable');
      section.append(unavailable
        ? el('div', 'warning receipt-missing', `No receipt: ${unavailable.message}`)
        : el('p', 'muted receipt-missing', 'No receipt: this run finished before Axocoatl signed receipts.'));
      return;
    }
    const files = Number(receipt.files) || 0;
    const removed = Number(receipt.removed) || 0;
    const line = el('p', 'receipt');
    line.dataset.keyId = receipt.key_id;
    line.append('Signed by key ', el('span', 'mono', shortKeyId(receipt.key_id)),
      `: ${files} file${files === 1 ? '' : 's'} covered ${RECEIPT_SOURCE[receipt.source] || `(${receipt.source})`}`
      + `${removed ? `, ${removed} removed` : ''}.`);
    if (!receipt.complete) line.append(' ', el('span', 'badge attention', 'not every changed path is covered'));
    section.append(line);
    const actions = el('div', 'actions');
    const link = el('a', 'receipt-download', 'Download receipt');
    link.href = `/api/runs/${encodeURIComponent(outcome.run_id)}/receipt`;
    link.setAttribute('download', `${outcome.run_id}.receipt.dsse.json`);
    actions.append(link, el('span', 'muted mono', receipt.statement_sha256 || ''));
    section.append(actions, el('p', 'muted',
      'Check it with axocoatl receipt verify FILE --keys TRUSTED_KEYS --repo CHECKOUT, where TRUSTED_KEYS is a file of the receipt keys you trust. '
      + 'It verifies which trusted key signed these facts and whether the covered files match their recorded hashes. '
      + 'The receipt identifies the file source and any exceptions; it does not prove that the change is correct.'));
  }

  #render() {
    this.#root.replaceChildren();
    if (this.#error) {
      this.#root.append(el('div', 'error', `The run could not be read: ${this.#error}`));
      return;
    }
    const status = this.#status;
    if (!status) {
      this.#root.append(el('p', 'muted', 'No run selected.'));
      return;
    }
    const outcome = status.outcome;
    const head = el('div', 'verdict');
    if (!outcome) {
      head.append(el('strong', '', 'Running'), el('span', 'badge', status.state), el('span', 'muted', status.phase || ''));
      this.#root.append(head);
      return;
    }
    const [label, tone] = VERDICT[outcome.verdict] || [outcome.verdict, ''];
    head.append(el('strong', '', label), el('span', `badge ${tone}`, `exit ${outcome.exit_code}`),
      el('span', 'badge', `${outcome.loadout.id}@${outcome.loadout.version}`));
    head.dataset.verdict = outcome.verdict;
    this.#root.append(head);
    if (outcome.error) this.#root.append(el('div', 'error', outcome.error));
    if (outcome.attention?.length) {
      const list = el('ul');
      for (const reason of outcome.attention) list.append(el('li', '', reason));
      this.#section('Needs attention').append(list);
    }
    if (outcome.warnings?.length) {
      const section = this.#section('Warnings');
      for (const warning of outcome.warnings) {
        const box = el('div', 'warning', warning.message);
        box.dataset.code = warning.code;
        section.append(box);
      }
    }
    const checks = this.#section('Checks');
    if (!outcome.checks?.length) checks.append(el('p', 'muted', 'No required checks.'));
    for (const check of outcome.checks || []) {
      const [state, tone] = CHECK[check.state] || [check.state, ''];
      const details = el('details');
      details.dataset.check = check.name;
      const summary = el('summary');
      summary.append(el('span', 'mono', check.name), ' ', el('span', `badge ${tone}`, state));
      if (check.exit_code !== undefined && check.exit_code !== null) summary.append(' ', el('span', 'muted', `exit ${check.exit_code}`));
      if (check.report) {
        summary.append(' ', el('span', 'muted', `report: ${check.report.passed} passed, ${check.report.failed} failed, ${check.report.skipped} skipped, ${check.report.errors} errors`));
      }
      details.append(summary, el('p', 'mono', check.argv.join(' ')));
      if (check.reason) details.append(el('p', 'muted', check.reason));
      if (check.report?.tests?.length) {
        const table = el('table');
        table.innerHTML = '<thead><tr><th>Suite</th><th>Test</th><th>Status</th><th>Message</th></tr></thead><tbody></tbody>';
        for (const test of check.report.tests) {
          const tr = el('tr');
          tr.append(el('td', '', test.suite), el('td', '', test.name), el('td', '', test.status), el('td', 'muted', test.message || ''));
          table.tBodies[0].append(tr);
        }
        details.append(table);
      }
      if (check.stdout_tail || check.stderr_tail) details.append(el('pre', '', `${check.stdout_tail || ''}${check.stderr_tail ? `\n${check.stderr_tail}` : ''}`));
      checks.append(details);
    }
    const review = this.#section('Review');
    if (!outcome.review) review.append(el('p', 'muted', 'No required review.'));
    else {
      const r = outcome.review;
      review.append(el('p', '', `${r.state} after ${r.rounds.length} of ${r.max_rounds} rounds by ${r.reviewer.provider}:${r.reviewer.model}. ${r.reason}`));
      for (const round of r.rounds) {
        const details = el('details');
        details.append(el('summary', '', `Round ${round.round}: ${round.verdict}${round.continued ? ' · sent back to the writer' : ''}`));
        details.append(el('pre', '', round.findings_text || '(no findings)'));
        review.append(details);
      }
    }
    if (outcome.adjudications?.length) {
      const section = this.#section('Adjudications');
      const table = el('table', 'adjudications');
      table.innerHTML = '<thead><tr><th>Finding</th><th>Decision</th><th>Reason</th></tr></thead><tbody></tbody>';
      for (const item of outcome.adjudications) {
        const tr = el('tr', item.decision === 'missing' ? 'missing' : '');
        tr.append(el('td', '', `Round ${item.round} ${item.finding_id}: ${item.finding}`),
          el('td', 'decision', item.decision),
          el('td', '', item.decision === 'missing' ? 'The writer did not answer this finding.' : item.reason));
        table.tBodies[0].append(tr);
      }
      section.append(table);
    }
    if (outcome.findings?.length) {
      const section = this.#section('Findings');
      const list = el('ul');
      for (const finding of outcome.findings) {
        const li = el('li');
        li.dataset.finding = finding.id;
        const repro = finding.repro?.classification;
        const [label, tone] = REPRO[repro] || [finding.source, ''];
        li.append(el('strong', '', `${finding.id} ${finding.title}`), ' ', el('span', `badge ${tone}`, label));
        if (finding.area) li.append(' ', el('span', 'muted', finding.area));
        if (finding.detail) li.append(el('div', 'muted', finding.detail));
        if (finding.repro?.path) li.append(el('div', 'mono', finding.repro.path));
        list.append(li);
      }
      section.append(list);
    }
    if (outcome.not_covered?.length) {
      const section = this.#section('Not covered');
      const list = el('ul');
      for (const entry of outcome.not_covered) {
        const li = el('li', '', `${entry.area}: ${notCoveredReason(entry)}`);
        li.dataset.class = entry.class;
        list.append(li);
      }
      section.append(list);
    }
    if (outcome.unreadable_findings?.length) {
      const section = this.#section('Findings unreadable');
      for (const entry of outcome.unreadable_findings) {
        const details = el('details');
        details.dataset.unreadable = entry.area;
        details.append(el('summary', '', `${entry.area}: ${entry.detail}`));
        for (const answer of entry.answers || []) details.append(el('pre', '', answer));
        section.append(details);
      }
    }
    if (outcome.notes?.length) {
      const list = el('ul');
      for (const note of outcome.notes) list.append(el('li', 'note', note));
      this.#section('Notes').append(list);
    }
    this.#section('Usage').append(el('p', 'usage', usageText(outcome.usage)));
    const network = outcome.network || {};
    const net = this.#section('Network');
    net.append(el('p', '', `${network.events || 0} recorded events: ${network.allowed_connections || 0} allowed and ${network.refused_connections || 0} refused connections, ${network.route_requests || 0} route requests.`));
    if (network.routes?.length) {
      const list = el('ul');
      for (const [host, count] of network.routes) list.append(el('li', 'mono', `${host}: ${count}`));
      net.append(list);
    }
    this.#renderReceipt(status, outcome);
    const actions = el('div', 'actions');
    const download = el('a', 'download', 'Download record');
    download.href = `/api/runs/${encodeURIComponent(outcome.run_id)}/record`;
    download.setAttribute('download', `${outcome.run_id}.axorecord.jsonl`);
    actions.append(download, el('span', 'muted', `Record ${outcome.run_id}`));
    const keep = document.createElement('ax-keep-pr');
    keep.setAttribute('session-id', outcome.session_id);
    keep.setAttribute('run-id', outcome.run_id);
    keep.setAttribute('verdict', outcome.verdict);
    if (outcome.loadout?.id) keep.setAttribute('loadout', outcome.loadout.id);
    // The run record's latest Keep (the Outcome is written before any Keep).
    // Set once the element is defined, so its own setter shows it.
    if (status.keep) void customElements.whenDefined('ax-keep-pr').then(() => { keep.result = status.keep; });
    keep.addEventListener('keep-pr-result', () => { void this.refresh(); });
    actions.append(keep);
    this.#section('Record').append(actions);
    // Keep as PR belongs to workstream keep; the panel works without it.
    this.#keepLoaded ||= import('./keep-pr.js').catch(() => null);
  }
}

if (!customElements.get('ax-run-outcome')) customElements.define('ax-run-outcome', AxRunOutcome);
