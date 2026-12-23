// Pure view-model helpers for Relay FE message identity, handoff chains,
// and multi-agent thread attribution. Extracted from app.ts so every UI
// logic invariant is covered by automated unit tests before deploy.

export type MsgLike = {
  id?: number;
  from?: string;
  to?: string[];
  kind?: string;
  depth?: number;
  chain?: string[];
  reply_to?: number;
};

export type SubjectInfo = {
  name: string;
  assignedBy: string;
  extraTargets: string[];
};

/** Extract non-channel @agent targets in order, stripped of leading `@`. */
export function cleanTargets(m: MsgLike | null | undefined): string[] {
  const to = Array.isArray(m && m.to) ? m!.to! : [];
  const out: string[] = [];
  for (const raw of to) {
    const s = String(raw || '').trim();
    if (!s || s.startsWith('#')) continue;
    const name = s.replace(/^@/, '');
    if (name && !out.includes(name)) out.push(name);
  }
  return out;
}

/**
 * Resolve the executing subject of a message:
 * - For `task` / `review` addressed to explicit `@agent` target(s), the first
 *   target (`to`) is the executing subject and `from` is `assignedBy`.
 * - For `report` / `msg` / `probe` (or broadcast tasks), `from` is the subject.
 */
export function subjectOf(m: MsgLike | null | undefined): SubjectInfo {
  const targets = cleanTargets(m);
  if (m && (m.kind === 'task' || m.kind === 'review') && targets.length > 0) {
    return {
      name: targets[0],
      assignedBy: m.from && m.from !== targets[0] ? String(m.from) : '',
      extraTargets: targets.slice(1),
    };
  }
  return { name: String((m && m.from) || ''), assignedBy: '', extraTargets: [] };
}

/**
 * Build the deduplicated `chain -> from -> to` handoff label for depth >= 1
 * messages (prevents `gpt -> gpt` when `chain` already ends with `from`).
 */
export function handoffChainLabel(m: MsgLike | null | undefined): string {
  if (!m || !m.depth) return '';
  const hops: string[] = [];
  const pushHop = (x: string) => {
    const s = String(x || '').trim().replace(/^@/, '');
    if (s && hops[hops.length - 1] !== s) hops.push(s);
  };
  const ch = Array.isArray(m.chain) ? m.chain.filter(Boolean) : [];
  for (const c of ch) pushHop(c);
  if (m.from) pushHop(m.from);
  const targets = cleanTargets(m);
  if (targets.length) pushHop(targets.join(', '));
  return hops.length >= 2 ? hops.join(' → ') : `handoff d${m.depth}`;
}

/**
 * Resolve the primary executing agent(s) label for a Mission Queue item:
 * - If multiple agents are live in parallel, list all of them (`@fd · @opencode`).
 * - Otherwise prefer live agent -> root `to` target -> first report author -> root `from`.
 */
export function queueAgentDisplay(
  liveAgents: string[],
  root: MsgLike,
  firstReportAuthor: string,
  workId: number,
): { primary: string; display: string } {
  const cleanLive = liveAgents.filter(Boolean);
  const primary = cleanLive[0] || cleanTargets(root)[0] || firstReportAuthor || String(root.from || '');
  const display = cleanLive.length > 1
    ? cleanLive.map(a => '@' + a).join(' · ')
    : (primary ? '@' + primary : '#' + workId);
  return { primary, display };
}
