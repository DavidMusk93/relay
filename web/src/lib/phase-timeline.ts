import { esc } from './text.js';

/* ---------- distributed phase wall-time timeline (relay-phases) ---------- */

export type PhaseEntry = {
  id: string;
  start_s: number;
  end_s: number;
  wall_s: number;
  exit: number;
  parent: string | null;
};

export type PhaseTimelineData = {
  title: string;
  run: string;
  outer_wall_s: number;
  phases: PhaseEntry[];
};

export type PhaseNode = PhaseEntry & {
  lane: number;
  nested: boolean;
  rootId: string;
  isError: boolean;
  zero: boolean;
  order: number;
};

export type PhaseLayout = {
  data: PhaseTimelineData;
  outerWall: number;
  active: number;
  unionSpan: number;
  overlap: number;
  lanes: number;
  topPhases: PhaseNode[];
  nestedPhases: PhaseNode[];
  childrenByParent: Map<string, PhaseNode[]>;
};

const round1 = (v: number): number => Math.round(v * 10) / 10;

export function fmtPhaseSec(v: number): string {
  const n = Number(v);
  if (!Number.isFinite(n)) return '0';
  const r = round1(n);
  return Object.is(r, -0) ? '0' : String(r);
}

function numField(v: unknown, fallback = 0): number {
  const n = typeof v === 'number' ? v : (typeof v === 'string' && v.trim() !== '' ? Number(v) : NaN);
  return Number.isFinite(n) ? n : fallback;
}

/** Parse a fenced `relay-phases` JSON payload. Returns null on invalid JSON or shape. */
export function parsePhaseTimeline(raw: unknown): PhaseTimelineData | null {
  let value: any;
  try {
    value = JSON.parse(String(raw ?? '').trim());
  } catch {
    return null;
  }
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
  if (!Array.isArray(value.phases)) return null;
  const phases: PhaseEntry[] = [];
  for (const item of value.phases) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
    const id = typeof item.id === 'string' ? item.id.trim() : '';
    if (!id) continue;
    const start = numField(item.start_s, NaN);
    const endRaw = numField(item.end_s, NaN);
    if (!Number.isFinite(start) || !Number.isFinite(endRaw)) continue;
    const end = Math.max(start, endRaw);
    const wallRaw = numField(item.wall_s, NaN);
    const wall = Number.isFinite(wallRaw) ? Math.max(0, wallRaw) : Math.max(0, end - start);
    const exit = Math.trunc(numField(item.exit, 0));
    const parentRaw = typeof item.parent === 'string' ? item.parent.trim() : '';
    phases.push({
      id,
      start_s: start,
      end_s: end,
      wall_s: wall,
      exit,
      parent: parentRaw || null,
    });
  }
  if (!phases.length) return null;
  const maxEnd = Math.max(...phases.map(p => p.end_s));
  const outerRaw = numField(value.outer_wall_s, NaN);
  const outer = Number.isFinite(outerRaw) && outerRaw > 0 ? outerRaw : (maxEnd > 0 ? maxEnd : 1);
  const title = typeof value.title === 'string' && value.title.trim() ? value.title.trim() : 'Phase timeline';
  const run = typeof value.run === 'string' ? value.run.trim() : '';
  return { title, run, outer_wall_s: outer, phases };
}

/**
 * Compute the distributed phase layout:
 * - top-level phases (parent null / dangling) get overlap lanes sorted by start_s
 * - nested children inherit their root lane and group under their direct parent
 * - active = sum(top-level wall_s); union span = merged top-level interval length
 * - overlap = active - union span; lanes = max concurrency
 */
