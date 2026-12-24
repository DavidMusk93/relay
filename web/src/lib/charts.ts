// Modular interactive charting ("Intelligent UI") for Relay FE.
// Zero external dependencies: renders theme-aware inline SVG + accessible table
// fallback from fenced ```relay-chart JSON blocks.
import { esc } from './text.js';

export type ChartSeries = {
  name: string;
  values: number[];
  unit?: string;
  color?: string;
};

export type ChartSpec = {
  type: 'bar' | 'line' | 'stat';
  title?: string;
  unit?: string;
  labels?: string[];
  series: ChartSeries[];
};

const PALETTE = [
  'var(--accent)',
  'var(--signal)',
  'var(--ok)',
  'var(--warn)',
  '#8b5cf6',
  '#06b6d4',
];

const chartStore = new Map<string, ChartSpec>();
let chartSeq = 0;

export function getChartSpec(id: string): ChartSpec | undefined {
  return chartStore.get(id);
}

/** Parse and validate a ```relay-chart JSON payload. Returns null on invalid input. */
export function parseChartSpec(raw: string): ChartSpec | null {
  let obj: any;
  try {
    obj = JSON.parse(String(raw ?? '').trim());
  } catch {
    return null;
  }
  if (!obj || typeof obj !== 'object') return null;
  const type = obj.type === 'line' || obj.type === 'stat' ? obj.type : 'bar';
  const rawSeries = Array.isArray(obj.series) ? obj.series : [];
  const series: ChartSeries[] = [];
  for (const s of rawSeries) {
    if (!s || typeof s !== 'object' || !Array.isArray(s.values)) continue;
    const values = s.values.map((v: any) => Number(v)).filter((n: number) => Number.isFinite(n));
    if (!values.length) continue;
    series.push({
      name: String(s.name ?? `Series ${series.length + 1}`),
      values,
      unit: typeof s.unit === 'string' && s.unit.trim() ? s.unit.trim() : undefined,
      color: typeof s.color === 'string' && /^#[0-9a-fA-F]{3,8}$/.test(s.color) ? s.color : undefined,
    });
  }
  if (!series.length) return null;
  const maxLen = Math.max(...series.map(s => s.values.length));
  const labels = Array.isArray(obj.labels)
    ? obj.labels.slice(0, maxLen).map((l: any) => String(l))
    : Array.from({ length: maxLen }, (_, i) => `#${i + 1}`);
  while (labels.length < maxLen) labels.push(`#${labels.length + 1}`);
  return {
    type,
    title: typeof obj.title === 'string' ? obj.title : '',
    unit: typeof obj.unit === 'string' ? obj.unit : '',
    labels,
    series,
  };
}

function fmtVal(n: number, unit = ''): string {
  const abs = Math.abs(n);
  const num = abs >= 1_000_000
    ? `${(n / 1_000_000).toFixed(2)}M`
    : abs >= 10_000
      ? `${(n / 1_000).toFixed(1)}k`
      : Number.isInteger(n)
        ? String(n)
        : n.toFixed(2).replace(/\.?0+$/, '');
  return unit ? `${num} ${unit}` : num;
}

function inferDimUnit(text: string, fallback = ''): string {
  const s = String(text || '');
  if (/\b(?:GiB|GB)\b/i.test(s)) return 'GiB';
  if (/\b(?:MiB|MB)\b/i.test(s)) return 'MiB';
  if (/\b(?:KiB|KB)\b/i.test(s)) return 'KiB';
  if (/\bbytes?\b|字节/i.test(s)) return 'bytes';
  if (/\b(?:ns\/row|ns)\b/i.test(s)) return 'ns';
  if (/\bms\b/i.test(s)) return 'ms';
  if (/\b(?:sec|secs|s)\b/i.test(s)) return 's';
  if (/\b(?:RSS|MEM|memory)\b|内存/i.test(s)) return 'mem';
  if (/\bCPU\b|%/i.test(s)) return '%';
  return fallback;
}

