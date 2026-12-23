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

export type ReportData = {
  v?: number;
  status?: string;
  chip?: string;
  narrative?: string;
  trace?: string[];
  notes?: string[];
  diff?: DiffData;
  docs?: DocAttachment[];
};

export type ReportParts = {
  chip: string;
  narrative: string;
  trace: string[];
  notes: string[];
  diff: DiffData | null;
  docs: DocAttachment[];
};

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

export function parseReport(raw: unknown): ReportData | null {
  const s = String(raw ?? '').trim();
  if (!s.startsWith('{')) return null;
  try {
    const v = JSON.parse(s);
    if (v && typeof v === 'object' && typeof v.narrative === 'string') return v as ReportData;
  } catch (e) {
    const recovered = recoverTruncatedReport(s);
    if (recovered) return recovered;
  }
  return null;
}

export function reportParts(raw: unknown): ReportParts {
  const r = parseReport(raw);
  if (r) {
    return {
      chip: r.chip || '',
      narrative: r.narrative || '',
      trace: Array.isArray(r.trace) ? r.trace : [],
      notes: Array.isArray(r.notes) ? r.notes : [],
      diff: (r.diff && Array.isArray(r.diff.files) && r.diff.files.length > 0) ? r.diff : null,
      docs: Array.isArray(r.docs)
        ? r.docs.filter((d): d is DocAttachment => !!d && typeof d.path === 'string' && typeof d.content === 'string')
        : [],
    };
  }
  let s = String(raw ?? '');
  const out: ReportParts = { chip: '', narrative: '', trace: [], notes: [], diff: null, docs: [] };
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
