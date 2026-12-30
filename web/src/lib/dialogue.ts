// Multi-level conversation tree & emergent agent relationship graph.
// Upgrades Relay's flat 2-level reply list into a true N-level dialogue flow
// and dynamically infers directed agent dependencies and emergent roles from
// observed interaction history (mirrors `web/spec/agent_dialogue.ts` and
// `scripts/relay-context.mjs`).

export type DialogueMove =
  | 'propose'
  | 'build_on'
  | 'challenge'
  | 'question'
  | 'spark'
  | 'synthesize'
  | 'handoff'
  | 'report';

export interface DiscussMeta {
  isDialogue: boolean;
  topic: string;
  move: DialogueMove;
  turn: number;
  maxTurns: number;
}

export interface ConversationNode<T = any> {
  msg: T;
  depth: number;       // 1..4 clamped visual nesting depth
  rawDepth: number;    // exact tree depth from root
  parentId: number;
  parentFrom: string;
  childCount: number;
  meta: DiscussMeta;
}

export interface AgentEdge {
  from: string;
  to: string;
  dialogueCount: number;
  delegationCount: number;
  reviewCount: number;
  weight: number;
}

export interface AgentRoleSummary {
  agent: string;
  inDegree: number;
  outDegree: number;
  dialogueRatio: number;
  reciprocity: number;
  inferredRole: string;
  topPeers: string[];
}

export interface EmergentAgentGraph {
  edges: AgentEdge[];
  roles: AgentRoleSummary[];
}

const HUMAN_OR_SYSTEM = new Set(['lead', 'ops', 'system', 'ctl', '']);

function cleanAgent(a: unknown): string {
  return String(a || '').trim().replace(/^@/, '').toLowerCase();
}

export function parseDiscussMeta(body: unknown, kind?: unknown): DiscussMeta {
  const s = String(body || '');
  const k = String(kind || 'msg');
  const m = /\[relay-discuss\s+([^\]]+)\]/i.exec(s);
  if (m) {
    const attrs = m[1];
    const topicM = /topic=([^\s\]]+)/i.exec(attrs);
    const moveM = /move=([a-z_]+)/i.exec(attrs);
    const turnM = /turn=(\d+)(?:\/(\d+))?/i.exec(attrs);
    const mvRaw = moveM ? moveM[1].toLowerCase() : 'propose';
    const validMoves: DialogueMove[] = ['propose', 'build_on', 'challenge', 'question', 'spark', 'synthesize', 'handoff', 'report'];
    const move = (validMoves.includes(mvRaw as DialogueMove) ? mvRaw : 'propose') as DialogueMove;
    return {
      isDialogue: true,
      topic: topicM ? topicM[1].replace(/[_-]+/g, ' ') : '',
      move,
      turn: turnM ? Number(turnM[1]) : 1,
      maxTurns: turnM && turnM[2] ? Number(turnM[2]) : 6,
    };
  }
  if (k === 'review') return { isDialogue: false, topic: '', move: 'challenge', turn: 0, maxTurns: 0 };
  if (k === 'report') return { isDialogue: false, topic: '', move: 'report', turn: 0, maxTurns: 0 };
  if (k === 'msg') {
    if (/delegated subtask #\d+ finished|\[relay-wait settled\b/i.test(s)) {
      return { isDialogue: false, topic: '', move: 'handoff', turn: 0, maxTurns: 0 };
    }
    const low = s.toLowerCase();
    if (/\?$|？|\b(?:how|why|what if)\b|是否|为什么/.test(low)) {
      return { isDialogue: true, topic: '', move: 'question', turn: 0, maxTurns: 0 };
    }
    return { isDialogue: true, topic: '', move: 'build_on', turn: 0, maxTurns: 0 };
  }
  return { isDialogue: false, topic: '', move: 'handoff', turn: 0, maxTurns: 0 };
}

/**
 * Reconstruct a true N-level conversation tree from flat thread replies using
 * `reply_to` pointers. Returns replies in DFS pre-order (siblings sorted by
 * ascending `id`), with visual depth clamped to `1..4` so deep threads remain
 * readable on narrow viewports.
 */
export function buildConversationTree<T extends { id: number; reply_to?: number; from?: string; kind?: string; body?: string }>(
  root: T,
  replies: readonly T[],
  maxVisualDepth = 4,
): ConversationNode<T>[] {
  const list = (replies || []).filter(m => m && Number(m.id) > 0);
  if (!list.length) return [];

  const rootId = Number(root?.id || 0);
  const byId = new Map<number, T>();
  if (rootId > 0) byId.set(rootId, root);
  for (const m of list) byId.set(Number(m.id), m);

  const childrenOf = new Map<number, T[]>();
  const pushChild = (pid: number, m: T) => {
    let arr = childrenOf.get(pid);
    if (!arr) { arr = []; childrenOf.set(pid, arr); }
    arr.push(m);
  };

  for (const m of list) {
    const mid = Number(m.id);
    const rawParent = Number(m.reply_to || 0);
    const parentId = (rawParent > 0 && rawParent !== mid && byId.has(rawParent)) ? rawParent : rootId;
    pushChild(parentId, m);
  }

  for (const arr of childrenOf.values()) {
    arr.sort((a, b) => Number(a.id) - Number(b.id));
  }

  const out: ConversationNode<T>[] = [];
  const visited = new Set<number>();

  const walk = (pid: number, rawDepth: number) => {
    const kids = childrenOf.get(pid) || [];
    const parentMsg = byId.get(pid);
    const parentFrom = parentMsg ? String(parentMsg.from || '') : '';
    for (const m of kids) {
      const mid = Number(m.id);
      if (visited.has(mid)) continue;
      visited.add(mid);
      const grandKids = childrenOf.get(mid) || [];
      out.push({
        msg: m,
        depth: Math.min(maxVisualDepth, Math.max(1, rawDepth)),
        rawDepth,
        parentId: pid,
        parentFrom,
        childCount: grandKids.length,
        meta: parseDiscussMeta(m.body, m.kind),
      });
      walk(mid, rawDepth + 1);
    }
  };

  walk(rootId, 1);
  // Safety net: append any disconnected cycle/orphan so no reply is ever dropped.
  for (const m of list) {
    const mid = Number(m.id);
    if (!visited.has(mid)) {
      visited.add(mid);
      out.push({
        msg: m,
        depth: 1,
        rawDepth: 1,
        parentId: rootId,
        parentFrom: String(root?.from || ''),
        childCount: 0,
        meta: parseDiscussMeta(m.body, m.kind),
      });
    }
  }
  return out;
}

