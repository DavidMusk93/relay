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

/**
 * Choose which replies to render for a thread:
 * - In Focus View or when expanded (or <= 4 replies): show all replies chronologically.
 * - In folded Feed View (> 4 replies): always retain ALL live replies, the latest
 *   agent `report`, and the last 2 replies, ordered chronologically so neither
 *   active runs nor the latest execution output are ever hidden behind `slice(-2)`.
 */
export function selectVisibleReplies<T extends MsgLike>(
  replies: T[],
  isLive: (id: number) => boolean,
  expanded: boolean,
): T[] {
  const ordered = [...replies].sort((a, b) => Number(a.id || 0) - Number(b.id || 0));
  if (expanded || ordered.length <= 4) return ordered;
  const keep = new Set<number>();
  for (const r of ordered) {
    const id = Number(r.id || 0);
    if (id && isLive(id)) keep.add(id);
  }
  for (let i = ordered.length - 1; i >= 0; i--) {
    if (ordered[i].kind === 'report') {
      keep.add(Number(ordered[i].id || 0));
      break;
    }
  }
  for (const r of ordered.slice(-2)) keep.add(Number(r.id || 0));
  return ordered.filter(r => keep.has(Number(r.id || 0)));
}

/**
 * Build a structural key for all active runs in a thread, keyed by (targetId, agent)
 * and whether execution events have arrived yet (0 = compact bar, 1 = full run-body).
 * Prevents concurrent same-agent runs from colliding and guarantees compact -> full
 * DOM upgrade as soon as the first execution event streams in.
 */
export function progressStructKey(
  progressByTarget: Map<number, Map<string, any>> | undefined,
  traces: Map<string, { lines?: string[] }>,
): string {
  if (!progressByTarget || !progressByTarget.size) return '';
  const items: string[] = [];
  progressByTarget.forEach((agentMap, targetId) => {
    agentMap.forEach((_pm, agent) => {
      const tr = traces.get(`${targetId}:${agent}`);
      const hasEvents = tr && Array.isArray(tr.lines) && tr.lines.length > 0 ? 1 : 0;
      items.push(`${targetId}:${agent}:${hasEvents}`);
    });
  });
  return items.sort().join(',');
}
