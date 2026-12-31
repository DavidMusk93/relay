import { esc } from './text.js';

  /* ---------- trace parsing ---------- */
  export function parseProgress(body) {
    const rows = String(body || '').split('\n');
    const head = rows[0] || '';
    const now = head.match(/^#(\d+)\s*·\s*(\d+)s\s*(?:·\s*(.*))?$/);
    const old = head.match(/^#(\d+)\s*\((\d+)s\)\s*[—-]\s*(.*)$/);
    const m = now || old;
    return { secs: m ? Number(m[2]) : 0, status: m ? (m[3] || '').trim() : head, lines: rows.slice(1) };
  }
  export function merge(prev, next) {
    if (!prev.length) return next.slice(-2000);
    if (!next.length) return prev;
    for (let k = Math.min(prev.length, next.length); k > 0; k--) {
      let ok = true;
      for (let i = 0; i < k; i++) if (prev[prev.length - k + i] !== next[i]) { ok = false; break; }
      if (ok) return prev.concat(next.slice(k)).slice(-2000);
    }
    const seen = new Set(prev.slice(-400));
    const add = next.filter(l => !seen.has(l));
    return add.length ? prev.concat(add).slice(-2000) : prev;
  }
export const TAGS = ['->', '<-', '±', '|', '>>', '::', '!!'];
  export function parseEvents(lines) {
    const events = [];
    const pendingTools = [];
    let lastTool = null;
    for (const raw of lines) {
      const m = raw.match(/^\+(\d+)s\s+(.*)$/);
      const t = m ? Number(m[1]) : null;
      const rest = m ? m[2] : raw;
      let tag = '', body = rest;
      for (const k of TAGS) if (rest.startsWith(k + ' ')) { tag = k; body = rest.slice(k.length + 1); break; }
      if (tag === '->') {
        const [name, ...d] = body.split(' · ');
        const tool = { kind: 'tool', t, endT: null, name, detail: d.join(' · '), out: [], diff: [], result: null };
        pendingTools.push(tool);
        lastTool = tool;
        events.push(tool);
      } else if (tag === '<-') {
        // Match the earliest pending tool with the same name (supports parallel tool calls);
        // fall back to the earliest pending tool if names differ.
        const rName = (body.split(/\s+/)[0] || '').trim();
        let idx = pendingTools.findIndex(x => x.name && x.name === rName);
        if (idx < 0 && pendingTools.length) idx = 0;
        let target;
        if (idx >= 0) {
          target = pendingTools.splice(idx, 1)[0];
        } else {
          target = { kind: 'tool', t, endT: t, name: rName, detail: '', out: [], diff: [], result: null };
          events.push(target);
        }
        target.result = body;
        target.endT = t;
        lastTool = target;
      } else if (tag === '±') {
        if (lastTool) lastTool.diff.push(body);
        else { events.push({ kind: 'diff', t, lines: [body] }); }
      } else if (tag === '|') {
        if (lastTool) lastTool.out.push(body);
        else { events.push({ kind: 'out', t, lines: [body] }); }
      } else if (tag === '>>') {
        if (events.length && events[events.length - 1].kind === 'text') events[events.length - 1].lines.push(body);
        else events.push({ kind: 'text', t, lines: [body] });
        lastTool = null;
      } else if (tag === '::') {
        events.push({ kind: 'meta', t, text: body });
        lastTool = null;
      } else if (tag === '!!') {
        events.push({ kind: 'warn', t, text: body });
        lastTool = null;
      } else if (body.trim()) {
        events.push({ kind: 'raw', t, text: body });
      }
    }
    return events;
  }
export const PHASES = [
    [/finished/, 'done'], [/writing/, 'writing'], [/reason/i, 'reasoning'], [/running (\S+)/, 'tool'],
    [/waiting on runner/, 'stalled'], [/thinking/, 'thinking'],
  ];
  export function phaseOf(status) {
    for (const [re, label] of PHASES) {
      const m = String(status || '').match(re);
      if (m) return label === 'tool' ? `tool ${m[1]}` : label;
    }
    return 'working';
  }
  export function signalBars(lines) {
    const secs = lines.map(l => { const m = l.match(/^\+(\d+)s/); return m ? Number(m[1]) : 0; });
    const span = Math.max(1, secs.length ? secs[secs.length - 1] : 1);
    const buckets = new Array(24).fill(0);
    secs.forEach(s => { buckets[Math.min(23, Math.floor((s / span) * 24))] += 1; });
    const max = Math.max(1, ...buckets);
    return buckets.map((n, i) => `<i class="${n ? 'on' : ''}${i >= 20 ? ' hot' : ''}" style="height:${3 + Math.round((n / max) * 9)}px"></i>`).join('');
  }

export type TraceEvent = { kind: string; t: number | null; endT?: number | null; name?: string; detail?: string; out?: string[]; diff?: string[]; result?: string | null; lines?: string[]; text?: string };

/* ---------- span / parallel timing (run origin = 0) ---------- */

export type TraceTimingState = 'done' | 'running' | 'point' | 'untimed';
export type TraceTimingSpan = {
  index: number;
  kind: string;
  name: string;
  detail: string;
  start: number | null;
  end: number | null;
  duration: number;
  lane: number;
  state: TraceTimingState;
  fallback: boolean;
};
export type TraceTimeline = {
  start: number;
  end: number;
  span: number;
  lanes: number;
  busy: number;
  wall: number;
  parallel: boolean;
  spans: TraceTimingSpan[];
};
export type TraceTimelineOptions = { secs?: number; live?: boolean };

export function formatSpanDuration(secs: number): string {
  const s = Number(secs);
  if (!Number.isFinite(s) || s <= 0) return '0s';
  if (s >= 3600) return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
  if (s >= 60) {
    const m = Math.floor(s / 60);
    const rem = Math.round((s % 60) * 10) / 10;
    return rem ? `${m}m ${rem}s` : `${m}m`;
  }
  if (s >= 10) return `${Math.round(s)}s`;
  return `${Math.round(s * 10) / 10}s`;
}

function pctNum(v: number): string {
  return String(Math.round(v * 100) / 100);
}

function eventTitle(e: TraceEvent | undefined, fallbackKind: string): string {
  if (!e) return fallbackKind;
  if (e.kind === 'tool') return `${e.name || 'tool'}${e.detail ? ' · ' + e.detail : ''}`;
  if (e.kind === 'text') return `text · ${oneLineText((e.lines || []).join(' '))}`;
  if (e.kind === 'warn' || e.kind === 'meta' || e.kind === 'raw') return `${e.kind} · ${oneLineText(e.text || '')}`;
  if (e.kind === 'out' || e.kind === 'diff') return `${e.kind} · ${oneLineText((e.lines || []).join(' '))}`;
  return e.kind || fallbackKind;
}

function oneLineText(s: string): string {
  const flat = String(s || '').replace(/\s+/g, ' ').trim();
  return flat.length > 56 ? flat.slice(0, 55) + '…' : flat;
}

/**
 * Build a run-relative Gantt timeline from parsed trace events.
 * Timestamps are the trace's cumulative `+Ns` (run origin 0). Overlapping tool
 * intervals are assigned to separate lanes; touching serial intervals reuse a
 * lane. A tool without `endT` falls back to the run elapsed/per-metric end and
 * is marked `fallback` so the UI can show it as approximate.
 */
export function buildTraceTimeline(events: TraceEvent[], opts: TraceTimelineOptions = {}): TraceTimeline {
  const list = Array.isArray(events) ? events : [];
  let maxT = 0;
  let maxEnd = 0;
  for (const e of list) {
    if (!e) continue;
    if (typeof e.t === 'number' && Number.isFinite(e.t)) maxT = Math.max(maxT, e.t);
    if (typeof e.endT === 'number' && Number.isFinite(e.endT)) maxEnd = Math.max(maxEnd, e.endT);
  }
  const secsOpt = Number(opts.secs);
  const baseEnd = Math.max(0, maxT, maxEnd, Number.isFinite(secsOpt) && secsOpt > 0 ? secsOpt : 0);
  const spans: TraceTimingSpan[] = [];
  const tools: TraceTimingSpan[] = [];
  for (let i = 0; i < list.length; i++) {
    const e = list[i] || ({} as TraceEvent);
    const kind = String(e.kind || 'raw');
    const name = String(e.name || '');
    const detail = String(e.detail || '');
    const hasT = typeof e.t === 'number' && Number.isFinite(e.t);
    if (!hasT) {
      spans.push({ index: i, kind, name, detail, start: null, end: null, duration: 0, lane: -1, state: 'untimed', fallback: false });
      continue;
    }
    const start = Math.max(0, Number(e.t));
    if (kind === 'tool') {
      const hasEnd = typeof e.endT === 'number' && Number.isFinite(e.endT);
      const fallback = !hasEnd;
      const end = hasEnd ? Math.max(start, Number(e.endT)) : Math.max(start, baseEnd);
      const sp: TraceTimingSpan = {
        index: i, kind, name, detail, start, end,
        duration: Math.max(0, end - start),
        lane: 0,
        state: hasEnd ? 'done' : 'running',
        fallback,
      };
      spans.push(sp);
      tools.push(sp);
    } else {
      spans.push({ index: i, kind, name, detail, start, end: start, duration: 0, lane: -1, state: 'point', fallback: false });
    }
  }
  const ordered = [...tools].sort((a, b) => (Number(a.start) - Number(b.start)) || (a.index - b.index));
  const laneEnds: number[] = [];
  for (const sp of ordered) {
    const start = Number(sp.start);
    const end = Number(sp.end);
    let lane = -1;
    for (let l = 0; l < laneEnds.length; l++) {
      if (start >= laneEnds[l]) { lane = l; break; }
    }
    if (lane < 0) {
      lane = laneEnds.length;
      laneEnds.push(end);
    } else {
      laneEnds[lane] = Math.max(laneEnds[lane], end);
    }
    sp.lane = lane;
  }
  const busy = tools.reduce((n, sp) => n + sp.duration, 0);
  const lanes = laneEnds.length;
  return {
    start: 0,
    end: baseEnd,
    span: Math.max(1, baseEnd),
    lanes,
    busy,
    wall: baseEnd,
    parallel: lanes > 1,
    spans,
  };
}

/** Compact run-header chip for parallel tool execution ('' when serial). */
export function traceLaneChip(events: TraceEvent[], opts: TraceTimelineOptions = {}): string {
  const tl = buildTraceTimeline(events, opts);
  if (!tl.parallel) return '';
  return `∥ ${tl.lanes} lanes · active ${formatSpanDuration(tl.busy)}`;
}

export function traceSpanLabel(sp: TraceTimingSpan | undefined): string {
  if (!sp || sp.start === null || sp.end === null) return '';
  if (sp.kind !== 'tool') return `[${sp.start}s, ${sp.end}s] · 0s`;
  const approx = sp.fallback ? '~' : '';
  return `${approx}[${sp.start}s→${sp.end}s] · ${formatSpanDuration(sp.duration)}`;
}

export function summarizeTraceSpan(events: TraceEvent[], opts: TraceTimelineOptions = {}): { timeline: TraceTimeline; secs: number; dur: string } {
  const timeline = buildTraceTimeline(events, opts);
  const secs = Math.max(Number(opts.secs) || 0, timeline.end);
  return { timeline, secs, dur: secs > 0 ? formatSpanDuration(secs) : '' };
}

/** HTML gantt for one run trace: lane rows for overlapping tools, point markers for other events. */
export function traceGanttHtml(events: TraceEvent[], opts: TraceTimelineOptions = {}): string {
  const list = Array.isArray(events) ? events : [];
  const tl = buildTraceTimeline(list, opts);
  const timed = tl.spans.filter(s => s.start !== null);
  const tools = tl.spans.filter(s => s.kind === 'tool' && s.start !== null);
  if (!timed.length) return '';
  if (!tools.length && timed.length < 2) return '';
  const span = tl.span;
  const leftPct = (v: number) => Math.max(0, Math.min(100, (v / span) * 100));
  const barHtml = (sp: TraceTimingSpan) => {
    const start = Number(sp.start);
    const end = Number(sp.end);
    const left = leftPct(start);
    const width = Math.max(0, Math.min(100 - left, ((end - start) / span) * 100));
    const ev = list[sp.index];
    const label = sp.name || 'tool';
    const title = `${eventTitle(ev, 'tool')} · [${start}s→${end}s] · ${formatSpanDuration(sp.duration)}${sp.fallback ? ' · endT missing → run end' : ''} · lane ${sp.lane + 1}`;
    return `<span class="tg-bar st-${esc(sp.state)}${sp.fallback ? ' fallback' : ''}" style="left:${pctNum(left)}%;width:${pctNum(width)}%" title="${esc(title)}" data-span-index="${sp.index}" data-start="${start}" data-end="${end}" data-duration="${sp.duration}" data-lane="${sp.lane}">${esc(label)}</span>`;
  };
  const markers = timed.filter(sp => sp.kind !== 'tool').map(sp => {
    const start = Number(sp.start);
    const ev = list[sp.index];
    const title = `${eventTitle(ev, sp.kind)} · [${start}s, ${start}s] · 0s`;
    return `<i class="tg-mark kind-${esc(sp.kind)}" style="left:${pctNum(leftPct(start))}%" title="${esc(title)}" data-span-index="${sp.index}" data-start="${start}" data-end="${start}" data-duration="0"></i>`;
  }).join('');
  const laneRows = tools.length
    ? Array.from({ length: Math.max(1, tl.lanes) }, (_, lane) => {
      const bars = tools.filter(sp => sp.lane === lane).map(barHtml).join('');
      return `<div class="tg-lane" data-lane="${lane}"><span class="tg-lane-lbl">L${lane + 1}</span><div class="tg-track">${bars}</div></div>`;
    }).join('')
    : '';
  const marksRow = markers
    ? `<div class="tg-marks" data-marks="1"><span class="tg-lane-lbl">ev</span><div class="tg-track">${markers}</div></div>`
    : '';
  const axis = `<div class="tg-axis"><span>0s</span><span>${esc(formatSpanDuration(tl.end / 2))}</span><span>${esc(formatSpanDuration(tl.end))}</span></div>`;
  const overlap = Math.max(0, tl.busy - tl.wall);
  const meta = [
    `0→${formatSpanDuration(tl.end)}`,
    tl.lanes > 1 ? `${tl.lanes} lanes` : (tl.lanes === 1 ? '1 lane' : ''),
    tl.busy > 0 ? `active ${formatSpanDuration(tl.busy)}` : '',
    tl.parallel && overlap > 0 ? `overlap ${formatSpanDuration(overlap)}` : '',
  ].filter(Boolean).join(' · ');
  return `<div class="trace-gantt${tl.parallel ? ' parallel' : ''}" data-gantt-lanes="${tl.lanes}" data-gantt-end="${tl.end}" data-gantt-busy="${tl.busy}" data-gantt-overlap="${overlap}">
    <div class="tg-head"><span class="tg-title">Span timeline</span><span class="tg-meta">${esc(meta)}</span></div>
    ${axis}
    ${laneRows}${marksRow}
  </div>`;
}

/* ---------- Execution Lineage distributed spans ---------- */

export type LineageTimingInput = {
  id: number;
  agent: string;
  status: string;
  ts?: number;
  secs?: number;
  live?: boolean;
  events?: TraceEvent[];
};
export type LineageTimingSpan = {
  id: number;
  agent: string;
  status: string;
  startMs: number;
  endMs: number;
  durationSec: number;
  hasTs: boolean;
  lane: number;
  group: number;
  parallel: boolean;
  parallelWith: number[];
  offsetSec: number;
  endOffsetSec: number;
  leftPct: number;
  widthPct: number;
};
export type LineageTimeline = {
  startMs: number;
  endMs: number;
  spanMs: number;
  lanes: number;
  maxParallel: number;
  spans: LineageTimingSpan[];
  byId: Map<number, LineageTimingSpan>;
};

/** Build absolute/relative spans for lineage nodes (upstream/current/siblings/downstream). */
export function buildLineageTimeline(nodes: LineageTimingInput[]): LineageTimeline {
  const list = Array.isArray(nodes) ? nodes : [];
  const staged = list.map(n => {
    const events = Array.isArray(n.events) ? n.events : [];
    const live = n.live !== undefined ? !!n.live : n.status === 'live';
    const timeline = events.length ? buildTraceTimeline(events, { secs: Number(n.secs) || 0, live }) : null;
    const durationSec = Math.max(Number(n.secs) || 0, timeline ? timeline.end : 0);
    const ts = Number(n.ts);
    const hasTs = Number.isFinite(ts) && ts > 0;
    return { n, durationSec, hasTs, ts: hasTs ? ts : 0 };
  });
  const knownTs = staged.filter(x => x.hasTs).map(x => x.ts);
  const tsBase = knownTs.length ? Math.min(...knownTs) : 0;
  const spans: LineageTimingSpan[] = staged.map(({ n, durationSec, hasTs, ts }) => {
    const startMs = hasTs ? ts : tsBase;
    const endMs = startMs + Math.max(0, durationSec) * 1000;
    return {
      id: Number(n.id),
      agent: String(n.agent || ''),
      status: String(n.status || ''),
      startMs,
      endMs,
      durationSec: Math.max(0, durationSec),
      hasTs,
      lane: 0,
      group: 0,
      parallel: false,
      parallelWith: [],
      offsetSec: 0,
      endOffsetSec: 0,
      leftPct: 0,
      widthPct: 0,
    };
  });
  if (!spans.length) {
    return { startMs: 0, endMs: 0, spanMs: 1000, lanes: 0, maxParallel: 0, spans, byId: new Map() };
  }
  const ordered = [...spans].sort((a, b) => (a.startMs - b.startMs) || (a.id - b.id));
  const laneEnds: number[] = [];
  let group = -1;
  let groupEnd = -Infinity;
  for (const sp of ordered) {
    let lane = -1;
    for (let l = 0; l < laneEnds.length; l++) {
      if (sp.startMs >= laneEnds[l]) { lane = l; break; }
    }
    if (lane < 0) {
      lane = laneEnds.length;
      laneEnds.push(sp.endMs);
    } else {
      laneEnds[lane] = Math.max(laneEnds[lane], sp.endMs);
    }
    sp.lane = lane;
    if (sp.startMs < groupEnd) {
      sp.group = group;
      groupEnd = Math.max(groupEnd, sp.endMs);
    } else {
      group++;
      sp.group = group;
      groupEnd = sp.endMs;
    }
  }
  let maxConc = 0;
  const sweep: { t: number; d: number }[] = [];
  for (const sp of spans) {
    if (sp.endMs <= sp.startMs) continue;
    sweep.push({ t: sp.startMs, d: 1 });
    sweep.push({ t: sp.endMs, d: -1 });
  }
  sweep.sort((a, b) => (a.t - b.t) || (a.d - b.d));
  let cur = 0;
  for (const ev of sweep) {
    cur += ev.d;
    if (cur > maxConc) maxConc = cur;
  }
  for (const a of spans) {
    const withIds: number[] = [];
    for (const b of spans) {
      if (a.id === b.id) continue;
      if (a.startMs < b.endMs && b.startMs < a.endMs) withIds.push(b.id);
    }
    a.parallelWith = withIds;
    a.parallel = withIds.length > 0;
  }
  const winStart = Math.min(...spans.map(s => s.startMs));
  let winEnd = Math.max(...spans.map(s => s.endMs));
  if (winEnd <= winStart) winEnd = winStart + 1000;
  const spanMs = Math.max(1000, winEnd - winStart);
  for (const sp of spans) {
    sp.offsetSec = (sp.startMs - winStart) / 1000;
    sp.endOffsetSec = (sp.endMs - winStart) / 1000;
    sp.leftPct = Math.round(((sp.startMs - winStart) / spanMs) * 10000) / 100;
    sp.widthPct = Math.round(((sp.endMs - sp.startMs) / spanMs) * 10000) / 100;
  }
  const lanes = Math.max(1, laneEnds.length);
  return {
    startMs: winStart,
    endMs: winStart + spanMs,
    spanMs,
    lanes,
    maxParallel: maxConc,
    spans,
    byId: new Map(spans.map(s => [s.id, s])),
  };
}

export function lineageFlowHtml(tl: LineageTimeline): string {
  if (!tl || !tl.spans.length) return '';
  const lanes = Math.max(1, tl.lanes);
  const ordered = [...tl.spans].sort((a, b) => (a.startMs - b.startMs) || (a.id - b.id));
  const maxDur = ordered.reduce((m, s) => Math.max(m, s.durationSec || 0), 0);
  const totalComputeSec = ordered.reduce((acc, s) => acc + Math.max(0, s.durationSec || 0), 0);
  const bar = (sp: LineageTimingSpan) => {
    const left = Math.max(0, Math.min(100, sp.leftPct));
    const width = Math.max(0, Math.min(100 - left, sp.widthPct));
    const durTxt = formatSpanDuration(sp.durationSec);
    const isCritical = maxDur > 0 && sp.durationSec >= maxDur && ordered.length >= 2;
    const par = sp.parallelWith.length ? ` ∥ ${sp.parallelWith.map(id => '#' + id).join(', ')}` : '';
    const title = `#${sp.id} @${sp.agent} · [${formatSpanDuration(sp.offsetSec)}→${formatSpanDuration(sp.endOffsetSec)}] · ${durTxt}${isCritical ? ' · critical path' : ''}${par}`;
    return `<button type="button" class="dg-flow-bar st-${esc(sp.status)}${sp.parallel ? ' parallel' : ''}${isCritical ? ' critical' : ''}" data-open="${esc(sp.id)}" data-dg-node="${esc(sp.id)}" data-dg-lane="${sp.lane}" data-start-ms="${sp.startMs}" data-end-ms="${sp.endMs}" style="left:${pctNum(left)}%;width:${Math.max(1.5, width)}%" title="${esc(title)}">#${esc(sp.id)} @${esc(sp.agent)} · ${esc(durTxt)}</button>`;
  };
  const laneRows = Array.from({ length: lanes }, (_, lane) => {
    const bars = ordered.filter(sp => sp.lane === lane).map(bar).join('');
    return `<div class="dg-flow-lane" data-lane="${lane}"><span class="dg-flow-lbl">L${lane + 1}</span><div class="dg-flow-track">${bars}</div></div>`;
  }).join('');
  const span = tl.spanMs / 1000;
  const parallel = tl.spans.filter(sp => sp.parallel).length;
  const speedup = span > 0 && totalComputeSec > span * 1.15 ? `${(totalComputeSec / span).toFixed(1)}×` : '';
  const meta = [
    `wall 0→${formatSpanDuration(span)}`,
    totalComputeSec > 0 ? `work ${formatSpanDuration(totalComputeSec)}` : '',
    speedup ? `speedup ${speedup}` : '',
    `${lanes} ${lanes === 1 ? 'lane' : 'lanes'}`,
    parallel ? `${parallel} parallel` : '',
  ].filter(Boolean).join(' · ');
  return `<div class="dg-flow" data-dg-flow="1" data-dg-lanes="${tl.lanes}" data-dg-span-ms="${tl.spanMs}">
    <div class="dg-flow-hd"><span class="dg-flow-title">Distributed execution flow</span><span class="dg-flow-meta">${esc(meta)}</span></div>
    ${laneRows}
  </div>`;
}

/** Timing relation rendered on a lineage edge: overlap (`parallel`) or handoff gap. */
export function lineageEdgeRelation(
  parent: { startMs: number; endMs: number } | null | undefined,
  child: { startMs: number; endMs: number } | null | undefined,
): { text: string; parallel: boolean; overlapSec: number; gapSec: number } {
  if (!parent || !child) return { text: '', parallel: false, overlapSec: 0, gapSec: 0 };
  if (child.startMs < parent.endMs) {
    const overlapMs = Math.max(0, Math.min(parent.endMs, child.endMs) - child.startMs);
    const overlapSec = Math.round((overlapMs / 1000) * 10) / 10;
    return { text: `∥ ${formatSpanDuration(overlapSec)}`, parallel: true, overlapSec, gapSec: 0 };
  }
  const gapMs = Math.max(0, child.startMs - parent.endMs);
  const gapSec = Math.round((gapMs / 1000) * 10) / 10;
  return { text: `+${formatSpanDuration(gapSec)}`, parallel: false, overlapSec: 0, gapSec };
}

export type ActivityCheck = { cmd: string; ok: boolean | null; dur: string };
export type ActivityFile = { path: string; adds: number; dels: number };
export type ActivitySummary = {
  stage: 'Exploring' | 'Editing' | 'Testing' | 'Reporting' | 'Stalled' | 'Working';
  currentAction: string;
  files: ActivityFile[];
  checks: ActivityCheck[];
};

const TEST_CMD_RE = /\b(test|pytest|unittest|cargo\s+test|make\s+test|make\s+verify|make\s+perf|make\s+docs|code-lint|md-lint|mr-lint|nmem-lint|vitest|jest|node\s+--test)\b/i;

export function summarizeActivity(events: TraceEvent[]): ActivitySummary {
  const fileMap = new Map<string, ActivityFile>();
  const checks: ActivityCheck[] = [];
  let stage: ActivitySummary['stage'] = 'Working';
  let currentAction = '';

  for (const e of events || []) {
    if (e.kind === 'warn' && /no output|stalled/i.test(e.text || '')) {
      stage = 'Stalled';
      currentAction = e.text || 'stalled';
      continue;
    }
    if (e.kind === 'text' && e.lines && e.lines.length) {
      stage = 'Reporting';
      currentAction = 'writing response';
      continue;
    }
    if (e.kind !== 'tool') continue;
    const name = String(e.name || '').toLowerCase();
    const detail = String(e.detail || '').trim();
    currentAction = detail ? `${e.name || 'tool'} · ${detail.slice(0, 320)}` : (e.name || 'tool');

    if (name === 'write' || name === 'edit' || name === 'file_change' || (e.diff && e.diff.length)) {
      stage = 'Editing';
      const path = detail.split(/\s+/)[0] || '';
      if (path && !path.startsWith('-')) {
        const prev = fileMap.get(path) || { path, adds: 0, dels: 0 };
        for (const l of e.diff || []) {
          if (l.startsWith('+')) prev.adds++;
          else if (l.startsWith('-')) prev.dels++;
        }
        fileMap.set(path, prev);
      }
    } else if ((name === 'bash' || name === 'command_execution') && TEST_CMD_RE.test(detail)) {
      stage = 'Testing';
      const res = e.result || '';
      const ok = res ? !/failed|err|exit\s+[1-9]/i.test(res) : null;
      const dur = (res.match(/(\d+(?:\.\d+)?(?:ms|s))/) || [])[1] || '';
      checks.push({ cmd: detail.slice(0, 200), ok, dur });
    } else if (name === 'read' || name === 'grep' || name === 'glob' || name === 'search' || name.includes('mcp')) {
      stage = 'Exploring';
    } else {
      stage = 'Working';
    }
  }

  return {
    stage,
    currentAction,
    files: [...fileMap.values()].slice(0, 8),
    checks: checks.slice(-6),
  };
}
