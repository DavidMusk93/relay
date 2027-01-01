// Structured report bodies: {"v":1,"status","chip","narrative","trace":[],"notes":[]}.
// Historical pre-JSON reports still present in the Raft log have their trailing
// execution trace / status line separated so raw "+12s | ..." lines never spill
// into prose paragraphs.
export type DiffFile = {
  path: string;
  adds: number;
  dels: number;
};

export type DiffData = {
  adds: number;
  dels: number;
  truncated?: boolean;
  files: DiffFile[];
  patch: string;
};

export type DocAttachment = {
  path: string;
  content: string;
  truncated?: boolean;
};

export type ReceiptVerificationLevel = 'producer_reported' | 'service_attested' | 'independently_read';
export type ReceiptVerdict = 'pass' | 'fail' | 'warn' | 'waiting' | 'unknown';
export const RECEIPT_TYPES = [
  'gate_dev', 'gate_release', 'test', 'deploy', 'soak', 'review', 'readback', 'audit', 'benchmark', 'verification',
] as const;
export type ReceiptType = typeof RECEIPT_TYPES[number];

/** Typed evidence receipt carried by a report or injected by the server. Unknown
 *  extension keys are preserved so newer producers never lose fields in the UI. */
export type Receipt = {
  receipt_type: ReceiptType | string;
  schema_version: number;
  source_commit: string;
  target_sha?: string;
  criteria_sha256: string;
  artifact_digest: string;
  verification_level: ReceiptVerificationLevel | string;
  producer_principal: string;
  verifier_principal?: string;
  verdict: ReceiptVerdict | string;
  checks?: unknown;
  scope?: string;
  window?: string;
  attestation?: string;
  issued_at?: number;
  expires_at?: number;
  expires_ts?: number;
  revoked?: boolean;
  revoked_ts?: number;
  revoked_by?: string;
  state?: string;
  [key: string]: unknown;
};

export type ReportData = {
  v?: number;
  status?: string;
  chip?: string;
  narrative?: string;
  trace?: string[];
  notes?: string[];
  diff?: DiffData;
  docs?: DocAttachment[];
  receipt?: Receipt;
  [key: string]: unknown;
};

export type ReportParts = {
  chip: string;
  status: string;
  narrative: string;
  trace: string[];
  notes: string[];
  diff: DiffData | null;
  docs: DocAttachment[];
  receipt: Receipt | null;
  extra: Record<string, unknown>;
};

const RECEIPT_HEX40_OR_64 = /^[0-9a-f]{40}(?:[0-9a-f]{24})?$/;
const RECEIPT_HEX64 = /^[0-9a-f]{64}$/;
const RECEIPT_LEVELS = new Set(['producer_reported', 'service_attested', 'independently_read']);
const RECEIPT_VERDICTS = new Set(['pass', 'fail', 'warn', 'waiting', 'unknown']);
const RECEIPT_TOKEN = /^[A-Za-z0-9._:@-]{1,128}$/;
const RECEIPT_SCOPE = /^[A-Za-z0-9._:/=+@-]{1,128}$/;

export function receiptIsRevoked(raw: unknown): boolean {
  if (!raw || typeof raw !== 'object') return false;
  const r = raw as Record<string, unknown>;
  return r.revoked === true || Number(r.revoked_ts || 0) > 0 || String(r.state || '') === 'revoked';
}

export function receiptIsExpired(raw: unknown, nowMs = Date.now()): boolean {
  if (!raw || typeof raw !== 'object') return false;
  const r = raw as Record<string, unknown>;
  const exp = r.expires_ts ?? r.expires_at;
  return typeof exp === 'number' && Number.isFinite(exp) && exp > 0 && nowMs > exp;
}

function receiptExpiryErrors(receipt: Receipt): string[] {
  const errors: string[] = [];
  for (const key of ['expires_ts', 'expires_at']) {
    const raw = (receipt as Record<string, unknown>)[key];
    if (raw === undefined || raw === null) continue;
    if (typeof raw !== 'number' || !Number.isFinite(raw) || raw < 0) {
      errors.push(`${key} must be a non-negative number`);
    }
  }
  return errors;
}