export function computePhaseLayout(data: PhaseTimelineData): PhaseLayout {
  const byId = new Map<string, PhaseEntry>();
  const orderOf = new Map<string, number>();
  data.phases.forEach((p, i) => {
    if (!byId.has(p.id)) byId.set(p.id, p);
    if (!orderOf.has(p.id)) orderOf.set(p.id, i);
  });

  const nestedFlag = new Map<string, boolean>();
  for (const p of data.phases) {
    let nested = false;
    if (p.parent && p.parent !== p.id && byId.has(p.parent)) {
      const seen = new Set<string>([p.id]);
      let cur: string | null = p.parent;
      while (cur) {
        if (seen.has(cur)) { nested = false; break; }
        seen.add(cur);
        const par = byId.get(cur);
        if (!par) { nested = true; break; }
        if (!par.parent || par.parent === par.id || !byId.has(par.parent)) { nested = true; break; }
        cur = par.parent;
      }
    }
    if (!nestedFlag.has(p.id)) nestedFlag.set(p.id, nested);
  }

  const nodeOf = (p: PhaseEntry, lane: number, nested: boolean, rootId: string): PhaseNode => ({
    ...p,
    lane,
    nested,
    rootId,
    isError: p.exit !== 0,
    zero: p.wall_s <= 0,
    order: orderOf.get(p.id) ?? 0,
  });

  const topRaw = data.phases.filter(p => !nestedFlag.get(p.id));
  topRaw.sort((a, b) =>
    (a.start_s - b.start_s) || (a.end_s - b.end_s) || ((orderOf.get(a.id) ?? 0) - (orderOf.get(b.id) ?? 0))
  );
  const laneEnds: number[] = [];
  const topPhases: PhaseNode[] = [];
  for (const p of topRaw) {
    let lane = -1;
    for (let l = 0; l < laneEnds.length; l++) {
      if (p.start_s >= laneEnds[l]) { lane = l; break; }
    }
    if (lane < 0) {
      lane = laneEnds.length;
      laneEnds.push(p.end_s);
    } else {
      laneEnds[lane] = Math.max(laneEnds[lane], p.end_s);
    }
    topPhases.push(nodeOf(p, lane, false, p.id));
  }
  const topById = new Map(topPhases.map(n => [n.id, n]));

  const rootOf = (p: PhaseEntry): PhaseEntry => {
    let cur = p;
    const seen = new Set<string>();
    while (cur.parent && cur.parent !== cur.id && byId.has(cur.parent) && !seen.has(cur.id)) {
      seen.add(cur.id);
      const par = byId.get(cur.parent)!;
      if (!nestedFlag.get(par.id)) return par;
      cur = par;
    }
    return cur;
  };
  const rootOrder = new Map<string, number>();
  topPhases.forEach((n, i) => rootOrder.set(n.id, i));

  const nestedRaw = data.phases.filter(p => nestedFlag.get(p.id));
  nestedRaw.sort((a, b) => {
    const ra = rootOf(a);
    const rb = rootOf(b);
    return ((rootOrder.get(ra.id) ?? 0) - (rootOrder.get(rb.id) ?? 0))
      || (a.start_s - b.start_s)
      || ((orderOf.get(a.id) ?? 0) - (orderOf.get(b.id) ?? 0));
  });
  const nestedPhases: PhaseNode[] = [];
  const childrenByParent = new Map<string, PhaseNode[]>();
  for (const p of nestedRaw) {
    const root = rootOf(p);
    const rootNode = topById.get(root.id);
    const lane = rootNode ? rootNode.lane : 0;
    const node = nodeOf(p, lane, true, root.id);
    nestedPhases.push(node);
    const parentId = p.parent || '';
    const list = childrenByParent.get(parentId) || [];
    list.push(node);
    childrenByParent.set(parentId, list);
  }

  const rawActive = topPhases.reduce((n, p) => n + p.wall_s, 0);
  const intervals = topPhases
    .filter(p => p.end_s > p.start_s)
    .map(p => [p.start_s, p.end_s] as [number, number])
    .sort((a, b) => (a[0] - b[0]) || (a[1] - b[1]));
  let rawUnion = 0;
  let curStart = NaN;
  let curEnd = NaN;
  for (const [s, e] of intervals) {
    if (!Number.isFinite(curStart)) { curStart = s; curEnd = e; continue; }
    if (s <= curEnd) {
      if (e > curEnd) curEnd = e;
    } else {
      rawUnion += curEnd - curStart;
      curStart = s;
      curEnd = e;
    }
  }
  if (Number.isFinite(curStart)) rawUnion += curEnd - curStart;

  const active = round1(rawActive);
  const unionSpan = round1(rawUnion);
  const overlap = round1(Math.max(0, rawActive - rawUnion));
  const outerWall = data.outer_wall_s > 0 ? data.outer_wall_s : 1;
  return {
    data,
    outerWall,
    active,
    unionSpan,
    overlap,
    lanes: laneEnds.length,
    topPhases,
    nestedPhases,
    childrenByParent,
  };
}

function pctNum(v: number): string {
  return String(Math.round(v * 100) / 100);
}

function laneNote(lane: number, lanes: number): string {
  return `Concurrent execution lane ${lane + 1} of ${lanes}: phases in the same lane run one after another; phases in different lanes overlap in wall time.`;
}

function phaseTipJson(n: PhaseNode, lanes: number, startTxt: string, endTxt: string, wallTxt: string): string {
  return JSON.stringify({
    k: 'phase',
    id: n.id,
    span: `${startTxt}s → ${endTxt}s`,
    wall: `${wallTxt}s`,
    exit: String(n.exit),
    lane: `L${n.lane + 1} (lane ${n.lane + 1} of ${lanes})`,
    parent: n.parent || 'none',
    note: n.nested
      ? `Nested child phase inside ${n.parent || 'parent'}; inherits lane L${n.lane + 1}.`
      : `Top-level phase in lane L${n.lane + 1}.`,
  });
}

