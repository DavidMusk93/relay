// Structured report bodies: {"v":1,"status","chip","narrative","trace":[],"notes":[]}.
  export const isTimeout = (b: unknown): boolean => {
  const r = parseReport(b);
  if (r) return r.status === 'timeout';
  return /^timed out/.test(legacyReportParts(b).chip);
};
  /* A report is a structured message: {"v":1,"status","chip","narrative","trace":[],"notes":[]}.
   * The web layer renders fields; it never parses markers out of a body. A plain
   * text report (written before the structured protocol) renders as markdown. */
  export function parseReport(raw) {
    const s = String(raw ?? '').trim();
    if (!s.startsWith('{')) return null;
    try {
      const v = JSON.parse(s);
      if (v && typeof v === 'object' && typeof v.narrative === 'string') return v;
    } catch (e) {}
    return null;
  }
export type ReportData = { v?: number; status?: string; chip?: string; narrative?: string; trace?: string[]; notes?: string[] };
export type ReportParts = { chip: string; narrative: string; trace: string[]; notes: string[] };

/**
 * A report written before the structured protocol was one string glued
 * together by the loop: an optional status line, the narrative, an execution
 * trace appendix and dispatch notes. Split those markers so an old report in
 * the feed renders like a structured one instead of raw trace text.
 */
export function legacyReportParts(raw: unknown): ReportParts {
  let s = String(raw ?? '');
  const out: ReportParts = { chip: '', narrative: '', trace: [], notes: [] };
  const bracketed = s.match(/^\[([^\]\n]{3,120})\]\s*\n/);
  const parens = s.match(/^\(([^)\n]{3,200})\)\s*(?:\n|$)/);
  if (bracketed) { out.chip = bracketed[1]; s = s.slice(bracketed[0].length); }
  else if (parens) { out.chip = parens[1]; s = s.slice(parens[0].length); }
  const notesMark = '\n\n---\n';
  const ni = s.lastIndexOf(notesMark);
  if (ni >= 0) {
    out.notes = s.slice(ni + notesMark.length).trim().split('\n')
      .map((l) => l.replace(/^[-*]\s+/, '').trim()).filter(Boolean);
    s = s.slice(0, ni);
  }
  const traceMark = '\n\n--- execution trace (last lines) ---\n';
  const ti = s.indexOf(traceMark);
  if (ti >= 0) {
    out.trace = s.slice(ti + traceMark.length).trim().split('\n').map((l) => l.trimEnd()).filter((l) => l.trim());
    s = s.slice(0, ti);
  }
  out.narrative = s.trim();
  return out;
}