export function validateReceipt(raw: unknown, nowMs = Date.now()): { ok: boolean; receipt: Receipt | null; errors: string[] } {
  const errors: string[] = [];
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    return { ok: false, receipt: null, errors: ['receipt must be an object'] };
  }
  const receipt = { ...(raw as Record<string, unknown>) } as Receipt;
  if (typeof receipt.schema_version !== 'number' || receipt.schema_version !== 1) errors.push('schema_version must be 1');
  if (typeof receipt.receipt_type !== 'string' || !(RECEIPT_TYPES as readonly string[]).includes(receipt.receipt_type)) {
    errors.push('invalid receipt_type');
  }
  if (typeof receipt.source_commit !== 'string' || !RECEIPT_HEX40_OR_64.test(receipt.source_commit)) {
    errors.push('source_commit must be 40 or 64 lowercase hex');
  }
  if (receipt.target_sha !== undefined && receipt.target_sha !== '' &&
      (typeof receipt.target_sha !== 'string' || !RECEIPT_HEX40_OR_64.test(receipt.target_sha))) {
    errors.push('target_sha must be 40 or 64 lowercase hex');
  }
  if (typeof receipt.criteria_sha256 !== 'string' || !RECEIPT_HEX64.test(receipt.criteria_sha256)) {
    errors.push('criteria_sha256 must be 64 lowercase hex');
  }
  if (typeof receipt.artifact_digest !== 'string' || !RECEIPT_HEX64.test(receipt.artifact_digest)) {
    errors.push('artifact_digest must be 64 lowercase hex');
  }
  if (typeof receipt.verification_level !== 'string' || !RECEIPT_LEVELS.has(receipt.verification_level)) {
    errors.push('invalid verification_level');
  }
  if (typeof receipt.producer_principal !== 'string' || !RECEIPT_TOKEN.test(receipt.producer_principal)) {
    errors.push('producer_principal required');
  }
  if (typeof receipt.verdict !== 'string' || !RECEIPT_VERDICTS.has(receipt.verdict)) {
    errors.push('invalid verdict');
  }
  if (typeof receipt.scope !== 'string' || !RECEIPT_SCOPE.test(receipt.scope)) {
    errors.push('scope required');
  }
  if (receipt.window !== undefined && receipt.window !== '' &&
      (typeof receipt.window !== 'string' || !RECEIPT_SCOPE.test(receipt.window))) {
    errors.push('invalid window');
  }
  if (receipt.verification_level !== 'producer_reported') {
    const verifier = typeof receipt.verifier_principal === 'string' ? receipt.verifier_principal : '';
    if (!verifier.trim()) {
      errors.push('verifier_principal required for attested receipts');
    } else if (!RECEIPT_TOKEN.test(verifier.trim())) {
      errors.push('invalid verifier_principal');
    } else if (verifier.trim() === String(receipt.producer_principal || '').trim()) {
      errors.push('verifier_principal must be independent of producer_principal');
    }
    const attestation = typeof receipt.attestation === 'string' ? receipt.attestation : '';
    if (!attestation.trim()) {
      errors.push('attestation required for attested receipts');
    } else if (attestation.length > 512 || /[\u0000-\u001f\u007f]/.test(attestation)) {
      errors.push('invalid attestation');
    }
  } else if (receipt.verifier_principal !== undefined && receipt.verifier_principal !== '') {
    errors.push('verifier_principal not allowed for producer_reported');
  }
  if (receipt.verification_level === 'producer_reported' && receipt.verdict === 'pass') {
    errors.push('producer_reported receipts cannot attest pass');
  }
  errors.push(...receiptExpiryErrors(receipt));
  if (receiptIsRevoked(receipt)) errors.push('receipt revoked');
  if (receiptIsExpired(receipt, nowMs)) errors.push('receipt expired');
  return { ok: errors.length === 0, receipt, errors };
}

/** Only independently_read / service_attested receipts may satisfy a pass gate. */
export function receiptCanPass(raw: unknown, nowMs = Date.now()): boolean {
  const v = validateReceipt(raw, nowMs);
  return v.ok && !!v.receipt && v.receipt.verdict === 'pass'
    && !receiptIsRevoked(v.receipt) && !receiptIsExpired(v.receipt, nowMs)
    && (v.receipt.verification_level === 'independently_read' || v.receipt.verification_level === 'service_attested');
}

