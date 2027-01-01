// Operator clarity primitives: centralized Approvals queue, human-readable
// Task Brief parsing, Session Context Health evaluation, and Executive Brief
// synthesis (mirrors `web/spec/operator_clarity_approvals.ts`).
import { esc } from './text.js';

export interface PendingApproval {
  id: string;           // stable key "approve:<msgId>:<idx>" or "esc:<msgId>"
  kind: 'approve' | 'escalation';
  msgId: number;
  taskId: number;       // owning task ID (reply_to for reports, else msgId)
  rootId: number;
  from: string;
  item: string;
  target: string;
  scope: string;
  risks: string;
  ts: number;
}

export interface TaskBrief {
  goal: string;
  contractId: string;
  environment: string;
  scope: string;
  covers: string;
  hasMeta: boolean;
}

export type ContextHealthTier = 'healthy' | 'warm' | 'heavy' | 'cold';

export interface SessionContextHealth {
  sessionId: string;
  runner: string;
  tier: ContextHealthTier;
  tokensInK: number;
  budgetPct: number;
  cachePct: number;
  turns: number;
  fitLabel: string;
  summary: string;
}

export interface AsyncWakeupItem {
  id: string;
  kind: 'relay-wait' | 'fan-in';
  msgId: number;
  taskId: number;
  rootId: number;
  agent: string;
  condition: string;
  schedule: string;
  ts: number;
}

function unwrapNarrative(body: unknown): string {
  const s = String(body || '').trim();
  if (s.startsWith('{')) {
    try {
      const j = JSON.parse(s);
      if (typeof j.narrative === 'string') return j.narrative;
    } catch {
      const m = /"narrative"\s*:\s*"((?:[^"\\]|\\.)*)/.exec(s);
      if (m) return m[1].replace(/\\n/g, '\n').replace(/\\"/g, '"').replace(/\\\\/g, '\\');
    }
  }
  return s;
}

/**
 * Collect all unresolved `relay-approve` requests and `review_escalation`
 * decisions across the canonical state window into one centralized list
 * (enforces TLA+ `invApprovalsCentralized`).
 */