export function renderBarSvg(spec: ChartSpec, hidden: Set<number> = new Set()): string {
  const active = spec.series.map((s, idx) => ({ s, idx })).filter(x => !hidden.has(x.idx));
  if (!active.length) return '';

  // 1. Split mixed-dimension/mixed-unit series (explicit unit OR inferred from series name,
  //    or >20x scale mismatch across series so small metrics are never flattened to 1px).
  const seriesUnits = active.map(x => x.s.unit || inferDimUnit(x.s.name, spec.unit || ''));
  const uniqueSeriesUnits = [...new Set(seriesUnits)];
  const seriesMaxes = active.map(x => Math.max(0, ...x.s.values.map(v => Math.abs(v || 0))));
  const maxS = Math.max(1e-9, ...seriesMaxes);
  const minPosS = Math.min(...seriesMaxes.filter(v => v > 0), maxS);
  const scaleSkew = active.length > 1 && maxS / Math.max(1e-9, minPosS) >= 20;

  if (uniqueSeriesUnits.length > 1 || scaleSkew) {
    const groups: { label: string; items: typeof active; unit: string }[] = [];
    if (uniqueSeriesUnits.length > 1) {
      for (const u of uniqueSeriesUnits) {
        const items = active.filter((_, i) => seriesUnits[i] === u);
        groups.push({ label: u, items, unit: u });
      }
    } else {
      for (const item of active) {
        groups.push({ label: item.s.name, items: [item], unit: item.s.unit || spec.unit || '' });
      }
    }
    return `<div class="rc-subplots">${groups.map(g => {
      const subSpec: ChartSpec = { ...spec, unit: g.unit, series: g.items.map(x => x.s) };
      const subLbl = g.label ? `<div class="rc-sub-lbl">${esc(g.label)}</div>` : '';
      return `<div class="rc-subplot">${subLbl}${renderSingleBarSvg(subSpec, g.items.map(x => x.idx))}</div>`;
    }).join('')}</div>`;
  }

  // 2. Split mixed-dimension X-axis labels (e.g. ["CPU 均值", "CPU 峰值", "RSS 均值 GiB", "RSS 峰值 GiB"])
  //    so CPU (%) and Memory (GiB) never share a single distorted Y axis.
  const labels = spec.labels || [];
  if (labels.length >= 2) {
    const lblDims = labels.map(l => inferDimUnit(l, ''));
    const distinctDims = [...new Set(lblDims.filter(Boolean))];
    if (distinctDims.length > 1) {
      const buckets = new Map<string, number[]>();
      labels.forEach((_, i) => {
        const d = lblDims[i] || distinctDims[0];
        const arr = buckets.get(d) || [];
        arr.push(i);
        buckets.set(d, arr);
      });
      return `<div class="rc-subplots">${[...buckets.entries()].map(([dim, idxs]) => {
        const subSpec: ChartSpec = {
          ...spec,
          unit: dim === 'mem' ? '' : dim,
          labels: idxs.map(i => labels[i]),
          series: active.map(x => ({ ...x.s, unit: dim === 'mem' ? '' : dim, values: idxs.map(i => x.s.values[i] ?? 0) })),
        };
        const subLbl = `<div class="rc-sub-lbl">${esc(dim === 'mem' ? 'Memory' : dim)}</div>`;
        return `<div class="rc-subplot">${subLbl}${renderSingleBarSvg(subSpec, active.map(x => x.idx))}</div>`;
      }).join('')}</div>`;
    }
  }

  return renderSingleBarSvg({ ...spec, unit: uniqueSeriesUnits[0] || spec.unit, series: active.map(x => x.s) }, active.map(x => x.idx));
}

function estTextW(s: string, px = 10.5): number {
  let w = 0;
  for (const ch of String(s || '')) {
    w += /[\u2e80-\u9fff\uff00-\uffef]/.test(ch) ? px * 1.02 : px * 0.61;
  }
  return w;
}

/**
 * First-principles X-axis label layout engine:
 *   ----+----+----
 *       |    |this is key2
 *       |this is key1
 *
 * Guarantees by construction:
 *  1. ZERO truncation of labels (100% full key text preserved)
 *  2. ZERO text rotation (100% horizontal reading)
 *  3. ZERO label-label 2D overlap
 *  4. ZERO vertical stem-text crossing (right-to-left tier packing)
 *  5. Exact required right & bottom padding (ZERO edge clipping)
 */
interface XAxisLayout {
  svg: string;
  padB: number;
  extraLeft: number;
  maxRightX: number;
  tiered: boolean;
}