function extractJsonStringField(src: string, key: string): string | null {
  const needle = `"${key}"`;
  let idx = src.indexOf(needle);
  while (idx >= 0) {
    let p = idx + needle.length;
    while (p < src.length && (src[p] === ' ' || src[p] === '\t' || src[p] === '\n' || src[p] === '\r')) p++;
    if (src[p] === ':') {
      p++;
      while (p < src.length && (src[p] === ' ' || src[p] === '\t' || src[p] === '\n' || src[p] === '\r')) p++;
      if (src[p] === '"') {
        let q = p + 1;
        while (q < src.length) {
          const ch = src[q];
          if (ch === '\\') { q += 2; continue; }
          if (ch === '"') {
            try { return JSON.parse(src.slice(p, q + 1)); } catch { return null; }
          }
          q++;
        }
        // Unterminated string at truncation boundary: salvage prefix up to last safe char.
        let end = src.length;
        if (end > p + 1 && src[end - 1] === '\\') end--;
        try { return JSON.parse(src.slice(p, end) + '"'); } catch { return src.slice(p + 1, end); }
      }
    }
    idx = src.indexOf(needle, idx + needle.length);
  }
  return null;
}

function recoverTruncatedReport(s: string): ReportData | null {
  if (!/"v"\s*:\s*1\b/.test(s.slice(0, 64))) return null;
  const narrative = extractJsonStringField(s, 'narrative');
  if (narrative === null) return null;
  const status = extractJsonStringField(s, 'status') || 'ok';
  const chip = extractJsonStringField(s, 'chip') || '';
  return { v: 1, status, chip, narrative, trace: [], notes: [] };
}

export function unwrapNestedReportJson(raw: string): string {
  let cur = String(raw ?? '');
  for (let depthIter = 0; depthIter < 3; depthIter++) {
    const trimmed = cur.trimStart();
    if (!trimmed.startsWith('{')) break;
    const headPreview = trimmed.slice(0, 128);
    if (!/"narrative"\s*:/.test(headPreview) && !(/"v"\s*:\s*1\b/.test(headPreview) && /"status"\s*:/.test(headPreview))) {
      break;
    }
    let depth = 0;
    let inStr = false;
    let esc = false;
    let end = -1;
    for (let i = 0; i < trimmed.length; i++) {
      const ch = trimmed[i];
      if (inStr) {
        if (esc) { esc = false; continue; }
        if (ch === '\\') { esc = true; continue; }
        if (ch === '"') inStr = false;
        continue;
      }
      if (ch === '"') inStr = true;
      else if (ch === '{') depth++;
      else if (ch === '}') {
        depth--;
        if (depth === 0) { end = i; break; }
      }
    }
    if (end < 0) {
      const rec = recoverTruncatedReport(trimmed);
      if (rec && typeof rec.narrative === 'string') {
        cur = rec.narrative;
        continue;
      }
      break;
    }
    const head = trimmed.slice(0, end + 1);
    const tail = trimmed.slice(end + 1).trim();
    try {
      const obj = JSON.parse(head);
      if (obj && typeof obj === 'object' && typeof obj.narrative === 'string' && ('v' in obj || 'status' in obj)) {
        const inner = obj.narrative.trimEnd();
        cur = tail ? (inner ? `${inner}\n\n${tail}` : tail) : inner;
        continue;
      }
    } catch {
      const rec = recoverTruncatedReport(head);
      if (rec && typeof rec.narrative === 'string') {
        const inner = rec.narrative.trimEnd();
        cur = tail ? (inner ? `${inner}\n\n${tail}` : tail) : inner;
        continue;
      }
    }
    break;
  }
  return cur;
}

export function parseReport(raw: unknown): ReportData | null {
  const s = String(raw ?? '').trim();
  if (!s.startsWith('{')) return null;
  try {
    const v = JSON.parse(s);
    if (v && typeof v === 'object' && typeof v.narrative === 'string') {
      return { ...(v as ReportData), narrative: unwrapNestedReportJson(v.narrative) };
    }
  } catch (e) {
    const recovered = recoverTruncatedReport(s);
    if (recovered) {
      return { ...recovered, narrative: unwrapNestedReportJson(recovered.narrative || '') };
    }
  }
  return null;
}

const REPORT_KNOWN_KEYS = new Set(['v', 'status', 'chip', 'narrative', 'trace', 'notes', 'diff', 'docs', 'receipt']);

