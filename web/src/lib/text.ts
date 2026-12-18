// Pure value formatting shared by the shell and the panels. No DOM access.

export const esc = (s: unknown): string =>
  String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c] as string));

export const initials = (n: unknown): string =>
  String(n || '?').split(/[-_.\s]+/).filter(Boolean).slice(0, 2).map((p) => p[0]).join('').toUpperCase().slice(0, 2) || '?';

const enc = new TextEncoder();
export const utf8Bytes = (s: unknown): number => enc.encode(String(s || '')).length;

export const relTime = (ts: number): string => {
  if (!ts) return '';
  const d = Math.max(0, Math.floor((Date.now() - ts) / 1000));
  if (d < 60) return d + 's';
  if (d < 3600) return Math.floor(d / 60) + 'm';
  if (d < 86400) return Math.floor(d / 3600) + 'h';
  return Math.floor(d / 86400) + 'd';
};

export const HUES = ['#0b5fff', '#0f9d6e', '#7c3aed', '#c2410c', '#0891b2', '#be185d'];
export const hue = (name: string): string => {
  if (name === 'lead') return '#ff4a00';
  if (name === 'system') return '#c42b1c';
  let h = 0;
  for (let i = 0; i < name.length; i++) h = ((h << 5) - h + name.charCodeAt(i)) | 0;
  return HUES[Math.abs(h) % HUES.length];
};

/** Collapse whitespace to one line and clip to `max` characters with an ellipsis. */
export const oneLine = (v: unknown, max: number): string => {
  const flat = String(v || '').replace(/\s+/g, ' ').trim();
  return flat.length > max ? flat.slice(0, max) + '…' : flat;
};

/** oneLine without the light markdown markers, for card titles. */
export const plainTitle = (v: unknown, max: number): string =>
  oneLine(String(v || '').replace(/^#{1,4}\s+/gm, '').replace(/\*\*([^*]+)\*\*/g, '$1').replace(/`([^`]+)`/g, '$1'), max);

/** Clip a long text with a visible truncation marker. */
export const clip = (text: unknown, n: number): string => {
  const t = String(text || '');
  return t.length <= n ? t : t.slice(0, n) + `\n…[truncated ${t.length - n} chars]`;
};
