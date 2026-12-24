/**
 * Relay structured note directives.
 *
 * `relay-loop` emits two machine-readable note lines that must render as the
 * same kind of compact pill, never as raw prose:
 *
 *   dispatched @flowkit (depth 1, message #13235)      -> delegation pill
 *   escalating review -> @opencode (depth 1)           -> escalation pill
 *
 * Historically only `dispatched` had a pill and only the past-tense
 * `escalated` spelling matched, so `escalating review -> @x (depth N)` fell
 * through to a plain bullet while a delegation became a clickable chip. This
 * module is the single grammar used by the Markdown renderer
 * (`lib/markdown.ts`), the report note pills (`app.ts`), and the render lint,
 * so the two families cannot drift apart again.
 */
import { esc } from './text.js';

export type DirectiveKind = 'dispatch' | 'escalation';

export interface DirectiveNote {
  kind: DirectiveKind;
  /** Target agent, always normalized to a leading `@`. */
  target: string;
  /** Delegation/review depth, `0` when the note carries none. */
  depth: number;
  /** Message id of the child task/review, `0` when the note carries none. */
  messageId: number;
  /** Escalation tier label as emitted (`review`, `l1`, `sota`, ...); `''` when absent. */
  tier: string;
  /** Original line the note was parsed from. */
  raw: string;
}

export interface DirectiveLine {
  /** Leading address mention or list marker, e.g. `@opendesign`; `''` when absent. */
  prefix: string;
  note: DirectiveNote;
  /** Trailing prose after the directive on the same line; `''` when absent. */
  rest: string;
}

const TARGET_CHARS = 'A-Za-z0-9_.:/-';
const TARGET = `[@${TARGET_CHARS}]+`;
const ARROW = '(?:->|-->|=>|→|⟶)';

/* `dispatched @agent (depth N, message #M)` — the whole line, as relay-loop writes it. */
const DISPATCH_RE = new RegExp(
  `^dispatched\\s+(${TARGET})\\s*\\(([^)]*\\bdepth\\s*\\d+[^)]*)\\)\\s*$`,
  'i',
);

/* `escalat(ing|ed) [tier] -> @agent [(depth N[, message #M])] [rest]` */
const ESCALATION_RE = new RegExp(
  `^escalat(?:ing|ed)\\b(?:\\s+([A-Za-z][A-Za-z0-9_-]*))?\\s*${ARROW}\\s*(${TARGET})(?:\\s*\\(([^)]*)\\))?\\s*(.*)$`,
  'i',
);

/* An address mention directly in front of a directive, e.g. `@opendesign escalating review -> …`. */
const ADDRESS_PREFIX_RE = new RegExp(
  `^(@[${TARGET_CHARS}]+)\\s+(?=(?:escalat(?:ing|ed)|dispatched)\\b)`,
  'i',
);

function at(target: string): string {
  const t = target.trim();
  return t.startsWith('@') ? t : '@' + t;
}

function num(re: RegExp, src: string): number {
  const m = re.exec(src);
  if (!m) return 0;
  const n = Number(m[1]);
  return Number.isFinite(n) && n > 0 ? n : 0;
}