function phaseBarHtml(n: PhaseNode, outerWall: number, lanes: number, isChild: boolean): string {
  const outer = outerWall > 0 ? outerWall : 1;
  const start = Math.max(0, Math.min(outer, n.start_s));
  const end = Math.max(start, Math.min(outer, n.end_s));
  const left = (start / outer) * 100;
  const width = ((end - start) / outer) * 100;
  const startTxt = fmtPhaseSec(n.start_s);
  const endTxt = fmtPhaseSec(n.end_s);
  const wallTxt = fmtPhaseSec(n.wall_s);
  const parentTxt = n.parent || 'none';
  const tooltip = `[${startTxt}->${endTxt}] · ${wallTxt}s · exit ${n.exit} · lane ${n.lane + 1} · parent ${parentTxt}`;
  const exitTxt = n.isError ? ` · exit ${n.exit}` : '';
  const barText = `${n.id} · ${wallTxt}s${exitTxt}`;
  const cls = ['pt-bar', isChild ? 'pt-child' : '', n.isError ? 'pt-err' : '', n.zero ? 'pt-zero' : '']
    .filter(Boolean).join(' ');
  const tip = phaseTipJson(n, lanes, startTxt, endTxt, wallTxt);
  return `<span class="${cls}" style="left:${pctNum(left)}%;width:${pctNum(width)}%"` +
    ` data-phase-id="${esc(n.id)}" data-phase-lane="${n.lane}" data-phase-start="${startTxt}"` +
    ` data-phase-end="${endTxt}" data-phase-wall="${wallTxt}" data-phase-parent="${esc(n.parent ?? '')}"` +
    ` data-phase-exit="${n.exit}" tabindex="0" role="img"` +
    ` data-pt-tip="${esc(tip)}" aria-label="${esc(barText + ' · ' + tooltip)}">` +
    `<span class="pt-bar-txt">${esc(barText)}</span></span>`;
}

/** Render a `relay-phases` JSON block as a distributed phase timeline card. */
export function renderPhaseTimeline(raw: unknown): string | null {
  const data = parsePhaseTimeline(raw);
  if (!data) return null;
  const layout = computePhaseLayout(data);
  const { outerWall, lanes, active, overlap, topPhases, nestedPhases } = layout;
  const outerTxt = fmtPhaseSec(outerWall);
  const laneWord = lanes === 1 ? 'lane' : 'lanes';
  const meta = `outer ${outerTxt}s · ${lanes} ${laneWord} · active ${fmtPhaseSec(active)}s · overlap ${fmtPhaseSec(overlap)}s`;
  const metaTitle = 'outer = job wall time · active = sum of top-level phase wall time · overlap = active − merged top-level phase span';
  const laneIds = Array.from({ length: Math.max(1, lanes) }, (_, i) => i);
  const laneRows = laneIds.map(lane => {
    const bars = topPhases.filter(n => n.lane === lane).map(n => phaseBarHtml(n, outerWall, lanes, false)).join('');
    const laneTip = JSON.stringify({ k: 'lane', id: `L${lane + 1}`, note: laneNote(lane, lanes) });
    const laneAria = `L${lane + 1} · lane ${lane + 1} of ${lanes} · concurrent execution lane`;
    return `<div class="pt-lane" data-lane="${lane}"><span class="pt-lane-lbl" tabindex="0"` +
      ` data-pt-tip="${esc(laneTip)}" aria-label="${esc(laneAria)}">L${lane + 1}</span>` +
      `<div class="pt-track">${bars}</div></div>`;
  }).join('');
  const childRows = nestedPhases.map(n => {
    const wallTxt = fmtPhaseSec(n.wall_s);
    const exitTxt = n.isError ? ` · exit ${n.exit}` : '';
    const labelText = `↳ ${n.id} · ${wallTxt}s${exitTxt}`;
    const tip = phaseTipJson(n, lanes, fmtPhaseSec(n.start_s), fmtPhaseSec(n.end_s), wallTxt);
    return `<div class="pt-lane pt-child-row" data-child-parent="${esc(n.parent ?? '')}">` +
      `<span class="pt-lane-lbl pt-child-lbl" tabindex="0" data-pt-tip="${esc(tip)}"` +
      ` aria-label="${esc(labelText)}">${esc(labelText)}</span>` +
      `<div class="pt-track">${phaseBarHtml(n, outerWall, lanes, true)}</div></div>`;
  }).join('');
  const runLine = data.run ? `<div class="pt-run">run ${esc(data.run)}</div>` : '';
  const legend = lanes > 1
    ? `L1–L${lanes} = concurrent execution lanes · same lane runs serially · different lanes overlap in wall time`
    : `L1 = single serial lane · no overlapping top-level phases`;
  const legendHtml = `<div class="pt-legend" data-pt-legend="1">${esc(legend)}${nestedPhases.length ? ' · ↳ = nested child phase' : ''}</div>`;
  return `<section class="phase-timeline" data-phase-timeline="1" data-phase-lanes="${lanes}"` +
    ` data-phase-outer-wall="${outerTxt}" data-phase-active="${fmtPhaseSec(active)}"` +
    ` data-phase-overlap="${fmtPhaseSec(overlap)}" aria-label="Phase timeline">` +
    `<div class="pt-head"><span class="pt-title">${esc(data.title)}</span><span class="pt-meta" title="${esc(metaTitle)}">${esc(meta)}</span></div>` +
    legendHtml +
    runLine +
    `<div class="pt-axis"><span>0s</span><span>${fmtPhaseSec(outerWall / 2)}s</span><span>${outerTxt}s</span></div>` +
    `<div class="pt-lanes">${laneRows}</div>` +
    (childRows ? `<div class="pt-children">${childRows}</div>` : '') +
    `</section>`;
}