export function collectPendingApprovals(
  messages: readonly any[],
  apLocks?: Record<string, { mode?: string; ts?: number }> | null,
  nowMs = Date.now(),
): PendingApproval[] {
  const list = Array.isArray(messages) ? messages : [];
  const byId = new Map<number, any>();
  for (const m of list) if (m && Number(m.id) > 0) byId.set(Number(m.id), m);

  const rootOf = (m: any): number => {
    let cur = m;
    let guard = 0;
    while (cur && Number(cur.reply_to) > 0 && byId.has(Number(cur.reply_to)) && guard++ < 20) {
      cur = byId.get(Number(cur.reply_to));
    }
    return Number(cur?.id || m?.reply_to || m?.id || 0);
  };

  // Track explicit human decisions (`lead` replies) by root thread, direct
  // reply target, and explicit `[APPROVED #<id>]` / `[REJECTED #<id>]` tags
  // so Approvals list and in-task approval gates stay 100% synchronized even
  // when parent ancestors fall outside the state window.
  const latestHumanDecisionByRoot = new Map<number, number>();
  const latestHumanDecisionByTarget = new Map<number, number>();
  const latestReportByRoot = new Map<number, number>();
  const leadMessages: any[] = [];
  for (const m of list) {
    if (!m || !Number(m.id)) continue;
    const rid = rootOf(m);
    const mid = Number(m.id);
    const rt = Number(m.reply_to || 0);
    if (String(m.from || '') === 'lead') {
      leadMessages.push(m);
      if (rt > 0) {
        if (mid > (latestHumanDecisionByRoot.get(rid) || 0)) latestHumanDecisionByRoot.set(rid, mid);
        if (mid > (latestHumanDecisionByTarget.get(rt) || 0)) latestHumanDecisionByTarget.set(rt, mid);
      }
      const b = String(m.body || '');
      for (const tm of b.matchAll(/\[(?:APPROVED|REJECTED)\s+#(\d+)\b/gi)) {
        const refId = Number(tm[1] || 0);
        if (refId > 0 && mid > (latestHumanDecisionByTarget.get(refId) || 0)) {
          latestHumanDecisionByTarget.set(refId, mid);
        }
      }
    }
    if (m.kind === 'report' && mid > (latestReportByRoot.get(rid) || 0)) {
      latestReportByRoot.set(rid, mid);
    }
  }

  const isItemResolved = (mid: number, rid: number, item: string): boolean => {
    if ((latestHumanDecisionByTarget.get(mid) || 0) > mid) return true;
    if ((latestHumanDecisionByRoot.get(rid) || 0) > mid) return true;
    if (apLocks) {
      const lock = apLocks[`${mid}:${item}`] || apLocks[`${mid}:approval`];
      if (lock && (!lock.ts || nowMs - Number(lock.ts) < 24 * 3600 * 1000)) return true;
    }
    for (const lm of leadMessages) {
      if (Number(lm.id) <= mid) continue;
      const lb = String(lm.body || '');
      if (new RegExp(`\\[(?:APPROVED|REJECTED)\\s+#${mid}\\b`, 'i').test(lb)) {
        if (!lb.includes('· ') || lb.includes(`· ${item}]`)) return true;
      }
      if ((Number(lm.reply_to || 0) === mid || Number(lm.reply_to || 0) === rid) && item && lb.includes(`(${item})`) && /\b(?:Approved|Rejected)\b/i.test(lb)) {
        return true;
      }
    }
    return false;
  };

  const out: PendingApproval[] = [];
  for (const m of list) {
    if (!m || !Number(m.id)) continue;
    const mid = Number(m.id);
    const rid = rootOf(m);
    const tid = (m.kind === 'report' || m.kind === 'review_escalation') && Number(m.reply_to || 0) > 0
      ? Number(m.reply_to)
      : mid;
    const ts = Number(m.ts || 0);
    const decidedAfter = (latestHumanDecisionByRoot.get(rid) || 0) > mid
      || (latestHumanDecisionByTarget.get(mid) || 0) > mid;

    if (m.kind === 'review_escalation') {
      const closedByReport = (latestReportByRoot.get(rid) || 0) > mid;
      if (decidedAfter || closedByReport) continue;
      const body = String(m.body || '').trim();
      out.push({
        id: `esc:${mid}`,
        kind: 'escalation',
        msgId: mid,
        taskId: tid,
        rootId: rid,
        from: String(m.from || 'system'),
        item: `Review SLA escalation (#${m.reply_to || mid})`,
        target: `#${tid}`,
        scope: body.slice(0, 140),
        risks: '10m review SLA exceeded — operator decision required',
        ts,
      });
      continue;
    }

    const nar = unwrapNarrative(m.body);
    if (!/```relay-approve\b/i.test(nar)) continue;

    let idx = 0;
    for (const bm of nar.matchAll(/```relay-approve\s*\n([\s\S]*?)```/gi)) {
      const block = bm[1] || '';
      const field = (name: string): string => {
        const re = new RegExp(`^\\s*${name}\\s*:\\s*(.+)$`, 'im');
        const mm = re.exec(block);
        return mm ? mm[1].trim() : '';
      };
      const item = field('item') || field('action') || `Approval request #${mid}`;
      if (isItemResolved(mid, rid, item)) { idx++; continue; }
      out.push({
        id: `approve:${mid}:${idx++}`,
        kind: 'approve',
        msgId: mid,
        taskId: tid,
        rootId: rid,
        from: String(m.from || 'agent'),
        item,
        target: field('target') || `#${tid}`,
        scope: field('scope') || '',
        risks: field('risks') || field('constraints') || '',
        ts,
      });
    }
  }

  return out.sort((a, b) => b.ts - a.ts || b.msgId - a.msgId);
}

/**
 * Parse a task prompt that starts with machine contract metadata
 * (`contract_id=... environment=... scope=... covers=... reference_valid=true`)
 * into structured pills plus a clean human-readable goal headline.
 */
export function parseTaskBrief(raw: unknown): TaskBrief {
  const s = String(raw || '').replace(/^\s*(?:\|-?\s*)?(?:@\S+\s+)*/, '').trim();
  const grab = (k: string): string => {
    const m = new RegExp(`\\b${k}=([^\\s\\n]+)`, 'i').exec(s);
    return m ? m[1].trim() : '';
  };
  const contractId = grab('contract_id');
  const environment = grab('environment');
  const scope = grab('scope');
  const covers = grab('covers');
  const hasMeta = !!(contractId || environment || scope || covers);

  // Strip machine key=value preamble and `[relay-todo-scheduler ...]` tags for headline.
  let goal = s
    .replace(/\[relay-todo-scheduler[^\]]*\]/gi, '')
    .replace(/\[relay-discuss[^\]]*\]/gi, '')
    .replace(/\b(?:contract_id|environment|scope|covers|reference_valid|reference)=\S+/gi, ' ')
    .replace(/^\s*(?:\|-?\s*)+/, '')
    .replace(/\s+/g, ' ')
    .trim();

  if (!goal && (scope || covers || contractId)) {
    goal = `${scope || covers || contractId}${environment ? ` (${environment})` : ''}`;
  }
  return { goal, contractId, environment, scope, covers, hasMeta };
}

