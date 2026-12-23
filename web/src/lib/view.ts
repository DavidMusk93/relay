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
 * - In Focus View or when expanded (or <= 4 replies): show all replies.
 * - In folded Feed View (> 4 replies): always retain ALL live replies, the latest
 *   agent `report`, and the last 2 replies.
 * - Live-First Attention Locality: completed replies stay chronological above,
 *   while actively executing replies are anchored at the bottom attention zone
 *   so running jobs are never buried in the middle of finished sibling reports.
 */
export function selectVisibleReplies<T extends MsgLike>(
  replies: T[],
  isLive: (id: number) => boolean,
  expanded: boolean,
): T[] {
  const ordered = [...replies].sort((a, b) => Number(a.id || 0) - Number(b.id || 0));
  let picked: T[];
  if (expanded || ordered.length <= 4) {
    picked = ordered;
  } else {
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
    picked = ordered.filter(r => keep.has(Number(r.id || 0)));
  }
  const done: T[] = [];
  const live: T[] = [];
  for (const r of picked) {
    if (isLive(Number(r.id || 0))) live.push(r);
    else done.push(r);
  }
  return [...done, ...live];
}

/**
 * Build a dedicated Sub-Job thread when focusing a derived task/review node
 * (e.g. #11076 inside parent thread #10777). Isolates the subtree rooted at
 * `focusId` from sibling branches and attaches ancestor breadcrumbs.
 * Returns `null` if `focusId` is already a top-level root or not found.
 */
export function extractSubJobThread(
  allMsgs: any[],
  liveList: any[],
  focusId: number,
): any | null {
  if (!focusId) return null;
  const byId = new Map<number, any>();
  for (const m of allMsgs) byId.set(Number(m.id), m);
  const focusMsg = byId.get(focusId);
  if (!focusMsg) return null;

  const ancestors: number[] = [];
  let cur = focusMsg;
  let guard = 0;
  while (cur && cur.reply_to && byId.has(Number(cur.reply_to)) && guard++ < 16) {
    const pid = Number(cur.reply_to);
    if (ancestors.includes(pid) || pid === focusId) break;
    ancestors.unshift(pid);
    cur = byId.get(pid);
  }
  if (!ancestors.length) return null;

  const inSubtree = (m: any): boolean => {
    let x = m;
    let g = 0;
    while (x && g++ < 16) {
      if (Number(x.id) === focusId) return true;
      if (!x.reply_to || !byId.has(Number(x.reply_to))) return false;
      x = byId.get(Number(x.reply_to));
    }
    return false;
  };

  const replies: any[] = [];
  let status: string | undefined;
  for (const m of allMsgs) {
    if (Number(m.id) === focusId) continue;
    if (!inSubtree(m)) continue;
    if (m.kind === 'status') status = String(m.body || '').trim();
    else if (m.kind !== 'progress') replies.push(m);
  }

  const progress = new Map<string, any>();
  const progressByTarget = new Map<number, Map<string, any>>();
  for (const lp of (Array.isArray(liveList) ? liveList : [])) {
    const tid = Number(lp.task_id || 0);
    if (!tid || !byId.has(tid)) continue;
    if (!inSubtree(byId.get(tid))) continue;
    const synthetic = { id: Number(lp.seq || 0), from: lp.from, kind: 'progress', body: lp.body, ts: lp.ts, reply_to: tid };
    progress.set(lp.from, synthetic);
    if (!progressByTarget.has(tid)) progressByTarget.set(tid, new Map());
    progressByTarget.get(tid)!.set(lp.from, synthetic);
  }

  return {
    root: focusMsg,
    replies,
    status,
    progress,
    progressByTarget,
    parentRootId: ancestors[0],
    parentId: ancestors[ancestors.length - 1],
    parentChain: ancestors,
  };
}

export type ActiveJobItem = {
  workId: number;
  rootId: number;
  agents: string[];
  th: any;
};

/**
 * Expand active threads into independent per-execution Active Job entries so
 * parallel derived sub-jobs (e.g. #11044 & #11076 under #10777) each occupy
 * their own Mission Queue slot and open their own dedicated Sub-Job page.
 */
export function expandActiveJobs(activeThreads: any[]): ActiveJobItem[] {
  const out: ActiveJobItem[] = [];
  for (const th of activeThreads) {
    const rootId = Number(th.root && th.root.id) || 0;
    const byTarget: Map<number, Map<string, any>> | undefined = th.progressByTarget;
    if (byTarget && byTarget.size > 0) {
      byTarget.forEach((agentMap, tid) => {
        const agents = [...agentMap.keys()].filter(Boolean);
        if (agents.length) out.push({ workId: Number(tid), rootId, agents, th });
      });
    } else if (th.progress && th.progress.size > 0) {
      const agents = [...th.progress.keys()].filter(Boolean);
      out.push({ workId: rootId, rootId, agents, th });
    }
  }
  out.sort((a, b) => b.workId - a.workId);
  return out;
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
