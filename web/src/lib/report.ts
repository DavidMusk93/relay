// Structured report bodies: {"v":1,"status","chip","narrative","trace":[],"notes":[]}.
// The web layer renders structured JSON fields and never scrapes text markers.
export type ReportData = {
  v?: number;
  status?: string;
  chip?: string;
  narrative?: string;
  trace?: string[];
  notes?: string[];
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

export const isTimeout = (b: unknown): boolean => {
  const r = parseReport(b);
  return r ? r.status === 'timeout' : false;
};