/**
 * Derive deterministic Session Context Health from report metadata notes
 * (`session:`, `context_fit:`, `tokens: thread_in=... cache=... out=... turns=...`).
 * Mirrors TLA+ `invContextHealthBounded`.
 */
export function parseSessionContextHealth(notes: readonly string[], maxTokensK = 400): SessionContextHealth | null {
  const list = Array.isArray(notes) ? notes.map(n => String(n || '').trim()) : [];
  let sessionId = '';
  let runner = '';
  let tokensInK = 0;
  let cachePct = 0;
  let turns = 0;
  let fitLabel = '';

  for (const s of list) {
    const sm = /^session:\s*([^\s(]+)(?:\s*\(([^)]+)\))?/i.exec(s);
    if (sm) {
      sessionId = sm[1];
      runner = sm[2] || '';
    }
    const fm = /^context_fit:\s*([^\s(]+)(?:\s*\(([^)]+)\))?/i.exec(s);
    if (fm) {
      fitLabel = fm[1].toLowerCase();
    }
    const tm = /^tokens:\s*(.+)$/i.exec(s);
    if (tm) {
      const body = tm[1];
      const inM = /thread_in=(\d+(?:\.\d+)?)(k|m)?/i.exec(body);
      if (inM) {
        const val = Number(inM[1]);
        const unit = (inM[2] || '').toLowerCase();
        tokensInK = unit === 'm' ? val * 1000 : unit === 'k' ? val : val / 1000;
      }
      const caM = /cache=(\d+(?:\.\d+)?)%/i.exec(body);
      if (caM) cachePct = Math.round(Number(caM[1]));
      const tuM = /turns=(\d+)/i.exec(body);
      if (tuM) turns = Number(tuM[1]);
    }
  }

  if (!sessionId && !fitLabel && !tokensInK && !turns) return null;
  const budgetPct = Math.min(100, Math.round((tokensInK / Math.max(1, maxTokensK)) * 100));

  let tier: ContextHealthTier = 'healthy';
  if (fitLabel === 'fresh' || (turns <= 1 && cachePct === 0)) {
    tier = 'cold';
  } else if (budgetPct >= 75 || turns >= 20) {
    tier = 'heavy';
  } else if (budgetPct >= 45 || turns >= 10 || (turns >= 3 && cachePct < 20)) {
    tier = 'warm';
  } else {
    tier = 'healthy';
  }

  const parts: string[] = [`ctx ${tier}`];
  if (budgetPct > 0) parts.push(`${budgetPct}%`);
  if (cachePct > 0) parts.push(`cache ${cachePct}%`);
  if (turns > 0) parts.push(`${turns}t`);
  return {
    sessionId,
    runner,
    tier,
    tokensInK: Number(tokensInK.toFixed(1)),
    budgetPct,
    cachePct,
    turns,
    fitLabel,
    summary: parts.join(' · '),
  };
}

