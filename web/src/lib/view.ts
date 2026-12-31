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
  body?: string;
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
    // Human/system identities are not runnable agents; never surface them as targets.
    if (name && name !== 'lead' && name !== 'system' && !out.includes(name)) out.push(name);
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
  // Preserve Raft-authoritative running tasks even if in-memory live_progress
  // has not received a heartbeat yet (e.g. right after relayd restart).
  const subtreeMsgs = [focusMsg, ...replies];
  for (const m of subtreeMsgs) {
    if (m.state !== 'running') continue;
    const tid = Number(m.id);
    if (progressByTarget.has(tid)) continue;
    const ag = String(m.claimed_by || subjectOf(m).name || m.from || '');
    if (!ag) continue;
    const synthetic = { id: 0, from: ag, kind: 'progress', body: `#${tid} · running`, ts: m.ts, reply_to: tid };
    if (!progress.has(ag)) progress.set(ag, synthetic);
    progressByTarget.set(tid, new Map([[ag, synthetic]]));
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

export type TaskGraphNode = {
  id: number;
  agent: string;
  kind: string;
  status: 'live' | 'done' | 'failed' | 'open';
  summary: string;
  ts: number;
  isCurrent: boolean;
  isRoot: boolean;
};

export type TaskGraph = {
  upstream: TaskGraphNode[];
  current: TaskGraphNode;
  siblings: TaskGraphNode[];
  downstream: TaskGraphNode[];
};

/**
 * Build a structured 3-layer dependency graph centered on `currentId`:
 * - `upstream`: ancestor execution chain ("who spawned me", root -> parent)
 * - `current` + `siblings`: "where I am" and parallel sibling branches
 * - `downstream`: child tasks/reviews spawned by `currentId` (traversing through
 *   intermediate `report` messages so handoff chains stay connected).
 * Returns `null` for isolated single-node tasks with no lineage.
 */
export function buildTaskGraph(
  allMsgs: any[],
  liveList: any[],
  currentId: number,
): TaskGraph | null {
  if (!currentId) return null;
  const byId = new Map<number, any>();
  const childrenByParent = new Map<number, any[]>();
  for (const m of allMsgs) {
    if (!m || m.kind === 'progress' || m.kind === 'status') continue;
    const id = Number(m.id);
    byId.set(id, m);
    const pid = Number(m.reply_to || 0);
    if (pid) {
      let arr = childrenByParent.get(pid);
      if (!arr) { arr = []; childrenByParent.set(pid, arr); }
      arr.push(m);
    }
  }
  const curMsg = byId.get(currentId);
  if (!curMsg) return null;

  const liveTargets = new Set<number>();
  for (const lp of (Array.isArray(liveList) ? liveList : [])) {
    const tid = Number(lp.task_id || 0);
    if (tid) liveTargets.add(tid);
  }

  const isExecNode = (m: any) =>
    m && (m.kind === 'task' || m.kind === 'review' || (m.kind === 'msg' && Number(m.depth || 0) > 0));

  const statusOfNode = (m: any): 'live' | 'done' | 'failed' | 'open' => {
    const id = Number(m.id);
    if (liveTargets.has(id) || m.state === 'running') return 'live';
    const kids = childrenByParent.get(id) || [];
    const reports = kids.filter(k => k.kind === 'report');
    if (reports.length) {
      const lastRep = reports[reports.length - 1];
      const body = String(lastRep.body || '');
      if (/"status"\s*:\s*"(?:error|timeout|stopped)"/.test(body)) return 'failed';
      return 'done';
    }
    // Check if any direct child execution is live.
    if (kids.some(k => liveTargets.has(Number(k.id)) || k.state === 'running')) return 'live';
    return 'open';
  };

  const toNode = (m: any, isCurrent = false, isRoot = false): TaskGraphNode => {
    const subj = subjectOf(m);
    const targets = cleanTargets(m);
    const agent = (m.kind === 'msg' && Number(m.depth || 0) > 0 && targets.length > 0)
      ? targets[0]
      : (subj.name || String(m.from || ''));
    const raw = String(m.body || '').replace(/\s+/g, ' ').trim();
    const summary = raw.length > 64 ? raw.slice(0, 63) + '…' : raw;
    return {
      id: Number(m.id),
      agent,
      kind: String(m.kind || 'task'),
      status: statusOfNode(m),
      summary,
      ts: Number(m.ts || 0),
      isCurrent,
      isRoot,
    };
  };

  // 1. Upstream chain: walk reply_to upward, collapsing intermediate `report` wrappers.
  const rawAncestors: any[] = [];
  let walk = curMsg;
  let guard = 0;
  while (walk && walk.reply_to && byId.has(Number(walk.reply_to)) && guard++ < 20) {
    const parent = byId.get(Number(walk.reply_to));
    if (!parent || rawAncestors.some(a => a.id === parent.id) || parent.id === curMsg.id) break;
    rawAncestors.unshift(parent);
    walk = parent;
  }
  const rootId = rawAncestors.length ? Number(rawAncestors[0].id) : Number(curMsg.id);
  const upstream = rawAncestors
    .filter((a, idx) => idx === 0 || isExecNode(a))
    .map((a, idx) => toNode(a, false, idx === 0));

  // 2. Siblings: other execution nodes sharing the same logical parent (direct parent or parent's report).
  const siblings: TaskGraphNode[] = [];
  const directParent = upstream.length ? byId.get(upstream[upstream.length - 1].id) : null;
  if (directParent) {
    const cand: any[] = [];
    const seen = new Set<number>([Number(curMsg.id)]);
    const collectExecKids = (pid: number) => {
      for (const k of (childrenByParent.get(pid) || [])) {
        const kid = Number(k.id);
        if (seen.has(kid)) continue;
        if (isExecNode(k)) {
          seen.add(kid);
          cand.push(k);
        } else if (k.kind === 'report') {
          for (const rk of (childrenByParent.get(kid) || [])) {
            const rkid = Number(rk.id);
            if (!seen.has(rkid) && isExecNode(rk)) {
              seen.add(rkid);
              cand.push(rk);
            }
          }
        }
      }
    };
    collectExecKids(Number(directParent.id));
    cand.sort((a, b) => {
      const al = statusOfNode(a) === 'live' ? 1 : 0;
      const bl = statusOfNode(b) === 'live' ? 1 : 0;
      if (al !== bl) return bl - al;
      return Number(b.id) - Number(a.id);
    });
    for (const s of cand.slice(0, 3)) siblings.push(toNode(s, false, false));
  }

  // 3. Downstream: execution nodes spawned directly by currentId OR via currentId's report(s).
  const downCand: any[] = [];
  const downSeen = new Set<number>([Number(curMsg.id)]);
  for (const k of (childrenByParent.get(Number(curMsg.id)) || [])) {
    const kid = Number(k.id);
    if (isExecNode(k) && !downSeen.has(kid)) {
      downSeen.add(kid);
      downCand.push(k);
    } else if (k.kind === 'report') {
      for (const rk of (childrenByParent.get(kid) || [])) {
        const rkid = Number(rk.id);
        if (isExecNode(rk) && !downSeen.has(rkid)) {
          downSeen.add(rkid);
          downCand.push(rk);
        }
      }
    }
  }
  downCand.sort((a, b) => {
    const al = statusOfNode(a) === 'live' ? 1 : 0;
    const bl = statusOfNode(b) === 'live' ? 1 : 0;
    if (al !== bl) return bl - al;
    return Number(a.id) - Number(b.id);
  });
  const downstream = downCand.map(d => toNode(d, false, false));

  if (!upstream.length && !siblings.length && !downstream.length) return null;

  return {
    upstream,
    current: toNode(curMsg, true, Number(curMsg.id) === rootId),
    siblings,
    downstream,
  };
}

export type DagPoint = { x: number; y: number };
export type DagEdgeSpec = { d: string; cls: string; busY: number };

/**
 * Compute zero-crossing rounded orthogonal bus SVG paths from a single parent
 * anchor to one or more children on the next horizontal tier.
 * Invariant (verified by unit test): `busY` stays strictly inside the vertical
 * gutter `(parent.y, minChildY)` so edges never cross through card boxes.
 */
export function computeBusEdges(
  parent: DagPoint,
  children: { pt: DagPoint; cls: string }[],
): DagEdgeSpec[] {
  if (!children.length) return [];
  const minChildY = Math.min(...children.map(c => c.pt.y));
  const gap = Math.max(4, minChildY - parent.y);
  const busY = Math.round(parent.y + gap * 0.5);
  const r = Math.min(8, Math.floor(gap * 0.25));
  return children.map(({ pt, cls }) => {
    const dx = pt.x - parent.x;
    if (Math.abs(dx) <= 2) {
      return { d: `M ${parent.x} ${parent.y} L ${pt.x} ${pt.y}`, cls, busY };
    }
    const dir = dx > 0 ? 1 : -1;
    const rad = Math.min(r, Math.floor(Math.abs(dx) / 2));
    const d = [
      `M ${parent.x} ${parent.y}`,
      `L ${parent.x} ${busY - rad}`,
      `Q ${parent.x} ${busY} ${parent.x + dir * rad} ${busY}`,
      `L ${pt.x - dir * rad} ${busY}`,
      `Q ${pt.x} ${busY} ${pt.x} ${busY + rad}`,
      `L ${pt.x} ${pt.y}`,
    ].join(' ');
    return { d, cls, busY };
  });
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

export interface RunBodyFitInput {
  feedTop: number;
  feedBottom: number;
  bodyTop: number;
  footHeight: number;
  focused: boolean;
  expanded: boolean;
  isLive: boolean;
  isLastRun: boolean;
  bottomPad?: number;
}

/**
 * Compute adaptive max-height (px, or null for unconstrained) for a `.run-body`
 * panel so it utilizes the empty viewport space below it in `#feedScroll`
 * instead of staying clamped to a fixed 340px box.
 */
export function computeAdaptiveRunBodyHeight(input: RunBodyFitInput): number {
  const feedHeight = Math.max(240, input.feedBottom - input.feedTop);
  const pad = input.bottomPad ?? 20;
  const remaining = Math.floor(input.feedBottom - input.bodyTop - input.footHeight - pad);
  const viewportCap = Math.max(260, Math.floor(feedHeight - input.footHeight - 88));
  if (input.expanded) return viewportCap;

  if (input.focused) {
    const floor = Math.min(viewportCap, Math.max(320, Math.floor(feedHeight * 0.68)));
    return Math.max(floor, Math.min(viewportCap, remaining));
  }

  const base = Math.max(340, Math.min(640, Math.floor(feedHeight * 0.52)));
  if ((input.isLastRun || input.isLive) && remaining > base) {
    return Math.min(viewportCap, remaining);
  }
  return base;
}

export interface RunRenderVisibilityInput {
  hidden?: boolean;
  occluded?: boolean;
  panelTop: number;
  panelBottom: number;
  feedTop: number;
  feedBottom: number;
  margin?: number;
}

/**
 * Decide whether an agent execution output panel should be rendered or patched
 * right now. Hidden tabs, an open result reader/diff overlay, and panels outside
 * the feed viewport (plus a small prefetch margin) are deferred until the
 * operator can actually see them, so background live output never churns DOM
 * or shifts layout while a result is being read.
 */
export function shouldRenderRunOutput(input: RunRenderVisibilityInput): boolean {
  if (input.hidden || input.occluded) return false;
  const margin = input.margin ?? 240;
  if (input.panelBottom < input.feedTop - margin) return false;
  if (input.panelTop > input.feedBottom + margin) return false;
  return true;
}

export const RUN_LAZY_INITIAL = 16;
export const RUN_LAZY_STEP = 32;

/**
 * Compute the start index for lazy-rendered `.run-body` events.
 * Keeps initial DOM light (latest 40 events) while allowing seamless
 * scroll-up / click-to-load access to 100% of retained history.
 */
export function computeRunWindowStart(totalEvents: number, loadedCount = RUN_LAZY_INITIAL, showAll = false): number {
  if (showAll || totalEvents <= 0) return 0;
  const count = Math.max(RUN_LAZY_INITIAL, loadedCount || RUN_LAZY_INITIAL);
  return totalEvents > count ? totalEvents - count : 0;
}

export interface DispatchDuplexInfo {
  target: string;
  childId: number;
  status: 'running' | 'done' | 'failed' | 'queued' | 'dispatched';
  reportId: number;
  reportSummary: string;
  callbackId: number;
  callbackTo: string;
}

/**
 * Resolve full-duplex handoff status for a `relay-dispatch` block inside a parent
 * report/message: links the outbound dispatched task (`#childId`), the worker's
 * live/completed reply (`#reportId` + one-line summary), and the inbound wakeup
 * callback (`#callbackId` -> `@caller`).
 */
export function resolveDispatchDuplex(
  parentMsgId: number,
  targetRaw: string,
  messages: any[],
  liveProgress: any[],
): DispatchDuplexInfo {
  const target = String(targetRaw || '').trim().replace(/^@/, '');
  const empty: DispatchDuplexInfo = {
    target, childId: 0, status: 'dispatched',
    reportId: 0, reportSummary: '', callbackId: 0, callbackTo: '',
  };
  if (!parentMsgId || !target) return empty;
  const list = Array.isArray(messages) ? messages : [];
  const parent = list.find(m => Number(m.id) === parentMsgId);
  const parentReplyTo = Number(parent?.reply_to || 0);

  // Relay-loop dispatches child tasks with reply_to = parent task id (which is parent.reply_to for a report)
  // or reply_to = parentMsgId directly.
  const child = list.find(m => {
    if (!m || m.kind === 'report' || m.kind === 'progress' || m.kind === 'control') return false;
    const rt = Number(m.reply_to || 0);
    if (rt !== parentMsgId && (!parentReplyTo || rt !== parentReplyTo)) return false;
    if (Number(m.id) === parentMsgId) return false;
    const tos = Array.isArray(m.to) ? m.to.map((x: any) => String(x).replace(/^@/, '')) : [];
    return tos.includes(target);
  });
  if (!child) return empty;

  const childId = Number(child.id);
  const isLive = (Array.isArray(liveProgress) ? liveProgress : []).some(
    lp => Number(lp.task_id) === childId && String(lp.from || '') === target
  );
  const report = [...list].reverse().find(
    m => m && m.kind === 'report' && Number(m.reply_to) === childId && String(m.from || '') === target
  );
  const callback = report
    ? list.find(m => m && m.kind === 'msg' && Number(m.reply_to) === Number(report.id) && String(m.from || '') === target)
    : null;

  let reportSummary = '';
  let reportFailed = false;
  if (report) {
    const raw = String(report.body || '').trim();
    if (raw.startsWith('{')) {
      try {
        const j = JSON.parse(raw);
        if (j.status && j.status !== 'ok') reportFailed = true;
        reportSummary = String(j.narrative || j.chip || '').replace(/\s+/g, ' ').trim();
      } catch {
        reportSummary = raw.replace(/\s+/g, ' ').trim();
      }
    } else {
      reportSummary = raw.replace(/\s+/g, ' ').trim();
    }
    if (reportSummary.length > 160) reportSummary = reportSummary.slice(0, 159) + '…';
  }

  let status: DispatchDuplexInfo['status'] = 'dispatched';
  if (isLive || child.state === 'running') status = 'running';
  else if (reportFailed || child.state === 'failed') status = 'failed';
  else if (report || child.state === 'done') status = 'done';
  else if (child.state === 'queued') status = 'queued';

  const cbTo = callback && Array.isArray(callback.to) && callback.to.length
    ? String(callback.to[0]).replace(/^@/, '')
    : '';

  return {
    target,
    childId,
    status,
    reportId: report ? Number(report.id) : 0,
    reportSummary,
    callbackId: callback ? Number(callback.id) : 0,
    callbackTo: cbTo,
  };
}

/**
 * Internal agent-to-agent routing lines, not operator news.
 *
 * The runner wakes another agent after a delegated subtask settles
 * (`@gw Delegated subtask #22361 finished (report #38288, status=ok) by fd.
 * Continue from report #38288.`), and it reports a wait's lifecycle in the
 * same style. Those bodies are addressed to an agent, restate an id, and ask
 * for work the operator cannot perform; the report they point at is the event
 * that carries the information. Counting them as "new" turns the operator's
 * attention pill, the tab title and the thread headline into a machine log —
 * the defect reported as mailbox #39185.
 */
export function isRoutingLine(m: MsgLike | null | undefined): boolean {
  if (!m) return false;
  const kind = String(m.kind || '');
  // Progress, control and shutdown traffic already lives outside `replies`;
  // treat it as routing so a caller that hands over raw messages stays honest.
  if (kind === 'progress' || kind === 'control' || kind === 'shutdown') return true;
  const body = String((m as any).body || '');
  if (!body) return false;
  return (
    /^(?:@\S+\s+)?Delegated subtask #\d+ finished \(report #\d+, status=[^)]+\)(?: by [\w.@-]+\.?)?/i.test(body) ||
    /\[Coalesced \d+ subtask callbacks? for the same thread\]/i.test(body) ||
    /\[relay-wait (?:armed|settled|renewed|expired|timed out) for #\d+\]/i.test(body)
  );
}

/** Replies that can carry news for the operator (routing and internal noise removed). */
export function newsReplies<T extends { id?: number; from?: string }>(
  replies: readonly T[] | null | undefined,
  isRouting: (m: T) => boolean = (m) => isInternalNoiseMessage(m as any),
): T[] {
  const out: T[] = [];
  for (const r of Array.isArray(replies) ? replies : []) {
    if (!r || Number(r.id || 0) <= 0) continue;
    if (isRouting(r)) continue;
    out.push(r);
  }
  return out;
}

/**
 * Highest reply id the operator should be told about. Read marks and the
 * unread pill both use it, so a routing line can neither open a thread as
 * "new" nor make an already-read thread look unread again.
 */
export function latestNewsId(
  replies: readonly { id?: number; kind?: string; body?: string; from?: string }[] | null | undefined,
): number {
  let max = 0;
  for (const r of newsReplies(replies)) {
    const id = Number(r.id || 0);
    if (id > max) max = id;
  }
  return max;
}

/** Top-N attention items for the L2 bar: unresolved, highest priority first,
 *  newest first inside a priority, hard-capped at `max` (TC-01: <= 3). */
export function selectAttentionItems<T extends { priority?: string; ts?: number; lifecycle?: string }>(
  todos: readonly T[] | null | undefined,
  max = 3,
): T[] {
  const rank = (p?: string) => (p === 'P0' ? 0 : p === 'P1' ? 1 : 2);
  const open = (Array.isArray(todos) ? todos : []).filter(t => t && (t.lifecycle || 'open') !== 'done');
  return [...open]
    .sort((a, b) => (rank(a.priority) - rank(b.priority)) || (Number(b.ts || 0) - Number(a.ts || 0)))
    .slice(0, Math.max(0, max));
}

export interface NavEntry {
  taskId: number;
  msgId?: number;
  label?: string;
}

/**
 * Bounded browser-like navigation history stack for jumping across tasks and
 * messages (supports going back to previously read items even after they are
 * marked read and removed from the unread queue).
 */
export class NavHistory {
  private stack: NavEntry[] = [];
  private cursor = -1;
  private readonly max: number;

  constructor(max = 50) {
    this.max = Math.max(2, max);
  }

  push(entry: NavEntry): void {
    const taskId = Number(entry && entry.taskId) || 0;
    if (!taskId) return;
    const normalized: NavEntry = {
      taskId,
      ...(entry.msgId ? { msgId: Number(entry.msgId) } : {}),
      ...(entry.label ? { label: String(entry.label) } : {}),
    };
    const cur = this.current();
    if (cur && cur.taskId === taskId) {
      this.stack[this.cursor] = { ...cur, ...normalized };
      return;
    }
    if (this.cursor < this.stack.length - 1) {
      this.stack.splice(this.cursor + 1);
    }
    this.stack.push(normalized);
    if (this.stack.length > this.max) {
      this.stack.splice(0, this.stack.length - this.max);
    }
    this.cursor = this.stack.length - 1;
  }

  current(): NavEntry | null {
    return this.cursor >= 0 && this.cursor < this.stack.length ? this.stack[this.cursor] : null;
  }

  peekBack(): NavEntry | null {
    return this.cursor > 0 ? this.stack[this.cursor - 1] : null;
  }

  peekForward(): NavEntry | null {
    return this.cursor >= 0 && this.cursor < this.stack.length - 1 ? this.stack[this.cursor + 1] : null;
  }

  canBack(): boolean {
    return this.cursor > 0;
  }

  canForward(): boolean {
    return this.cursor >= 0 && this.cursor < this.stack.length - 1;
  }

  back(): NavEntry | null {
    if (!this.canBack()) return null;
    this.cursor -= 1;
    return this.stack[this.cursor];
  }

  forward(): NavEntry | null {
    if (!this.canForward()) return null;
    this.cursor += 1;
    return this.stack[this.cursor];
  }

  size(): number {
    return this.stack.length;
  }
}

/**
 * Internal automated chatter that crowds out real completions when reading the
 * operator feed: scheduler tasks, L1 fast reviews, todo-confirmation reviews,
 * empty review packets, and internal routing callbacks.
 */
export function isInternalNoiseMessage(m: MsgLike | null | undefined): boolean {
  if (!m) return false;
  if (isRoutingLine(m)) return true;
  const kind = String(m.kind || '');
  const body = String((m as any).body || '');
  if (!body) return false;
  const head = body.trim().slice(0, 768);
  if (kind === 'task' && body.includes('[relay-todo-scheduler')) return true;
  if (kind === 'review') {
    if (/\[todo-confirmation review\]/i.test(body) || /\bL1 (?:fast )?review\b/i.test(head)) return true;
    if (/^Review packet for report #\d+/i.test(head)) return true;
  }
  if (kind === 'report') {
    // L1 fast reviews and todo-confirmation reviews arrive as `kind=report`
    // in several shapes: JSON narrative headings, relay-notes blocks, and
    // plain review summaries. None of them is operator news; the review's
    // executor is the consumer.
    if (/"narrative"\s*:\s*"(?:\\n|\s)*(?:```relay-notes\\n)?(?:##?\s*)?(?:L1 (?:fast )?review\b|Review of report #\d+|reviewer:\s*@)/i.test(head)) return true;
    if (/^(?:```relay-notes\s*)?(?:##?\s*)?(?:L1 (?:fast )?review\b|Review of report #\d+|reviewer:\s*@)/i.test(head)) return true;
    if (/todo-confirmation review/i.test(head)) return true;
    if (/Review packet for report #\d+[^\n]*contains no reviewable change/i.test(body)) return true;
  }
  return false;
}

/**
 * Signal-first thread filter: hides threads that are purely automated noise
 * (e.g. orphan `[relay-todo-scheduler]` or L1 review threads with no real
 * operator-facing completion) while preserving strict thread order.
 */
export function filterSignalThreads<T extends { root: any; replies?: any[] }>(
  threads: readonly T[],
  signalOnly: boolean,
): { visible: T[]; hiddenCount: number } {
  if (!signalOnly) return { visible: [...threads], hiddenCount: 0 };
  const visible: T[] = [];
  let hiddenCount = 0;
  for (const th of threads) {
    if (!th || !th.root) continue;
    if (isInternalNoiseMessage(th.root)) {
      hiddenCount++;
      continue;
    }
    visible.push(th);
  }
  return { visible, hiddenCount };
}

/**
 * Header pill label for the Signal display filter: show how many noise
 * threads the filter is actually hiding so the toggle's value is observable
 * instead of a bare "Signal" word.
 */
export function signalToggleLabel(signalOnly: boolean, hiddenCount: number): string {
  const n = Number(hiddenCount) || 0;
  return signalOnly && n > 0 ? `Signal · ${n}` : 'Signal';
}

export interface BoardSubtaskSummary {
  id: number;
  agent: string;
  status: 'running' | 'done' | 'failed' | 'queued';
  title: string;
}

export interface BoardCardSummary {
  subtasks: BoardSubtaskSummary[];
  doneCount: number;
  totalSubtasks: number;
  latestVerdict: string;
  hasBlocker: boolean;
}

/**
 * Build an Agently-style task relationship & verdict summary for a root thread
 * card on the Task Control Board: child subtasks (with live/done/failed/queued
 * state) plus a clean 1-line latest verdict or blocker.
 */
export function summarizeTaskBoardCard(
  th: { root: any; replies?: any[]; progressByTarget?: Map<number, Map<string, any>> },
  liveProgress: readonly any[] = [],
): BoardCardSummary {
  const replies = Array.isArray(th?.replies) ? th.replies : [];
  const liveIds = new Set<number>();
  for (const lp of Array.isArray(liveProgress) ? liveProgress : []) {
    const tid = Number(lp?.task_id || 0);
    if (tid > 0) liveIds.add(tid);
  }
  if (th?.progressByTarget) {
    for (const [tid, m] of th.progressByTarget.entries()) {
      if (m && m.size > 0) liveIds.add(Number(tid));
    }
  }

  const reportsByReply = new Map<number, any[]>();
  for (const r of replies) {
    if (!r || r.kind !== 'report') continue;
    const pid = Number(r.reply_to || 0);
    if (!reportsByReply.has(pid)) reportsByReply.set(pid, []);
    reportsByReply.get(pid)!.push(r);
  }

  const subtasks: BoardSubtaskSummary[] = [];
  for (const r of replies) {
    if (!r || r.kind !== 'task' || isInternalNoiseMessage(r)) continue;
    const id = Number(r.id || 0);
    if (!id) continue;
    const toList = Array.isArray(r.to) ? r.to : [];
    const agent = String(
      (toList.find((t: string) => String(t).startsWith('@')) || r.owner || r.from || '').replace(/^@/, ''),
    );
    const reps = reportsByReply.get(id) || [];
    const lastRep = reps.length ? reps[reps.length - 1] : null;
    let status: BoardSubtaskSummary['status'] = 'queued';
    if (liveIds.has(id) || r.state === 'running') {
      status = 'running';
    } else if (lastRep) {
      const raw = String(lastRep.body || '');
      const failed = /"status"\s*:\s*"(?:error|timeout|stopped)"/i.test(raw);
      status = failed ? 'failed' : 'done';
    } else if (r.state === 'done') {
      status = 'done';
    } else if (r.state === 'failed') {
      status = 'failed';
    }
    const rawBody = String(r.body || '').replace(/^@\S+\s*/, '').replace(/\s+/g, ' ').trim();
    subtasks.push({
      id,
      agent: agent || 'agent',
      status,
      title: rawBody.length > 64 ? rawBody.slice(0, 63) + '…' : rawBody,
    });
  }

  const doneCount = subtasks.filter(s => s.status === 'done').length;

  // Extract latest non-noise completion verdict
  let latestVerdict = '';
  let hasBlocker = false;
  const signalReports = replies
    .filter(r => r && r.kind === 'report' && !isInternalNoiseMessage(r))
    .sort((a, b) => Number(a.id || 0) - Number(b.id || 0));
  const latestRep = signalReports.length ? signalReports[signalReports.length - 1] : null;
  if (latestRep) {
    const raw = String(latestRep.body || '').trim();
    let nar = raw;
    let statusStr = 'ok';
    if (raw.startsWith('{')) {
      try {
        const j = JSON.parse(raw);
        statusStr = String(j.status || 'ok');
        nar = String(j.narrative || j.chip || '');
      } catch {
        const m = /"narrative"\s*:\s*"([^"]{1,240})/.exec(raw);
        if (m) nar = m[1].replace(/\\n/g, ' ');
      }
    }
    if (statusStr !== 'ok' || /阻塞|blocker|403|failed|timeout/i.test(nar.slice(0, 200))) {
      hasBlocker = true;
    }
    const firstLine = nar
      .replace(/```[\s\S]*?```/g, ' ')
      .replace(/\*\*/g, '')
      .split('\n')
      .map(s => s.trim())
      .find(s => s.length > 2 && !s.startsWith('#')) || '';
    latestVerdict = firstLine.length > 120 ? firstLine.slice(0, 119) + '…' : firstLine;
  }

  return {
    subtasks,
    doneCount,
    totalSubtasks: subtasks.length,
    latestVerdict,
    hasBlocker,
  };
}

export interface AgentWorkingSlot {
  taskId: number;
  stopId: number;
  agent: string;
}

/**
 * Single-source-of-truth working slot resolver for the FE Agents drawer and
 * Live Band.
 *
 * Rules:
 * 1. Authoritative Raft state (`m.state === 'running'`) with `m.owner` (or
 *    legacy `m.claimed_by`) always occupies a working slot for its owner.
 * 2. Ephemeral `live_progress` entries only overlay tasks that are NOT known
 *    to be non-running (`queued`/`done`/`failed`) and whose owner matches
 *    `lp.from`, eliminating ghost busy slots after restarts, releases, or
 *    task completions.
 */
export function computeAgentWorkingSlots(
  messages: readonly any[],
  liveProgress: readonly any[],
  closedAgents: ReadonlySet<string> = new Set(),
  nowMs: number = Date.now(),
): Map<string, AgentWorkingSlot[]> {
  const byId = new Map<number, any>();
  for (const m of Array.isArray(messages) ? messages : []) {
    if (m && Number(m.id) > 0) byId.set(Number(m.id), m);
  }
  const rootOf = (m: any) => {
    let c = m;
    let g = 0;
    while (c && c.reply_to && byId.has(Number(c.reply_to)) && g++ < 16) {
      c = byId.get(Number(c.reply_to));
    }
    return c;
  };

  const out = new Map<string, AgentWorkingSlot[]>();
  const seen = new Set<string>();
  const add = (agent: string, stopId: number, taskId: number) => {
    if (!agent || !stopId || closedAgents.has(agent)) return;
    const key = `${agent}:${stopId}`;
    if (seen.has(key)) return;
    seen.add(key);
    const arr = out.get(agent) || [];
    arr.push({ taskId, stopId, agent });
    out.set(agent, arr);
  };

  // 1. Authoritative Raft running tasks first (using `m.owner`, not just `claimed_by`).
  //    An expired lease (`lease_until_ms < nowMs`) means the worker died and
  //    mailbox.c treats the task as claimable/queued — do not hold a ghost slot.
  const isLeaseExpired = (m: any) => Number(m?.lease_until_ms || 0) > 0 && Number(m.lease_until_ms) < nowMs;
  for (const m of Array.isArray(messages) ? messages : []) {
    if (!m || m.state !== 'running') continue;
    if (isLeaseExpired(m)) continue;
    const stopId = Number(m.id || 0);
    if (!stopId) continue;
    const agent = String(m.owner || m.claimed_by || subjectOf(m).name || m.from || '').replace(/^@/, '').trim();
    const r = rootOf(m);
    add(agent, stopId, Number(r?.id || stopId));
  }

  // 2. Overlay fresh `live_progress` ONLY when Raft does not mark the task non-running,
  //    lease-expired, or owned by a different agent.
  for (const lp of Array.isArray(liveProgress) ? liveProgress : []) {
    if (!lp) continue;
    const agent = String(lp.from || '').replace(/^@/, '').trim();
    const stopId = Number(lp.task_id || 0);
    if (!agent || !stopId || closedAgents.has(agent)) continue;
    if (lp.ts && nowMs - Number(lp.ts) > 180_000) continue;
    const msg = byId.get(stopId);
    if (msg) {
      if (msg.state && msg.state !== 'running') continue;
      if (isLeaseExpired(msg)) continue;
      const owner = String(msg.owner || msg.claimed_by || '').replace(/^@/, '').trim();
      if (owner && owner !== agent) continue;
    }
    const r = msg ? rootOf(msg) : null;
    add(agent, stopId, Number(r?.id || stopId));
  }

  for (const arr of out.values()) {
    arr.sort((a, b) => a.stopId - b.stopId);
  }
  return out;
}
