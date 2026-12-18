// Structured report bodies: {"v":1,"status","chip","narrative","trace":[],"notes":[]}.
  export const isTimeout = b => { const r = parseReport(b); return !!r && r.status === 'timeout'; };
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