/**
 * Collect currently parked asynchronous wakeups (`relay-wait` watchers and
 * `fan-in` / `barrier` waits) that have not yet settled or resumed running.
 */
export function collectAsyncWakeups(
  messages: readonly any[],
  liveProgress: readonly any[] = [],
  nowMs = Date.now(),
  maxAgeMs = 12 * 3600 * 1000,
): AsyncWakeupItem[] {
  const list = Array.isArray(messages) ? messages : [];
  const byId = new Map<number, any>();
  for (const m of list) if (m && Number(m.id) > 0) byId.set(Number(m.id), m);

  const rootOf = (m: any): number => {
    let cur = m;
    let guard = 0;
    while (cur && Number(cur.reply_to) > 0 && byId.has(Number(cur.reply_to)) && guard++ < 20) {
      cur = byId.get(Number(cur.reply_to));
    }
    return Number(cur?.id || m?.reply_to || m?.id || 0);
  };

  const liveKeys = new Set<string>();
  for (const lp of (Array.isArray(liveProgress) ? liveProgress : [])) {
    const tid = Number(lp?.task_id || 0);
    const ag = String(lp?.from || '').replace(/^@/, '').trim();
    if (tid > 0 && ag) liveKeys.add(`${tid}:${ag}`);
  }

  const settledByTask = new Map<number, number>();
  const latestReportByTaskAgent = new Map<string, number>();
  for (const m of list) {
    if (!m || !Number(m.id)) continue;
    const mid = Number(m.id);
    const body = String(m.body || '');
    const sm = /\[relay-wait (?:settled|expired|timed out) for #(\d+)\]/i.exec(body);
    if (sm) {
      const tid = Number(sm[1] || 0);
      if (tid > 0 && mid > (settledByTask.get(tid) || 0)) settledByTask.set(tid, mid);
    }
    if (m.kind === 'report') {
      const tid = Number(m.reply_to || m.id || 0);
      const ag = String(m.from || '').replace(/^@/, '').trim();
      const k = `${tid}:${ag}`;
      if (mid > (latestReportByTaskAgent.get(k) || 0)) latestReportByTaskAgent.set(k, mid);
    }
  }

  const byTaskAgent = new Map<string, AsyncWakeupItem>();
  for (const m of list) {
    if (!m || !Number(m.id)) continue;
    const mid = Number(m.id);
    const ts = Number(m.ts || 0);
    if (nowMs > 0 && maxAgeMs > 0 && ts > 0 && (nowMs - ts) > maxAgeMs) continue;
    const raw = String(m.body || '');
    const nar = unwrapNarrative(raw);
    const combined = raw + '\n' + nar;

    const hasWaitBlock = /```relay-wait\b/i.test(combined);
    const armedMatch = /\[relay-wait armed for #(\d+)\]/i.exec(combined);
    const proseWait = /已(?:重)?注册\s*`?relay-wait`?/i.test(nar);
    const hasFanIn = /\bfan-in\b.*(?:barrier|等待|waiting)|barrier\s+waiting/i.test(nar) && !/settled|已结束|均已结束|超时/i.test(nar);

    if (!hasWaitBlock && !armedMatch && !proseWait && !hasFanIn) continue;

    const agent = String(m.from || '').replace(/^@/, '').trim() || 'agent';
    const taskId = armedMatch
      ? Number(armedMatch[1])
      : (m.kind === 'report' && Number(m.reply_to || 0) > 0 ? Number(m.reply_to) : mid);
    const rootId = rootOf(m);

    if ((settledByTask.get(taskId) || 0) > mid) continue;
    if ((latestReportByTaskAgent.get(`${taskId}:${agent}`) || 0) > mid) continue;
    if (liveKeys.has(`${taskId}:${agent}`)) continue;

    let condition = '';
    let schedule = '';
    const wb = /```relay-wait\s*\n([\s\S]*?)```/i.exec(combined);
    if (wb) {
      const blk = wb[1] || '';
      const grab = (k: string) => {
        const mm = new RegExp(`^\\s*${k}\\s*:\\s*(.+)$`, 'im').exec(blk);
        return mm ? mm[1].trim() : '';
      };
      const chk = grab('check') || grab('watch_cmd') || grab('resume');
      const after = grab('after') || grab('after_secs');
      const interval = grab('interval') || grab('interval_secs');
      const timeout = grab('timeout') || grab('timeout_secs');
      condition = chk.slice(0, 120);
      schedule = [
        after ? `after ${after}` : '',
        interval ? `every ${interval}` : '',
        timeout ? `max ${timeout}` : '',
      ].filter(Boolean).join(' · ');
    }
    if (!condition) {
      const firstLine = nar.split('\n').map(l => l.trim()).find(Boolean) || raw.slice(0, 120);
      condition = firstLine.replace(/^#+\s*/, '').replace(/\*\*/g, '').slice(0, 120);
    }

    const kind: 'relay-wait' | 'fan-in' = (hasWaitBlock || armedMatch || proseWait) ? 'relay-wait' : 'fan-in';
    const key = `${taskId}:${agent}`;
    const prev = byTaskAgent.get(key);
    if (!prev || mid > prev.msgId) {
      byTaskAgent.set(key, { id: `${kind}:${taskId}:${agent}`, kind, msgId: mid, taskId, rootId, agent, condition, schedule, ts });
    }
  }

  return [...byTaskAgent.values()].sort((a, b) => b.ts - a.ts || b.msgId - a.msgId);
}

export type EvidenceState = 'valid' | 'unknown' | 'expired' | 'revoked';

/** Evidence record returned by GET /v1/evidence/{digest} or attached to a
 *  report. Unknown extension keys are preserved. */
export interface EvidenceRecord {
  digest?: string;
  receipt_type?: string;
  schema_version?: number;
  source_commit?: string;
  target_sha?: string;
  criteria_sha256?: string;
  artifact_digest?: string;
  verification_level?: string;
  producer_principal?: string;
  verifier_principal?: string;
  verdict?: string;
  checks?: unknown;
  scope?: string;
  window?: string;
  attestation?: string;
  created_ts?: number;
  expires_ts?: number;
  revoked?: boolean;
  revoked_by?: string;
  revoked_ts?: number;
  state?: string;
  [key: string]: unknown;
}

export interface EvidenceView {
  digest: string;
  receiptType: string;
  schemaVersion: number;
  sourceCommit: string;
  targetSha: string;
  criteriaSha256: string;
  artifactDigest: string;
  verificationLevel: string;
  producerPrincipal: string;
  verifierPrincipal: string;
  verdict: string;
  checks: unknown;
  scope: string;
  window: string;
  state: EvidenceState;
  canPass: boolean;
  fresh: boolean;
  freshness: string;
  reason: string;
  expiresTs: number;
  revoked: boolean;
  record: EvidenceRecord;
}

const EVIDENCE_HEX40_OR_64 = /^[0-9a-f]{40}(?:[0-9a-f]{24})?$/;
const EVIDENCE_HEX64 = /^[0-9a-f]{64}$/;
const EVIDENCE_TYPES = new Set([
  'gate_dev', 'gate_release', 'test', 'deploy', 'soak', 'review', 'readback', 'audit', 'benchmark', 'verification',
]);
const EVIDENCE_LEVELS = new Set(['producer_reported', 'service_attested', 'independently_read']);
const EVIDENCE_VERDICTS = new Set(['pass', 'fail', 'warn', 'waiting', 'unknown']);
const EVIDENCE_SCOPE = /^[A-Za-z0-9._:/=+@-]{1,128}$/;
const EVIDENCE_PRINCIPAL = /^[A-Za-z0-9._:@-]{1,128}$/;

/**
 * Normalize and classify one evidence record for the operator view:
 * invalid/incomplete => unknown, revoked/expired are explicit states, and only
 * independently_read / service_attested receipts may satisfy a pass gate.
 */
export function classifyEvidence(raw: unknown, nowMs = Date.now()): EvidenceView {
  const rec: EvidenceRecord = raw && typeof raw === 'object' && !Array.isArray(raw)
    ? { ...(raw as Record<string, unknown>) } as EvidenceRecord
    : {};
  const digest = String(rec.digest || rec.artifact_digest || '');
  const sourceCommit = String(rec.source_commit || '');
  const criteriaSha256 = String(rec.criteria_sha256 || '');
  const artifactDigest = String(rec.artifact_digest || '');
  const level = String(rec.verification_level || '');
  const producer = String(rec.producer_principal || '');
  const verifier = String(rec.verifier_principal || '');
  const verdict = String(rec.verdict || '');
  const receiptType = String(rec.receipt_type || '');
  const schemaVersionRaw = rec.schema_version;
  const schemaVersion = typeof schemaVersionRaw === 'number' && Number.isFinite(schemaVersionRaw) ? schemaVersionRaw : 0;
  const expiresRaw = rec.expires_ts ?? rec.expires_at;
  let expiresTs = 0;
  let expiresInvalid = false;
  if (expiresRaw !== undefined && expiresRaw !== null) {
    if (typeof expiresRaw !== 'number' || !Number.isFinite(expiresRaw) || expiresRaw < 0) expiresInvalid = true;
    else expiresTs = expiresRaw;
  }
  const revoked = rec.revoked === true || Number(rec.revoked_ts || 0) > 0 || String(rec.state || '') === 'revoked';

  const problems: string[] = [];
  if (typeof schemaVersionRaw !== 'number' || !Number.isFinite(schemaVersionRaw) || schemaVersionRaw !== 1) {
    problems.push('schema_version must be 1');
  }
  if (!EVIDENCE_TYPES.has(receiptType)) problems.push('invalid receipt_type');
  if (!EVIDENCE_HEX40_OR_64.test(sourceCommit)) problems.push('source_commit must be 40 or 64 hex');
  if (rec.target_sha && !EVIDENCE_HEX40_OR_64.test(String(rec.target_sha))) problems.push('target_sha must be 40 or 64 hex');
  if (!EVIDENCE_HEX64.test(criteriaSha256)) problems.push('criteria_sha256 must be 64 hex');
  if (!EVIDENCE_HEX64.test(artifactDigest)) problems.push('artifact_digest must be 64 hex');
  if (!EVIDENCE_HEX64.test(digest)) problems.push('digest must be 64 hex');
  if (digest && artifactDigest && digest !== artifactDigest) problems.push('digest must equal artifact_digest');
  if (!EVIDENCE_LEVELS.has(level)) problems.push('invalid verification_level');
  if (!EVIDENCE_PRINCIPAL.test(producer)) problems.push('producer_principal required');
  if (!EVIDENCE_VERDICTS.has(verdict)) problems.push('invalid verdict');
  if (!EVIDENCE_SCOPE.test(String(rec.scope || ''))) problems.push('scope required');
  if (rec.window !== undefined && rec.window !== '' && !EVIDENCE_SCOPE.test(String(rec.window))) {
    problems.push('invalid window');
  }
  if (expiresInvalid) problems.push('invalid expires_ts');
  if (level === 'producer_reported' && verdict === 'pass') problems.push('producer_reported cannot pass');
  if (level && level !== 'producer_reported') {
    if (!verifier.trim()) problems.push('verifier_principal required for attested receipts');
    else if (!EVIDENCE_PRINCIPAL.test(verifier.trim())) problems.push('invalid verifier_principal');
    else if (verifier.trim() === producer.trim()) problems.push('verifier_principal must be independent of producer_principal');
    const att = typeof rec.attestation === 'string' ? rec.attestation : '';
    if (!att.trim()) problems.push('attestation required for attested receipts');
    else if (att.length > 512 || /[\u0000-\u001f\u007f]/.test(att)) problems.push('invalid attestation');
  } else if (verifier !== '') {
    problems.push('verifier_principal not allowed for producer_reported');
  }

  let state: EvidenceState = 'valid';
  let reason = '';
  if (problems.length) {
    state = 'unknown';
    reason = problems.join('; ');
  } else if (revoked) {
    state = 'revoked';
    reason = `revoked${rec.revoked_by ? ` by ${String(rec.revoked_by)}` : ''}`;
  } else if (expiresTs > 0 && nowMs > expiresTs) {
    state = 'expired';
    reason = `expired at ${new Date(expiresTs).toISOString()}`;
  } else {
    reason = 'verified';
  }

  let freshness = 'fresh';
  if (state === 'revoked') freshness = 'revoked';
  else if (state === 'expired') freshness = 'expired';
  else if (state === 'unknown') freshness = 'unknown';
  else if (expiresTs > 0) {
    const left = Math.max(0, expiresTs - nowMs);
    freshness = left >= 3600_000 ? `expires in ${Math.round(left / 3600_000)}h` : `expires in ${Math.round(left / 60_000)}m`;
  }

  const canPass = state === 'valid' && verdict === 'pass'
    && (level === 'independently_read' || level === 'service_attested');
  return {
    digest,
    receiptType,
    schemaVersion,
    sourceCommit,
    targetSha: String(rec.target_sha || ''),
    criteriaSha256,
    artifactDigest,
    verificationLevel: level,
    producerPrincipal: producer,
    verifierPrincipal: verifier,
    verdict,
    checks: rec.checks,
    scope: String(rec.scope || ''),
    window: String(rec.window || ''),
    state,
    canPass,
    fresh: state === 'valid',
    freshness,
    reason,
    expiresTs,
    revoked,
    record: rec,
  };
}

export function collectEvidenceViews(records: readonly unknown[], nowMs = Date.now()): EvidenceView[] {
  const list = Array.isArray(records) ? records : [];
  return list.map((r) => classifyEvidence(r, nowMs));
}

/** Render one evidence receipt for the operator view: digest, source commit,
 *  criteria, verification level, producer/verifier principals, freshness and
 *  unknown/expired/revoked state. */
export function renderEvidenceCard(raw: unknown, nowMs = Date.now()): string {
  if (!raw || typeof raw !== 'object') return '';
  const v = classifyEvidence(raw, nowMs);
  const stateCls = v.state === 'valid' ? 'ok' : (v.state === 'unknown' ? 'warn' : 'bad');
  const passTxt = v.canPass ? 'can pass gate' : 'cannot pass gate';
  return `<section class="ev-card ev-${esc(v.state)}" aria-label="Evidence receipt">
    <div class="ev-hd"><span class="ev-tag">evidence</span><span class="ev-state ${stateCls}">${esc(v.state)}</span><span class="ev-level">${esc(v.verificationLevel || 'unknown')}</span><span class="ev-pass">${esc(passTxt)}</span><span class="ev-fresh">${esc(v.freshness)}</span></div>
    <dl class="ev-dl">
      <div><dt>digest</dt><dd><code>${esc(v.digest)}</code></dd></div>
      <div><dt>source_commit</dt><dd><code>${esc(v.sourceCommit)}</code></dd></div>
      <div><dt>criteria_sha256</dt><dd><code>${esc(v.criteriaSha256)}</code></dd></div>
      <div><dt>producer</dt><dd>${esc(v.producerPrincipal || '—')}</dd></div>
      <div><dt>verifier</dt><dd>${esc(v.verifierPrincipal || '—')}</dd></div>
      <div><dt>verdict</dt><dd>${esc(v.verdict || '—')}</dd></div>
      ${v.reason ? `<div><dt>state</dt><dd>${esc(v.reason)}</dd></div>` : ''}
    </dl>
  </section>`;
}