function layoutTieredXAxis(
  items: { cx: number; text: string }[],
  axisY: number,
  plotLeftX: number,
  plotRightX: number,
): XAxisLayout {
  if (!items.length) {
    return { svg: '', padB: 28, extraLeft: 0, maxRightX: plotRightX, tiered: false };
  }
  const measured = items.map(it => {
    const w = estTextW(it.text, 10.5);
    return { ...it, w, c1: it.cx - w / 2, c2: it.cx + w / 2 };
  });

  // 1. Check if flat single-row centered layout fits cleanly with zero overlap
  let flatFits = true;
  for (let i = 1; i < measured.length; i++) {
    if (measured[i - 1].c2 + 8 > measured[i].c1) {
      flatFits = false;
      break;
    }
  }
  if (flatFits) {
    const extraLeft = Math.max(0, Math.ceil(plotLeftX - (measured[0].c1 - 8)));
    const maxRightX = Math.max(plotRightX, Math.ceil(measured[measured.length - 1].c2 + 8));
    const svg = measured.map(it =>
      `<text x="${it.cx.toFixed(1)}" y="${(axisY + 18).toFixed(1)}" class="rc-axis rc-x-lbl" text-anchor="middle">${esc(it.text)}</text>`
    ).join('');
    return { svg, padB: 30, extraLeft, maxRightX, tiered: false };
  }

  // 2. Tiered vertical leader-line callouts (right-to-left packing guarantees zero stem-text crossing)
  type Placed = { cx: number; text: string; tx: number; x1: number; x2: number; tier: number };
  const placed: Placed[] = [];
  const STEM_GAP = 5;
  const H_GAP = 10;
  const TIER_H = 17;
  const FIRST_DY = 15;

  for (let i = measured.length - 1; i >= 0; i--) {
    const it = measured[i];
    const tx = it.cx + STEM_GAP;
    const x1 = tx;
    const x2 = tx + it.w;
    let tier = 0;
    while (true) {
      let conflict = false;
      for (const p of placed) {
        // Horizontal overlap on the same tier
        if (p.tier === tier && x2 + H_GAP > p.x1 && p.x2 + H_GAP > x1) {
          conflict = true;
          break;
        }
        // Vertical stem crossing: p is to the right (p.cx > it.cx) and its stem extends down to p.tier >= tier
        if (p.cx > it.cx && p.tier >= tier && x2 + 4 >= p.cx) {
          conflict = true;
          break;
        }
      }
      if (!conflict) break;
      tier++;
    }
    placed.push({ cx: it.cx, text: it.text, tx, x1, x2, tier });
  }

  const maxTier = Math.max(0, ...placed.map(p => p.tier));
  const padB = FIRST_DY + maxTier * TIER_H + 10;
  const maxRightX = Math.max(plotRightX, ...placed.map(p => Math.ceil(p.x2 + 12)));

  // Axis baseline + stems + elbow + tick dots + crisp horizontal full-text labels
  const parts: string[] = [
    `<line x1="${plotLeftX.toFixed(1)}" y1="${axisY.toFixed(1)}" x2="${plotRightX.toFixed(1)}" y2="${axisY.toFixed(1)}" class="rc-axis-base"/>`,
  ];
  for (const p of placed) {
    const by = axisY + FIRST_DY + p.tier * TIER_H;
    const elbowY = by - 3.5;
    parts.push(
      `<line x1="${p.cx.toFixed(1)}" y1="${axisY.toFixed(1)}" x2="${p.cx.toFixed(1)}" y2="${elbowY.toFixed(1)}" class="rc-stem"/>` +
      `<line x1="${p.cx.toFixed(1)}" y1="${elbowY.toFixed(1)}" x2="${(p.cx + 3).toFixed(1)}" y2="${elbowY.toFixed(1)}" class="rc-stem"/>` +
      `<circle cx="${p.cx.toFixed(1)}" cy="${axisY.toFixed(1)}" r="2" class="rc-tick-dot"/>` +
      `<text x="${p.tx.toFixed(1)}" y="${by.toFixed(1)}" class="rc-axis rc-x-lbl" text-anchor="start">${esc(p.text)}</text>`
    );
  }
  return { svg: parts.join(''), padB, extraLeft: 0, maxRightX, tiered: true };
}

/**
 * Automated geometry & overlap linter for rendered chart SVGs.
 * Enforces first-principles chart design:
 *  - ZERO rotated X-axis labels
 *  - ZERO 2D label-label overlap
 *  - ZERO vertical stem-text crossing
 *  - ZERO edge clipping
 * Returns a list of violations (empty array = pass).
 */