export function reportParts(raw: unknown): ReportParts {
  const r = parseReport(raw);
  if (r) {
    const extra: Record<string, unknown> = {};
    for (const [k, val] of Object.entries(r)) {
      if (!REPORT_KNOWN_KEYS.has(k)) extra[k] = val;
    }
    const receipt = r.receipt && typeof r.receipt === 'object' && !Array.isArray(r.receipt)
      ? { ...(r.receipt as Record<string, unknown>) } as Receipt
      : null;
    return {
      chip: r.chip || '',
      status: r.status || '',
      narrative: r.narrative || '',
      trace: Array.isArray(r.trace) ? r.trace : [],
      notes: Array.isArray(r.notes) ? r.notes : [],
      diff: (r.diff && Array.isArray(r.diff.files) && r.diff.files.length > 0) ? r.diff : null,
      docs: Array.isArray(r.docs)
        ? r.docs.filter((d): d is DocAttachment => !!d && typeof d.path === 'string' && typeof d.content === 'string')
        : [],
      receipt,
      extra,
    };
  }
  let s = String(raw ?? '');
  const out: ReportParts = { chip: '', status: '', narrative: '', trace: [], notes: [], diff: null, docs: [], receipt: null, extra: {} };
  const bracketed = s.match(/^\[([^\]\n]{3,120})\]\s*(?:\n|$)/);
  const parens = s.match(/^\(([^)\n]{3,200})\)\s*(?:\n|$)/);
  if (bracketed) { out.chip = bracketed[1]; s = s.slice(bracketed[0].length); }
  else if (parens) { out.chip = parens[1]; s = s.slice(parens[0].length); }
  const traceMark = '\n\n--- execution trace (last lines) ---\n';
  const ti = s.indexOf(traceMark);
  if (ti >= 0) {
    out.trace = s.slice(ti + traceMark.length).trim().split('\n').map(l => l.trimEnd()).filter(l => l.trim());
    s = s.slice(0, ti);
  }
  out.narrative = s.trim();
  return out;
}

export const isTimeout = (b: unknown): boolean => {
  const r = parseReport(b);
  if (r) return r.status === 'timeout';
  return /^timed out/.test(reportParts(b).chip);
};

/** Parse agent file annotations from fenced ```relay-notes blocks in narrative. */
export function parseRelayNotes(narrative: string): Map<string, string> {
  const map = new Map<string, string>();
  const re = /```relay-notes\s*\n([\s\S]*?)```/gi;
  let m: RegExpExecArray | null;
  while ((m = re.exec(String(narrative || '')))) {
    for (const raw of m[1].split('\n')) {
      const line = raw.trim().replace(/^[-*]\s*/, '');
      const idx = line.indexOf(':');
      if (idx <= 0) continue;
      const file = line.slice(0, idx).replace(/`/g, '').trim();
      const note = line.slice(idx + 1).trim();
      if (file && note) map.set(file, note);
    }
  }
  return map;
}

/** Suggest the best repo-specialist reviewer agent for a changed file list. */
export function suggestReviewer(paths: string[], author = ''): string {
  const joined = paths.join(' ').toLowerCase();
  const rules: [RegExp, string][] = [
    [/stream_engine|velox_stream|ingest|compaction|flush/, 'se'],
    [/fringedb|\bwal\b|sidecar|parquet|reopen|metadata/, 'fd'],
    [/\bvelox\b|arrow|operators|expression/, 'velox'],
    [/gateway|tiview|cube|gw-pulse|auth/, 'gw'],
    [/\be2e\b|baton|cmake-foundation|cdn-hourly/, 'e2e'],
    [/flowkit|harness|lint|skills|agents\.md/, 'flowkit'],
  ];
  for (const [re, ag] of rules) {
    if (re.test(joined) && ag !== author) return ag;
  }
  return author !== 'flowkit' ? 'flowkit' : 'se';
}

/** Split a unified diff patch into per-file sections keyed by target path. */
export function splitPatchByFile(patch: string): Map<string, string> {
  const out = new Map<string, string>();
  if (!patch) return out;
  const parts = patch.split(/^diff --git /m);
  for (const raw of parts) {
    if (!raw.trim()) continue;
    const chunk = 'diff --git ' + raw;
    const first = raw.split('\n')[0] || '';
    const m = first.match(/\bb\/([^\s]+)/);
    const path = m ? m[1] : '';
    if (path) out.set(path, chunk);
  }
  return out;
}
