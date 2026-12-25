// Pure interaction helpers for the Relay composer and rendered tables.
// Kept DOM-free so unit tests can cover selection math and sort semantics.

export type MarkdownAction =
  | 'bold' | 'italic' | 'code' | 'codeblock'
  | 'heading' | 'list' | 'checklist' | 'quote';

export interface SelectionEdit {
  value: string;
  start: number;
  end: number;
}

/** Apply a Markdown formatting action to a textarea value + selection. */
export function applyMarkdownAction(
  value: string,
  selStart: number,
  selEnd: number,
  action: MarkdownAction,
): SelectionEdit {
  const src = String(value ?? '');
  const start = Math.max(0, Math.min(selStart, src.length));
  const end = Math.max(start, Math.min(selEnd, src.length));
  const sel = src.slice(start, end);

  const wrap = (before: string, after: string, placeholder = '') => {
    const inner = sel || placeholder;
    const next = src.slice(0, start) + before + inner + after + src.slice(end);
    const cursorStart = start + before.length;
    return { value: next, start: cursorStart, end: cursorStart + inner.length };
  };

  if (action === 'bold') return wrap('**', '**', 'bold');
  if (action === 'italic') return wrap('*', '*', 'italic');
  if (action === 'code') {
    if (sel.includes('\n')) return wrap('```\n', '\n```', '');
    return wrap('`', '`', 'code');
  }
  if (action === 'codeblock') return wrap('```\n', '\n```', sel ? '' : 'code');

  // Line-prefix actions operate on every line touched by the selection.
  const lineStart = src.lastIndexOf('\n', Math.max(0, start - 1)) + 1;
  const lineEndIdx = src.indexOf('\n', end);
  const lineEnd = lineEndIdx < 0 ? src.length : lineEndIdx;
  const block = src.slice(lineStart, lineEnd);
  const prefix = action === 'heading' ? '## ' : action === 'list' ? '- ' : action === 'checklist' ? '- [ ] ' : '> ';
  const lines = block.split('\n');
  const transformed = lines.map((line) => {
    if (action === 'heading') return line.startsWith('# ') || line.startsWith('## ') ? line : prefix + line;
    if (line.trim() === '') return line;
    return prefix + line.replace(/^(?:[-*+]\s+(?:\[[ xX]\]\s+)?|>\s+)/, '');
  });
  const nextBlock = transformed.join('\n');
  const next = src.slice(0, lineStart) + nextBlock + src.slice(lineEnd);
  const delta = nextBlock.length - block.length;
  const newStart = start + (action === 'heading' ? 3 : prefix.length);
  return {
    value: next,
    start: Math.min(next.length, newStart),
    end: Math.max(Math.min(next.length, end + delta), newStart),
  };
}

export type SortValue = { kind: 'num'; value: number } | { kind: 'str'; value: string };

/** Parse a table cell for stable numeric-or-lexical sorting (units tolerated). */
export function parseSortValue(raw: unknown): SortValue {
  const text = String(raw ?? '').replace(/\u00a0/g, ' ').trim();
  const compact = text.replace(/,/g, '');
  const num = compact.match(/^[-+]?\d+(?:\.\d+)?(?:\s*%|\s*[A-Za-zµ/]+)?$/);
  if (num) {
    const n = Number(compact.match(/^[-+]?\d+(?:\.\d+)?/)?.[0] ?? 'NaN');
    if (Number.isFinite(n)) return { kind: 'num', value: n };
  }
  return { kind: 'str', value: text.toLowerCase() };
}

/** Compare two cell texts ascending or descending; missing values sort last. */
export function compareSortText(a: unknown, b: unknown, direction: 'ascending' | 'descending' = 'ascending'): number {
  const sa = String(a ?? '').trim();
  const sb = String(b ?? '').trim();
  if (!sa && !sb) return 0;
  if (!sa) return 1;
  if (!sb) return -1;
  const va = parseSortValue(sa);
  const vb = parseSortValue(sb);
  let cmp = 0;
  if (va.kind === 'num' && vb.kind === 'num') {
    const diff = va.value - vb.value;
    cmp = diff > 0 ? 1 : diff < 0 ? -1 : 0;
  } else {
    cmp = va.value > vb.value ? 1 : va.value < vb.value ? -1 : 0;
  }
  return direction === 'descending' ? -cmp : cmp;
}

/** Build a Markdown table from DOM-like row texts (used by "Copy table"). */
export function markdownTableText(rows: string[][]): string {
  if (!rows.length) return '';
  const clean = rows.map(r => r.map(c => String(c ?? '').replace(/\|/g, '\\|').replace(/\s+/g, ' ').trim()));
  const width = Math.max(...clean.map(r => r.length));
  const pad = (r: string[]) => { const out = r.slice(); while (out.length < width) out.push(''); return out; };
  const head = pad(clean[0]);
  const sep = head.map(() => '---');
  const body = clean.slice(1).map(pad);
  return [head, sep, ...body].map(r => '| ' + r.join(' | ') + ' |').join('\n');
}
