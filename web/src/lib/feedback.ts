export type VoteKind = 'up' | 'down' | '';

export interface FeedbackComment {
  id: number;
  from: string;
  ts: number;
  text: string;
}

export interface FeedbackSummary {
  up: number;
  down: number;
  userVote: VoteKind;
  comments: FeedbackComment[];
}

export interface ParsedFeedback {
  type: 'vote' | 'comment';
  target: number;
  vote?: VoteKind;
  text?: string;
}

export function parseFeedbackBody(body: unknown, fallbackTarget = 0): ParsedFeedback | null {
  const s = String(body || '').trim();
  if (!s.startsWith('{')) return null;
  try {
    const j = JSON.parse(s);
    if (!j || typeof j !== 'object') return null;
    const target = Number(j.target || fallbackTarget || 0);
    if (!target || !Number.isFinite(target)) return null;
    if (j.type === 'vote') {
      const v = j.vote === 'up' ? 'up' : j.vote === 'down' ? 'down' : '';
      return { type: 'vote', target, vote: v };
    }
    if (j.type === 'comment') {
      const text = String(j.text || '').trim();
      if (!text) return null;
      return { type: 'comment', target, text };
    }
    return null;
  } catch {
    return null;
  }
}

export function formatFeedbackPayload(opts: {
  type: 'vote' | 'comment';
  target: number;
  vote?: VoteKind;
  text?: string;
}): string {
  if (opts.type === 'vote') {
    return JSON.stringify({
      type: 'vote',
      target: Number(opts.target),
      vote: opts.vote === 'up' ? 'up' : opts.vote === 'down' ? 'down' : '',
    });
  }
  return JSON.stringify({
    type: 'comment',
    target: Number(opts.target),
    text: String(opts.text || '').trim(),
  });
}

/**
 * Aggregate all `kind === 'feedback'` messages by target message ID.
 * Latest vote per `(target, from)` wins, allowing clean toggle/change without
 * mutating Raft history. Comments are ordered chronologically.
 */
export function aggregateFeedback(messages: any[], viewer = 'lead'): Map<number, FeedbackSummary> {
  const byTarget = new Map<number, { votes: Map<string, VoteKind>; comments: FeedbackComment[] }>();
  const ordered = [...(messages || [])]
    .filter((m) => m && m.kind === 'feedback')
    .sort((a, b) => Number(a.id || 0) - Number(b.id || 0));

  for (const m of ordered) {
    const parsed = parseFeedbackBody(m.body, Number(m.reply_to || 0));
    if (!parsed) continue;
    let bucket = byTarget.get(parsed.target);
    if (!bucket) {
      bucket = { votes: new Map(), comments: [] };
      byTarget.set(parsed.target, bucket);
    }
    const actor = String(m.from || 'lead').trim().toLowerCase() || 'lead';
    if (parsed.type === 'vote') {
      if (parsed.vote) bucket.votes.set(actor, parsed.vote);
      else bucket.votes.delete(actor);
    } else if (parsed.type === 'comment' && parsed.text) {
      bucket.comments.push({
        id: Number(m.id || 0),
        from: String(m.from || 'lead'),
        ts: Number(m.ts || 0),
        text: parsed.text,
      });
    }
  }

  const out = new Map<number, FeedbackSummary>();
  const viewerKey = String(viewer || 'lead').trim().toLowerCase();
  for (const [target, bucket] of byTarget.entries()) {
    let up = 0;
    let down = 0;
    for (const v of bucket.votes.values()) {
      if (v === 'up') up++;
      else if (v === 'down') down++;
    }
    out.set(target, {
      up,
      down,
      userVote: bucket.votes.get(viewerKey) || '',
      comments: bucket.comments,
    });
  }
  return out;
}

export function buildInterruptRestartBody(opts: {
  rootId: number;
  originalGoal?: string;
  instruction: string;
  agent?: string;
}): string {
  const ag = String(opts.agent || '').replace(/^@/, '').trim();
  const goal = String(opts.originalGoal || '').replace(/\s+/g, ' ').trim().slice(0, 160);
  const inst = String(opts.instruction || '').trim();
  const head = goal
    ? `[Interrupt & Restart #${opts.rootId} | Goal: ${goal}]`
    : `[Interrupt & Restart #${opts.rootId}]`;
  const prefix = ag && !inst.includes('@' + ag) ? `@${ag} ` : '';
  return `${prefix}${head}\n\nSupplemental input / correction:\n${inst}`;
}