/**
 * Dynamically infer directed agent dependencies and emergent roles from
 * observed message history (dialogues, task delegations, reviews, and replies).
 */
export function inferAgentGraph(messages: readonly any[]): EmergentAgentGraph {
  const list = Array.isArray(messages) ? messages : [];
  const byId = new Map<number, any>();
  for (const m of list) if (m && Number(m.id) > 0) byId.set(Number(m.id), m);

  const edgeMap = new Map<string, AgentEdge>();
  const agents = new Set<string>();

  const bump = (from: string, to: string, kind: string, move: DialogueMove) => {
    if (!from || !to || from === to) return;
    if (HUMAN_OR_SYSTEM.has(from) || HUMAN_OR_SYSTEM.has(to)) return;
    if (from.startsWith('#') || to.startsWith('#')) return;
    agents.add(from);
    agents.add(to);
    const key = `${from}->${to}`;
    const e = edgeMap.get(key) || {
      from, to, dialogueCount: 0, delegationCount: 0, reviewCount: 0, weight: 0,
    };
    if (kind === 'review') e.reviewCount++;
    else if (kind === 'task' || move === 'handoff') e.delegationCount++;
    else e.dialogueCount++;
    e.weight = e.dialogueCount * 3 + e.reviewCount * 2 + e.delegationCount * 2;
    edgeMap.set(key, e);
  };

  for (const m of list) {
    if (!m || m.kind === 'progress' || m.kind === 'control') continue;
    const from = cleanAgent(m.from);
    const kind = String(m.kind || 'msg');
    const meta = parseDiscussMeta(m.body, kind);
    const targets = (Array.isArray(m.to) ? m.to : []).map(cleanAgent).filter(t => t && !t.startsWith('#'));
    for (const to of targets) bump(from, to, kind, meta.move);
    const replyTo = Number(m.reply_to || 0);
    if (replyTo > 0 && byId.has(replyTo)) {
      const pFrom = cleanAgent(byId.get(replyTo)?.from);
      if (pFrom && pFrom !== from && !targets.includes(pFrom)) {
        bump(from, pFrom, kind, meta.move);
      }
    }
  }

  const edges = [...edgeMap.values()].sort((a, b) => b.weight - a.weight || a.from.localeCompare(b.from));
  const roles: AgentRoleSummary[] = [];

  for (const ag of agents) {
    const outE = edges.filter(e => e.from === ag);
    const inE = edges.filter(e => e.to === ag);
    const totalOut = outE.reduce((s, e) => s + e.dialogueCount + e.delegationCount + e.reviewCount, 0);
    const dlgOut = outE.reduce((s, e) => s + e.dialogueCount, 0);
    const revOut = outE.reduce((s, e) => s + e.reviewCount, 0);
    const peers = new Set([...outE.map(e => e.to), ...inE.map(e => e.from)]);
    const mutual = [...peers].filter(p => edgeMap.has(`${ag}->${p}`) && edgeMap.has(`${p}->${ag}`)).length;
    const reciprocity = peers.size ? Number((mutual / peers.size).toFixed(2)) : 0;
    const dialogueRatio = totalOut ? Number((dlgOut / totalOut).toFixed(2)) : 0;

    let inferredRole = 'collaborator';
    if (outE.length >= 3 && inE.length >= 2) inferredRole = 'hub / synthesizer';
    else if (revOut > 0 && revOut >= dlgOut) inferredRole = 'challenger / reviewer';
    else if (dialogueRatio >= 0.5 && outE.length >= 1) inferredRole = 'catalyst / dialogue';
    else if (inE.length > outE.length) inferredRole = 'specialist / responder';
    else if (outE.length > inE.length) inferredRole = 'orchestrator / initiator';

    const peerW = new Map<string, number>();
    for (const e of outE) peerW.set(e.to, (peerW.get(e.to) || 0) + e.weight);
    for (const e of inE) peerW.set(e.from, (peerW.get(e.from) || 0) + e.weight);
    const topPeers = [...peerW.entries()].sort((a, b) => b[1] - a[1]).slice(0, 3).map(([p]) => p);

    roles.push({
      agent: ag,
      inDegree: inE.length,
      outDegree: outE.length,
      dialogueRatio,
      reciprocity,
      inferredRole,
      topPeers,
    });
  }

  roles.sort((a, b) => (b.inDegree + b.outDegree) - (a.inDegree + a.outDegree) || a.agent.localeCompare(b.agent));
  return { edges, roles };
}