function metaOf(group: string | undefined): { depth: number; messageId: number } {
  const meta = group || '';
  return {
    depth: num(/\bdepth\s*(\d+)/i, meta),
    messageId: num(/(?:message\s*)?#(\d+)/i, meta),
  };
}

function escalationNote(target: string, tier: string | undefined, meta: string | undefined, raw: string): DirectiveNote {
  const m = metaOf(meta);
  return {
    kind: 'escalation',
    target: at(target),
    depth: m.depth,
    messageId: m.messageId,
    tier: (tier || '').toLowerCase(),
    raw,
  };
}

/**
 * Parse one note line into a directive note.
 *
 * Returns `null` for anything that is not a structured directive — including
 * `escalation skipped: …` bookkeeping notes, which stay prose.
 */
export function parseDirectiveNote(raw: string): DirectiveNote | null {
  const line = splitDirectiveLine(raw);
  if (!line || line.rest) return null;
  return line.note;
}

/**
 * Split a rendered Markdown line into an optional leading address, the
 * directive itself, and any trailing prose, so a note can be turned into a
 * pill in place without losing the surrounding sentence.
 */
export function splitDirectiveLine(raw: string): DirectiveLine | null {
  let s = String(raw ?? '').trim();
  if (!s) return null;
  const marker = /^[-*+]\s+/.exec(s);
  if (marker) s = s.slice(marker[0].length);
  if (!s) return null;
  let prefix = '';
  const addr = ADDRESS_PREFIX_RE.exec(s);
  if (addr) {
    prefix = addr[1];
    s = s.slice(addr[0].length);
  }
  const d = DISPATCH_RE.exec(s);
  if (d) {
    const meta = metaOf(d[2]);
    return {
      prefix,
      note: { kind: 'dispatch', target: at(d[1]), depth: meta.depth, messageId: meta.messageId, tier: '', raw: s },
      rest: '',
    };
  }
  const e = ESCALATION_RE.exec(s);
  if (e) {
    return {
      prefix,
      note: escalationNote(e[2], e[1], e[3], s),
      rest: (e[4] || '').trim(),
    };
  }
  return null;
}

/**
 * Render a directive note as a pill. Delegation and escalation share the same
 * shape — icon + verb + target + reference — and a jump button whenever the
 * child message id is known.
 */
export function renderDirectivePill(note: DirectiveNote): string {
  const target = at(note.target || '@unknown');
  const dispatch = note.kind === 'dispatch';
  const cls = dispatch ? 'dispatch-pill' : 'esc-pill';
  const icon = dispatch ? '↗' : '⚑';
  const verb = dispatch ? 'delegate' : 'review';
  const ref = note.messageId > 0 ? `#${note.messageId}` : (note.depth > 0 ? `depth ${note.depth}` : '');
  const depthNote = note.depth > 0 ? ` (depth ${note.depth})` : '';
  const label = `${target}${ref ? ` · ${ref}` : ''}`;
  const kindAttr = `data-note-kind="${note.kind}"`;
  if (note.messageId > 0) {
    const title = dispatch
      ? `Open delegated task #${note.messageId}${depthNote}`
      : `Open ${note.tier ? note.tier + ' ' : ''}review request #${note.messageId}${depthNote}`;
    return `<button type="button" class="meta-pill ${cls}" ${kindAttr} data-open="${note.messageId}" title="${esc(title)}">`
      + `<span class="dp-dir">${icon}</span> ${verb} ${esc(label)}</button>`;
  }
  const title = dispatch
    ? `Delegated to ${target}${depthNote}`
    : `Review escalated to ${target}${depthNote}`;
  return `<span class="meta-pill ${cls}" ${kindAttr} title="${esc(title)}">`
    + `<span class="dp-dir">${icon}</span> ${verb} ${esc(label)}</span>`;
}

interface RelayMessageLike {
  id?: number | string;
  reply_to?: number | string;
  kind?: string;
  from?: string;
  to?: string[] | string;
}

function targetsOf(m: RelayMessageLike): string[] {
  const to = Array.isArray(m?.to) ? m.to : (m?.to ? [m.to] : []);
  return to.map((x: any) => String(x).replace(/^@/, '').trim()).filter(Boolean);
}

/**
 * Find the child review/delegation message an escalation note points at.
 *
 * `relay-loop` replies with the review request to the report it judged but only
 * learns that message id after the report is already posted, so the note itself
 * carries `depth` but no `message #`. Resolving it here keeps the escalation
 * pill jumpable exactly like a delegation pill.
 */
export function resolveEscalationMessageId(
  parentMsgId: number,
  target: string,
  messages: RelayMessageLike[] | undefined | null,
): number {
  const pid = Number(parentMsgId) || 0;
  const tgt = String(target || '').replace(/^@/, '').trim();
  if (!pid || !tgt || !Array.isArray(messages)) return 0;
  let best = 0;
  let bestIsReview = false;
  for (const m of messages) {
    if (!m) continue;
    const id = Number(m.id) || 0;
    if (!id || id === pid) continue;
    if (Number(m.reply_to) !== pid) continue;
    if (m.kind === 'report' || m.kind === 'progress' || m.kind === 'control') continue;
    if (!targetsOf(m).includes(tgt)) continue;
    const isReview = m.kind === 'review';
    if (isReview && !bestIsReview) {
      best = id;
      bestIsReview = true;
    } else if (!bestIsReview && id > best) {
      best = id;
    }
  }
  return best;
}
