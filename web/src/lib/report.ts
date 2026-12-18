// Structured report bodies: {"v":1,"status","chip","narrative","trace":[],"notes":[]}.
// Historical pre-JSON reports still present in the Raft log have their trailing
// execution trace / status line separated so raw "+12s | ..." lines never spill
// into prose paragraphs.
export type ReportData = {
  v?: number;
  status?: string;
  chip?: string;
  narrative?: string;
  trace?: string[];
  notes?: string[];
};

export type ReportParts = {
  chip: string;
  narrative: string;
  trace: string[];
  notes: string[];
};

export function parseReport(raw: unknown): ReportData | null {
  const s = String(raw ?? '').trim();
  if (!s.startsWith('{')) return null;
  try {
    const v = JSON.parse(s);
    if (v && typeof v === 'object' && typeof v.narrative === 'string') return v as ReportData;
  } catch (e) {}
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
    };
  }
  let s = String(raw ?? '');
  const out: ReportParts = { chip: '', narrative: '', trace: [], notes: [] };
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