export function lintChartSvg(svgHtml: string): string[] {
  const errs: string[] = [];
  const vb = svgHtml.match(/viewBox="0 0 (\d+(?:\.\d+)?) (\d+(?:\.\d+)?)"/);
  if (!vb) return ['missing viewBox'];
  const W = Number(vb[1]);
  const H = Number(vb[2]);
  const re = /<text\b([^>]*)>([^<]*)<\/text>/g;
  type Box = { text: string; x1: number; x2: number; y1: number; y2: number; cx: number; cy: number };
  const xBoxes: Box[] = [];
  let m: RegExpExecArray | null;
  while ((m = re.exec(svgHtml)) !== null) {
    const attrs = m[1];
    const text = m[2].replace(/&amp;/g, '&').replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"');
    const xm = attrs.match(/\bx="([^"]+)"/);
    const ym = attrs.match(/\by="([^"]+)"/);
    if (!xm || !ym) continue;
    const x = Number(xm[1]);
    const y = Number(ym[1]);
    const anchor = (attrs.match(/text-anchor="([^"]+)"/) || [])[1] || 'start';
    const rotM = attrs.match(/transform="rotate\((-?\d+(?:\.\d+)?)/);
    if (rotM && attrs.includes('rc-x-lbl')) {
      errs.push(`rotated X label "${text}" violates horizontal-first tiered axis design`);
    }
    const w = estTextW(text, 10.5);
    const h = 12;
    const x1 = anchor === 'middle' ? x - w / 2 : anchor === 'end' ? x - w : x;
    const x2 = anchor === 'middle' ? x + w / 2 : anchor === 'end' ? x : x + w;
    const y1 = y - h;
    const y2 = y + 2;
    if (x1 < -2) errs.push(`label "${text}" clips left edge (${x1.toFixed(1)} < 0)`);
    if (x2 > W + 2) errs.push(`label "${text}" clips right edge (${x2.toFixed(1)} > ${W})`);
    if (y2 > H + 2) errs.push(`label "${text}" clips bottom edge (${y2.toFixed(1)} > ${H})`);
    if (attrs.includes('rc-x-lbl')) {
      xBoxes.push({ text, x1, x2, y1, y2, cx: x, cy: y });
    }
  }
  // 2D bounding-box overlap check across all X-axis labels
  for (let i = 0; i < xBoxes.length; i++) {
    for (let j = i + 1; j < xBoxes.length; j++) {
      const a = xBoxes[i], b = xBoxes[j];
      const xOv = a.x1 < b.x2 + 2 && b.x1 < a.x2 + 2;
      const yOv = a.y1 < b.y2 && b.y1 < a.y2;
      if (xOv && yOv) {
        errs.push(`X labels "${a.text}" and "${b.text}" overlap (${a.x2.toFixed(1)} vs ${b.x1.toFixed(1)})`);
      }
    }
  }
  // Vertical stem-text crossing check
  const stemRe = /<line\b([^>]*class="rc-stem"[^>]*)>/g;
  let sm: RegExpExecArray | null;
  while ((sm = stemRe.exec(svgHtml)) !== null) {
    const a = sm[1];
    const x1 = Number((a.match(/\bx1="([^"]+)"/) || [])[1]);
    const x2 = Number((a.match(/\bx2="([^"]+)"/) || [])[1]);
    const y1 = Number((a.match(/\by1="([^"]+)"/) || [])[1]);
    const y2 = Number((a.match(/\by2="([^"]+)"/) || [])[1]);
    if (Math.abs(x1 - x2) > 0.5) continue; // horizontal elbow, not vertical stem
    const syMin = Math.min(y1, y2);
    const syMax = Math.max(y1, y2);
    for (const box of xBoxes) {
      if (x1 > box.x1 - 1 && x1 < box.x2 + 1 && syMax > box.y1 + 1 && syMin < box.y2 - 1) {
        errs.push(`vertical stem at x=${x1.toFixed(1)} crosses label "${box.text}"`);
      }
    }
  }
  return errs;
}

function renderSingleBarSvg(spec: ChartSpec, colorIndices: number[]): string {
  const labels = spec.labels || [];
  const active = spec.series.map((s, i) => ({ s, idx: colorIndices[i] ?? i }));
  const allVals = active.flatMap(x => x.s.values);
  const maxV = Math.max(1e-9, ...allVals, 0);
  const yMax = maxV * 1.1;
  const yTicks = [0, 0.25, 0.5, 0.75, 1].map(f => fmtVal(yMax * f));
  const maxYTickW = Math.max(24, ...yTicks.map(t => estTextW(t, 10.5)));

  const nGroups = Math.max(1, labels.length);
  const nSeries = Math.max(1, active.length);
  const barGap = 4;
  const barW = nSeries <= 2 ? 32 : nSeries <= 4 ? 22 : 16;
  const groupContentW = nSeries * barW + (nSeries - 1) * barGap;

  const minGroupW = Math.max(groupContentW + 20, 56);
  const plotW = Math.max(200, Math.min(640, nGroups * minGroupW));
  const groupW = plotW / nGroups;
  const padL0 = Math.ceil(Math.max(44, maxYTickW + 14));
  const padT = 14;
  const plotH = 142;
  const axisY = padT + plotH;

  // First-pass tiered X-axis layout (100% full untruncated horizontal labels, zero rotation)
  const prelimItems = labels.map((l, i) => ({ cx: padL0 + i * groupW + groupW / 2, text: String(l ?? '') }));
  const prelimAxis = layoutTieredXAxis(prelimItems, axisY, padL0, padL0 + plotW);
  const padL = padL0 + prelimAxis.extraLeft;
  const finalItems = labels.map((l, i) => ({ cx: padL + i * groupW + groupW / 2, text: String(l ?? '') }));
  const xAxis = prelimAxis.extraLeft > 0
    ? layoutTieredXAxis(finalItems, axisY, padL, padL + plotW)
    : prelimAxis;

  const padB = xAxis.padB;
  const H = padT + plotH + padB;
  const plotRight = padL + plotW;
  const W = Math.max(Math.round(plotRight + 16), Math.ceil(xAxis.maxRightX));
  const effBarW = Math.max(8, Math.min(barW, (groupW - 12 - barGap * (nSeries - 1)) / nSeries));

  const grid = [0, 0.25, 0.5, 0.75, 1].map((f, idx) => {
    const y = padT + plotH * (1 - f);
    return `<line x1="${padL}" y1="${y.toFixed(1)}" x2="${plotRight.toFixed(1)}" y2="${y.toFixed(1)}" class="rc-grid"/>` +
           `<text x="${padL - 6}" y="${(y + 4).toFixed(1)}" class="rc-axis" text-anchor="end">${esc(yTicks[idx])}</text>`;
  }).join('');

  const bars: string[] = [];
  for (let i = 0; i < labels.length; i++) {
    const colX = padL + i * groupW;
    const gx = colX + (groupW - (nSeries * effBarW + (nSeries - 1) * barGap)) / 2;
    const items: { n: string; v: string; c: string }[] = [];
    const groupBars: string[] = [];
    active.forEach(({ s, idx }, si) => {
      const v = s.values[i] ?? 0;
      const h = Math.max(1.5, (Math.max(0, v) / yMax) * plotH);
      const x = gx + si * (effBarW + barGap);
      const y = padT + plotH - h;
      const color = s.color || PALETTE[idx % PALETTE.length];
      const valStr = fmtVal(v, s.unit || spec.unit);
      items.push({ n: s.name, v: valStr, c: color });
      groupBars.push(
        `<rect x="${x.toFixed(1)}" y="${y.toFixed(1)}" width="${effBarW.toFixed(1)}" height="${h.toFixed(1)}" rx="3" fill="${color}" class="rc-bar"/>`
      );
    });
    const tip = `${labels[i]} · ${items.map(it => `${it.n}: ${it.v}`).join(' · ')}`;
    bars.push(
      `<g class="rc-bar-col">` +
      `<rect x="${colX.toFixed(1)}" y="${padT}" width="${groupW.toFixed(1)}" height="${plotH}" rx="4" class="rc-col-hl"/>` +
      groupBars.join('') +
      `<rect x="${colX.toFixed(1)}" y="${padT}" width="${groupW.toFixed(1)}" height="${plotH}" fill="transparent" class="rc-col-hit" data-rc-tip="${esc(tip)}" data-rc-lbl="${esc(labels[i])}" data-rc-items="${esc(JSON.stringify(items))}"><title>${esc(tip)}</title></rect>` +
      `</g>`
    );
  }
  return `<svg viewBox="0 0 ${W} ${H}" width="${W}" height="${H}" style="max-width:${W}px" class="rc-svg" role="img" aria-label="${esc(spec.title || 'Bar chart')}">${grid}${bars.join('')}${xAxis.svg}</svg>`;
}

export function renderLineSvg(spec: ChartSpec, hidden: Set<number> = new Set()): string {
  const labels = spec.labels || [];
  const active = spec.series.map((s, idx) => ({ s, idx })).filter(x => !hidden.has(x.idx));
  const allVals = active.flatMap(x => x.s.values);
  const rawMax = allVals.length ? Math.max(...allVals) : 1;
  const rawMin = allVals.length ? Math.min(...allVals) : 0;
  const rawSpan = Math.max(1e-9, rawMax - rawMin);
  // Fit trend lines to the actual data range so small variations remain legible.
  const minV = rawMin - rawSpan * 0.12;
  const maxV = rawMax + rawSpan * 0.12;
  const span = Math.max(1e-9, maxV - minV);
  const yTicks = [0, 0.25, 0.5, 0.75, 1].map(f => fmtVal(minV + span * f));
  const maxYTickW = Math.max(24, ...yTicks.map(t => estTextW(t, 10.5)));

  const n = Math.max(2, labels.length);
  const plotW = Math.max(220, Math.min(640, (n - 1) * 68));
  const step = Math.max(1, Math.ceil(labels.length / 8));
  const shownIdx = labels.map((_, i) => i).filter(i => i % step === 0 || i === labels.length - 1);

  const padL0 = Math.ceil(Math.max(46, maxYTickW + 14));
  const padT = 14;
  const plotH = 142;
  const axisY = padT + plotH;

  const prelimItems = shownIdx.map(i => ({ cx: padL0 + (i / (n - 1)) * plotW, text: String(labels[i] ?? '') }));
  const prelimAxis = layoutTieredXAxis(prelimItems, axisY, padL0, padL0 + plotW);
  const padL = padL0 + prelimAxis.extraLeft;
  const finalItems = shownIdx.map(i => ({ cx: padL + (i / (n - 1)) * plotW, text: String(labels[i] ?? '') }));
  const xAxis = prelimAxis.extraLeft > 0
    ? layoutTieredXAxis(finalItems, axisY, padL, padL + plotW)
    : prelimAxis;

  const padB = xAxis.padB;
  const H = padT + plotH + padB;
  const plotRight = padL + plotW;
  const W = Math.max(Math.round(plotRight + 16), Math.ceil(xAxis.maxRightX));

  const grid = [0, 0.25, 0.5, 0.75, 1].map((f, idx) => {
    const y = padT + plotH * (1 - f);
    return `<line x1="${padL}" y1="${y.toFixed(1)}" x2="${plotRight.toFixed(1)}" y2="${y.toFixed(1)}" class="rc-grid"/>` +
           `<text x="${padL - 8}" y="${(y + 4).toFixed(1)}" class="rc-axis" text-anchor="end">${esc(yTicks[idx])}</text>`;
  }).join('');

  const paths: string[] = [];
  const colPts: { name: string; color: string; val: string; y: number }[][] = Array.from({ length: labels.length }, () => []);
  active.forEach(({ s, idx }) => {
    const color = s.color || PALETTE[idx % PALETTE.length];
    const pts = s.values.map((v, i) => {
      const x = padL + (i / (n - 1)) * plotW;
      const y = padT + plotH - ((v - minV) / span) * plotH;
      return { x, y, v, lbl: labels[i] || `#${i + 1}` };
    });
    const d = pts.map((p, i) => `${i === 0 ? 'M' : 'L'}${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(' ');
    paths.push(`<path d="${d}" fill="none" stroke="${color}" stroke-width="2.2" stroke-linejoin="round" stroke-linecap="round"/>`);
    pts.forEach((p, i) => {
      if (i < colPts.length) {
        colPts[i].push({ name: s.name, color, val: fmtVal(p.v, s.unit || spec.unit), y: p.y });
      }
    });
  });
  // Shared vertical hover columns so hovering any X position reveals every curve simultaneously.
  const sliceW = plotW / Math.max(1, n - 1);
  const cols: string[] = [];
  for (let i = 0; i < labels.length; i++) {
    const x = padL + (i / (n - 1)) * plotW;
    const hitX = Math.max(padL, x - sliceW / 2);
    const hitW = Math.min(plotRight, x + sliceW / 2) - hitX;
    const entries = colPts[i] || [];
    const items = entries.map(e => ({ n: e.name, v: e.val, c: e.color }));
    const tip = `${labels[i]} · ${items.map(it => `${it.n}: ${it.v}`).join(' · ')}`;
    const dots = entries.map(e =>
      `<circle cx="${x.toFixed(1)}" cy="${e.y.toFixed(1)}" r="3.6" fill="${e.color}" stroke="var(--surface)" stroke-width="1.5" class="rc-pt"/>`
    ).join('');
    cols.push(
      `<g class="rc-x-col">` +
      `<line x1="${x.toFixed(1)}" y1="${padT}" x2="${x.toFixed(1)}" y2="${padT + plotH}" class="rc-crosshair"/>` +
      dots +
      `<rect x="${hitX.toFixed(1)}" y="${padT}" width="${Math.max(12, hitW).toFixed(1)}" height="${plotH}" fill="transparent" class="rc-col-hit" data-rc-tip="${esc(tip)}" data-rc-lbl="${esc(labels[i])}" data-rc-items="${esc(JSON.stringify(items))}"><title>${esc(tip)}</title></rect>` +
      `</g>`
    );
  }
  return `<svg viewBox="0 0 ${W} ${H}" width="${W}" height="${H}" style="max-width:${W}px" class="rc-svg" role="img" aria-label="${esc(spec.title || 'Line chart')}">${grid}${paths.join('')}${cols.join('')}${xAxis.svg}</svg>`;
}

export function renderStatCards(spec: ChartSpec): string {
  const labels = spec.labels || [];
  const cards = spec.series.map((s, idx) => {
    const v = s.values[0] ?? 0;
    const base = s.values.length > 1 ? s.values[1] : null;
    const delta = base && base !== 0 ? ((v - base) / Math.abs(base)) * 100 : null;
    const color = s.color || PALETTE[idx % PALETTE.length];
    const unit = s.unit || spec.unit;
    const dCls = delta !== null ? (delta <= 0 ? 'rc-stat-delta down' : 'rc-stat-delta up') : '';
    return `<div class="rc-stat">
      <div class="rc-stat-lbl"><span class="rc-swatch" style="background:${color}"></span>${esc(s.name)}</div>
      <div class="rc-stat-val">${esc(fmtVal(v, unit))}</div>
      ${delta !== null ? `<div class="${dCls}">${delta >= 0 ? '+' : ''}${delta.toFixed(1)}% vs ${esc(labels[1] || 'base')}</div>` : ''}
    </div>`;
  }).join('');
  return `<div class="rc-stats">${cards}</div>`;
}

export function renderDataTable(spec: ChartSpec): string {
  const labels = spec.labels || [];
  const head = `<tr><th>Metric</th>${spec.series.map(s => `<th>${esc(s.name)}</th>`).join('')}</tr>`;
  const body = labels.map((l, i) =>
    `<tr><td>${esc(l)}</td>${spec.series.map(s => `<td>${esc(fmtVal(s.values[i] ?? 0, s.unit || spec.unit))}</td>`).join('')}</tr>`
  ).join('');
  return `<div class="md-table"><table><thead>${head}</thead><tbody>${body}</tbody></table></div>`;
}

/** Render a complete interactive chart card for a fenced ```relay-chart block. */
export function renderChartCard(raw: string): string | null {
  const spec = parseChartSpec(raw);
  if (!spec) return null;
  return renderChartFromSpec(spec);
}

/**
 * Runtime self-healing guard for chart SVGs: runs `lintChartSvg()` on every
 * rendered `<svg class="rc-svg">` and expands `viewBox` (width/height) if any
 * axis label clips the bottom or right edge so users never see clipped charts.
 */
export function healChartSvg(svg: string): { svg: string; healed: boolean; errors: string[] } {
  const errs = lintChartSvg(svg);
  if (!errs.length) return { svg, healed: false, errors: [] };
  const vb = svg.match(/viewBox="0 0 (\d+(?:\.\d+)?) (\d+(?:\.\d+)?)"/);
  if (!vb) return { svg, healed: false, errors: errs };
  let W = Number(vb[1]);
  let H = Number(vb[2]);
  let changed = false;
  for (const e of errs) {
    const bm = /clips bottom edge \((\d+(?:\.\d+)?) > (\d+(?:\.\d+)?)\)/.exec(e);
    if (bm) {
      const needH = Math.ceil(Number(bm[1]) + 10);
      if (needH > H) { H = needH; changed = true; }
    }
    const rm = /clips right edge \((\d+(?:\.\d+)?) > (\d+(?:\.\d+)?)\)/.exec(e);
    if (rm) {
      const needW = Math.ceil(Number(rm[1]) + 12);
      if (needW > W) { W = needW; changed = true; }
    }
  }
  if (!changed) return { svg, healed: false, errors: errs };
  const healedSvg = svg
    .replace(/viewBox="0 0 \d+(?:\.\d+)? \d+(?:\.\d+)?"/, `viewBox="0 0 ${W} ${H}"`)
    .replace(/style="max-width:\d+px"/, `style="max-width:${W}px"`);
  return { svg: healedSvg, healed: true, errors: lintChartSvg(healedSvg) };
}

function healAllChartSvgs(html: string): string {
  return html.replace(/<svg\b[^>]*class="rc-svg"[\s\S]*?<\/svg>/g, (m) => healChartSvg(m).svg);
}

function renderChartFromSpec(spec: ChartSpec): string {
  const id = `rc-${++chartSeq}`;
  chartStore.set(id, spec);
  if (chartStore.size > 200) {
    const first = chartStore.keys().next().value;
    if (first) chartStore.delete(first);
  }
  const legend = spec.type === 'stat' ? '' : spec.series.map((s, i) => {
    const color = s.color || PALETTE[i % PALETTE.length];
    return `<button type="button" class="rc-leg on" data-rc-leg="${esc(id)}" data-rc-idx="${i}">
      <span class="rc-swatch" style="background:${color}"></span>${esc(s.name)}
    </button>`;
  }).join('');
  const rawBody = spec.type === 'line'
    ? renderLineSvg(spec)
    : spec.type === 'stat'
      ? renderStatCards(spec)
      : renderBarSvg(spec);
  const body = spec.type === 'stat' ? rawBody : healAllChartSvgs(rawBody);
  return `<div class="rc-card" data-rc-id="${esc(id)}" data-rc-view="chart">
    <div class="rc-hd">
      <span class="rc-title">${esc(spec.title || 'Interactive Chart')}${spec.unit ? ` <span class="rc-unit">(${esc(spec.unit)})</span>` : ''}</span>
      <span class="rc-actions">
        <button type="button" class="rc-mode on" data-rc-mode="chart" data-rc-for="${esc(id)}">Chart</button>
        <button type="button" class="rc-mode" data-rc-mode="table" data-rc-for="${esc(id)}">Table</button>
        <button type="button" class="rc-mode" data-rc-mode="json" data-rc-for="${esc(id)}">JSON</button>
      </span>
    </div>
    ${legend ? `<div class="rc-legend">${legend}</div>` : ''}
    <div class="rc-body" id="${esc(id)}-body">${body}</div>
    <div class="rc-float-tip" id="${esc(id)}-ftip" aria-hidden="true"></div>
    <div class="rc-tip" id="${esc(id)}-tip">Hover bars or points for exact values</div>
  </div>`;
}

function stripMdCell(s: string): string {
  return String(s ?? '').replace(/[*_`~]/g, '').replace(/<[^>]+>/g, '').trim();
}

function parseCellNumber(s: string): { value: number; unit: string } | null {
  const clean = stripMdCell(s).replace(/,/g, '');
  const m = clean.match(/^(-?\d+(?:\.\d+)?)\s*(%|ms|s|us|ns\/row|ns|KiB|MiB|GiB|KB|MB|GB|B|x|X)?$/);
  if (!m) return null;
  const value = Number(m[1]);
  if (!Number.isFinite(value)) return null;
  return { value, unit: m[2] || '' };
}

/** Detect numeric Markdown comparison tables and derive a ChartSpec automatically. */
export function tableToChartSpec(header: string[], rows: string[][]): ChartSpec | null {
  if (!header || header.length < 2 || !rows || rows.length < 2) return null;
  const labels = rows.map(r => stripMdCell(r[0] || '') || '#');
  const series: ChartSeries[] = [];
  let detectedUnit = '';
  for (let col = 1; col < header.length; col++) {
    const parsed = rows.map(r => parseCellNumber(r[col] || ''));
    const numericCount = parsed.filter(Boolean).length;
    if (numericCount < 2 || numericCount < Math.ceil(rows.length * 0.6)) continue;
    const unit = parsed.find(Boolean)?.unit || '';
    if (!detectedUnit && unit) detectedUnit = unit;
    series.push({
      name: stripMdCell(header[col] || `Col ${col}`),
      values: parsed.map(p => p ? p.value : 0),
      unit,
    });
  }
  if (!series.length) return null;
  const distinctUnits = new Set(series.map(s => s.unit).filter(Boolean));
  return {
    type: 'bar',
    title: 'Comparison',
    unit: distinctUnits.size === 1 ? detectedUnit : '',
    labels,
    series,
  };
}

/** Register an auto-detected chart for a Markdown table and return a toggle button HTML. */
export function autoChartButtonForTable(header: string[], rows: string[][]): string {
  const spec = tableToChartSpec(header, rows);
  if (!spec) return '';
  const id = `rc-${++chartSeq}`;
  chartStore.set(id, spec);
  if (chartStore.size > 200) {
    const first = chartStore.keys().next().value;
    if (first) chartStore.delete(first);
  }
  return `<button type="button" class="rc-auto-btn" data-rc-expand="${esc(id)}" title="Visualize this comparison table as an interactive chart">Chart</button>`;
}

/** Render a stored ChartSpec by id (used by auto-detected Markdown table toggle). */
export function renderStoredChart(id: string): string {
  const spec = chartStore.get(id);
  return spec ? renderChartFromSpec(spec) : '';
}
