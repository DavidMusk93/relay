// Modular interactive charting ("Intelligent UI") for Relay FE.
// Zero external dependencies: renders theme-aware inline SVG + accessible table
// fallback from fenced ```relay-chart JSON blocks.
import { esc } from './text.js';
const PALETTE = [
    'var(--accent)',
    'var(--signal)',
    'var(--ok)',
    'var(--warn)',
    '#8b5cf6',
    '#06b6d4',
];
const chartStore = new Map();
let chartSeq = 0;
export function getChartSpec(id) {
    return chartStore.get(id);
}
/** Parse and validate a ```relay-chart JSON payload. Returns null on invalid input. */
export function parseChartSpec(raw) {
    let obj;
    try {
        obj = JSON.parse(String(raw ?? '').trim());
    }
    catch {
        return null;
    }
    if (!obj || typeof obj !== 'object')
        return null;
    const type = obj.type === 'line' || obj.type === 'stat' ? obj.type : 'bar';
    const rawSeries = Array.isArray(obj.series) ? obj.series : [];
    const series = [];
    for (const s of rawSeries) {
        if (!s || typeof s !== 'object' || !Array.isArray(s.values))
            continue;
        const values = s.values.map((v) => Number(v)).filter((n) => Number.isFinite(n));
        if (!values.length)
            continue;
        series.push({
            name: String(s.name ?? `Series ${series.length + 1}`),
            values,
            unit: typeof s.unit === 'string' && s.unit.trim() ? s.unit.trim() : undefined,
            color: typeof s.color === 'string' && /^#[0-9a-fA-F]{3,8}$/.test(s.color) ? s.color : undefined,
        });
    }
    if (!series.length)
        return null;
    const maxLen = Math.max(...series.map(s => s.values.length));
    const labels = Array.isArray(obj.labels)
        ? obj.labels.slice(0, maxLen).map((l) => String(l))
        : Array.from({ length: maxLen }, (_, i) => `#${i + 1}`);
    while (labels.length < maxLen)
        labels.push(`#${labels.length + 1}`);
    return {
        type,
        title: typeof obj.title === 'string' ? obj.title : '',
        unit: typeof obj.unit === 'string' ? obj.unit : '',
        labels,
        series,
    };
}
function fmtVal(n, unit = '') {
    const abs = Math.abs(n);
    const num = abs >= 1000000
        ? `${(n / 1000000).toFixed(2)}M`
        : abs >= 10000
            ? `${(n / 1000).toFixed(1)}k`
            : Number.isInteger(n)
                ? String(n)
                : n.toFixed(2).replace(/\.?0+$/, '');
    return unit ? `${num} ${unit}` : num;
}
function inferDimUnit(text, fallback = '') {
    const s = String(text || '');
    if (/\b(?:GiB|GB)\b/i.test(s))
        return 'GiB';
    if (/\b(?:MiB|MB)\b/i.test(s))
        return 'MiB';
    if (/\b(?:KiB|KB)\b/i.test(s))
        return 'KiB';
    if (/\bbytes?\b|字节/i.test(s))
        return 'bytes';
    if (/\b(?:ns\/row|ns)\b/i.test(s))
        return 'ns';
    if (/\bms\b/i.test(s))
        return 'ms';
    if (/\b(?:sec|secs|s)\b/i.test(s))
        return 's';
    if (/\b(?:RSS|MEM|memory)\b|内存/i.test(s))
        return 'mem';
    if (/\bCPU\b|%/i.test(s))
        return '%';
    return fallback;
}
export function renderBarSvg(spec, hidden = new Set()) {
    const active = spec.series.map((s, idx) => ({ s, idx })).filter(x => !hidden.has(x.idx));
    if (!active.length)
        return '';
    // 1. Split mixed-dimension/mixed-unit series (explicit unit OR inferred from series name,
    //    or >20x scale mismatch across series so small metrics are never flattened to 1px).
    const seriesUnits = active.map(x => x.s.unit || inferDimUnit(x.s.name, spec.unit || ''));
    const uniqueSeriesUnits = [...new Set(seriesUnits)];
    const seriesMaxes = active.map(x => Math.max(0, ...x.s.values.map(v => Math.abs(v || 0))));
    const maxS = Math.max(1e-9, ...seriesMaxes);
    const minPosS = Math.min(...seriesMaxes.filter(v => v > 0), maxS);
    const scaleSkew = active.length > 1 && maxS / Math.max(1e-9, minPosS) >= 20;
    if (uniqueSeriesUnits.length > 1 || scaleSkew) {
        const groups = [];
        if (uniqueSeriesUnits.length > 1) {
            for (const u of uniqueSeriesUnits) {
                const items = active.filter((_, i) => seriesUnits[i] === u);
                groups.push({ label: u, items, unit: u });
            }
        }
        else {
            for (const item of active) {
                groups.push({ label: item.s.name, items: [item], unit: item.s.unit || spec.unit || '' });
            }
        }
        return `<div class="rc-subplots">${groups.map(g => {
            const subSpec = { ...spec, unit: g.unit, series: g.items.map(x => x.s) };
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
            const buckets = new Map();
            labels.forEach((_, i) => {
                const d = lblDims[i] || distinctDims[0];
                const arr = buckets.get(d) || [];
                arr.push(i);
                buckets.set(d, arr);
            });
            return `<div class="rc-subplots">${[...buckets.entries()].map(([dim, idxs]) => {
                const subSpec = {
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
function estTextW(s, px = 10.5) {
    let w = 0;
    for (const ch of String(s || '')) {
        w += /[\u2e80-\u9fff\uff00-\uffef]/.test(ch) ? px * 1.02 : px * 0.61;
    }
    return w;
}
/**
 * Automated geometry & overlap linter for rendered chart SVGs.
 * Returns a list of violations (empty array = pass).
 */
export function lintChartSvg(svgHtml) {
    const errs = [];
    const vb = svgHtml.match(/viewBox="0 0 (\d+(?:\.\d+)?) (\d+(?:\.\d+)?)"/);
    if (!vb)
        return ['missing viewBox'];
    const W = Number(vb[1]);
    const H = Number(vb[2]);
    const re = /<text\b([^>]*)>([^<]*)<\/text>/g;
    const xBoxes = [];
    let m;
    while ((m = re.exec(svgHtml)) !== null) {
        const attrs = m[1];
        const text = m[2].replace(/&amp;/g, '&').replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"');
        const xm = attrs.match(/\bx="([^"]+)"/);
        const ym = attrs.match(/\by="([^"]+)"/);
        if (!xm || !ym)
            continue;
        const x = Number(xm[1]);
        const y = Number(ym[1]);
        const anchor = (attrs.match(/text-anchor="([^"]+)"/) || [])[1] || 'start';
        const rotM = attrs.match(/transform="rotate\((-?\d+(?:\.\d+)?)/);
        const rotated = !!rotM;
        const w = estTextW(text, 10.5);
        const h = 12;
        let x1, x2, y1, y2;
        if (rotated) {
            const rad = Math.abs(Number(rotM[1])) * Math.PI / 180;
            const projW = w * Math.cos(rad) + h * Math.sin(rad);
            const projH = w * Math.sin(rad) + h * Math.cos(rad);
            // Rotated -deg with text-anchor="end": extends left and down from (x, y).
            x1 = anchor === 'end' ? x - projW : x;
            x2 = anchor === 'end' ? x + 4 : x + projW;
            y1 = y - h * 0.5;
            y2 = y + projH;
        }
        else {
            x1 = anchor === 'middle' ? x - w / 2 : anchor === 'end' ? x - w : x;
            x2 = anchor === 'middle' ? x + w / 2 : anchor === 'end' ? x : x + w;
            y1 = y - h;
            y2 = y + 2;
        }
        if (x1 < -2)
            errs.push(`label "${text}" clips left edge (${x1.toFixed(1)} < 0)`);
        if (x2 > W + 2)
            errs.push(`label "${text}" clips right edge (${x2.toFixed(1)} > ${W})`);
        if (y2 > H + 2)
            errs.push(`label "${text}" clips bottom edge (${y2.toFixed(1)} > ${H})`);
        if (attrs.includes('rc-x-lbl')) {
            xBoxes.push({ text, x1, x2, y1, y2, rotated, cx: x, cy: y });
        }
    }
    xBoxes.sort((a, b) => a.cx - b.cx);
    for (let i = 1; i < xBoxes.length; i++) {
        const a = xBoxes[i - 1], b = xBoxes[i];
        if (a.rotated && b.rotated) {
            // Parallel slanted labels never collide if their anchor spacing >= perpendicular band (~18px).
            if (b.cx - a.cx < 18) {
                errs.push(`rotated X labels "${a.text}" and "${b.text}" too close (${(b.cx - a.cx).toFixed(1)}px)`);
            }
        }
        else if (a.x2 > b.x1 - 3) {
            errs.push(`X labels "${a.text}" and "${b.text}" overlap (${a.x2.toFixed(1)} > ${b.x1.toFixed(1)})`);
        }
    }
    return errs;
}
function renderSingleBarSvg(spec, colorIndices) {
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
    const maxLabelChars = nGroups <= 3 ? 28 : nGroups <= 5 ? 22 : 16;
    const dispLabels = labels.map(l => (l.length > maxLabelChars ? l.slice(0, maxLabelChars - 1) + '…' : l));
    const maxLabelW = Math.max(24, ...dispLabels.map(l => estTextW(l, 10.5)));
    const minGroupW = Math.max(groupContentW + 20, Math.min(110, maxLabelW + 14));
    const plotW = Math.max(180, Math.min(640, nGroups * minGroupW));
    const groupW = plotW / nGroups;
    const rotateX = maxLabelW > groupW - 8;
    const rotRad = (32 * Math.PI) / 180;
    const firstLabelW = dispLabels.length ? estTextW(dispLabels[0], 10.5) : 0;
    const lastLabelW = dispLabels.length ? estTextW(dispLabels[dispLabels.length - 1], 10.5) : 0;
    const padL = Math.ceil(Math.max(44, maxYTickW + 14, rotateX ? firstLabelW * Math.cos(rotRad) + 12 - groupW / 2 : firstLabelW / 2 + 8 - groupW / 2));
    const padR = Math.ceil(Math.max(14, rotateX ? 14 : lastLabelW / 2 + 8 - groupW / 2));
    const padT = 14;
    const padB = rotateX ? Math.min(124, Math.ceil(maxLabelW * Math.sin(rotRad) + 32)) : 32;
    const plotH = 142;
    const H = padT + plotH + padB;
    const W = Math.round(padL + plotW + padR);
    const effBarW = Math.max(8, Math.min(barW, (groupW - 12 - barGap * (nSeries - 1)) / nSeries));
    const grid = [0, 0.25, 0.5, 0.75, 1].map((f, idx) => {
        const y = padT + plotH * (1 - f);
        return `<line x1="${padL}" y1="${y.toFixed(1)}" x2="${W - padR}" y2="${y.toFixed(1)}" class="rc-grid"/>` +
            `<text x="${padL - 6}" y="${(y + 4).toFixed(1)}" class="rc-axis" text-anchor="end">${esc(yTicks[idx])}</text>`;
    }).join('');
    const bars = [];
    for (let i = 0; i < labels.length; i++) {
        const colX = padL + i * groupW;
        const gx = colX + (groupW - (nSeries * effBarW + (nSeries - 1) * barGap)) / 2;
        const items = [];
        const groupBars = [];
        active.forEach(({ s, idx }, si) => {
            const v = s.values[i] ?? 0;
            const h = Math.max(1.5, (Math.max(0, v) / yMax) * plotH);
            const x = gx + si * (effBarW + barGap);
            const y = padT + plotH - h;
            const color = s.color || PALETTE[idx % PALETTE.length];
            const valStr = fmtVal(v, s.unit || spec.unit);
            items.push({ n: s.name, v: valStr, c: color });
            groupBars.push(`<rect x="${x.toFixed(1)}" y="${y.toFixed(1)}" width="${effBarW.toFixed(1)}" height="${h.toFixed(1)}" rx="3" fill="${color}" class="rc-bar"/>`);
        });
        const tip = `${labels[i]} · ${items.map(it => `${it.n}: ${it.v}`).join(' · ')}`;
        bars.push(`<g class="rc-bar-col">` +
            `<rect x="${colX.toFixed(1)}" y="${padT}" width="${groupW.toFixed(1)}" height="${plotH}" rx="4" class="rc-col-hl"/>` +
            groupBars.join('') +
            `<rect x="${colX.toFixed(1)}" y="${padT}" width="${groupW.toFixed(1)}" height="${plotH}" fill="transparent" class="rc-col-hit" data-rc-tip="${esc(tip)}" data-rc-lbl="${esc(labels[i])}" data-rc-items="${esc(JSON.stringify(items))}"><title>${esc(tip)}</title></rect>` +
            `</g>`);
        const lx = colX + groupW / 2;
        const lbl = dispLabels[i];
        if (rotateX) {
            const ly = padT + plotH + 14;
            bars.push(`<text x="${lx.toFixed(1)}" y="${ly.toFixed(1)}" class="rc-axis rc-x-lbl" text-anchor="end" transform="rotate(-32 ${lx.toFixed(1)} ${ly.toFixed(1)})">${esc(lbl)}</text>`);
        }
        else {
            bars.push(`<text x="${lx.toFixed(1)}" y="${(padT + plotH + 18).toFixed(1)}" class="rc-axis rc-x-lbl" text-anchor="middle">${esc(lbl)}</text>`);
        }
    }
    return `<svg viewBox="0 0 ${W} ${H}" width="${W}" height="${H}" style="max-width:${W}px" class="rc-svg" role="img" aria-label="${esc(spec.title || 'Bar chart')}">${grid}${bars.join('')}</svg>`;
}
export function renderLineSvg(spec, hidden = new Set()) {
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
    const maxLabelChars = shownIdx.length <= 4 ? 24 : 16;
    const dispLabels = labels.map(l => (l.length > maxLabelChars ? l.slice(0, maxLabelChars - 1) + '…' : l));
    let minStepPx = plotW;
    for (let k = 1; k < shownIdx.length; k++) {
        const dx = ((shownIdx[k] - shownIdx[k - 1]) / (n - 1)) * plotW;
        if (dx < minStepPx)
            minStepPx = dx;
    }
    const maxShownW = Math.max(20, ...shownIdx.map(i => estTextW(dispLabels[i] || '', 10.5)));
    const rotateX = maxShownW > minStepPx - 8;
    const rotRad = (32 * Math.PI) / 180;
    const firstW = shownIdx.length ? estTextW(dispLabels[shownIdx[0]] || '', 10.5) : 0;
    const lastW = shownIdx.length ? estTextW(dispLabels[shownIdx[shownIdx.length - 1]] || '', 10.5) : 0;
    const padL = Math.ceil(Math.max(46, maxYTickW + 14, rotateX ? firstW * Math.cos(rotRad) + 12 : firstW / 2 + 8));
    const padR = Math.ceil(Math.max(14, rotateX ? 14 : lastW / 2 + 8));
    const padT = 14;
    const padB = rotateX ? Math.min(124, Math.ceil(maxShownW * Math.sin(rotRad) + 32)) : 32;
    const plotH = 142;
    const H = padT + plotH + padB;
    const W = Math.round(padL + plotW + padR);
    const grid = [0, 0.25, 0.5, 0.75, 1].map((f, idx) => {
        const y = padT + plotH * (1 - f);
        return `<line x1="${padL}" y1="${y.toFixed(1)}" x2="${W - padR}" y2="${y.toFixed(1)}" class="rc-grid"/>` +
            `<text x="${padL - 8}" y="${(y + 4).toFixed(1)}" class="rc-axis" text-anchor="end">${esc(yTicks[idx])}</text>`;
    }).join('');
    const paths = [];
    const colPts = Array.from({ length: labels.length }, () => []);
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
    const cols = [];
    for (let i = 0; i < labels.length; i++) {
        const x = padL + (i / (n - 1)) * plotW;
        const hitX = Math.max(padL, x - sliceW / 2);
        const hitW = Math.min(W - padR, x + sliceW / 2) - hitX;
        const entries = colPts[i] || [];
        const items = entries.map(e => ({ n: e.name, v: e.val, c: e.color }));
        const tip = `${labels[i]} · ${items.map(it => `${it.n}: ${it.v}`).join(' · ')}`;
        const dots = entries.map(e => `<circle cx="${x.toFixed(1)}" cy="${e.y.toFixed(1)}" r="3.6" fill="${e.color}" stroke="var(--surface)" stroke-width="1.5" class="rc-pt"/>`).join('');
        cols.push(`<g class="rc-x-col">` +
            `<line x1="${x.toFixed(1)}" y1="${padT}" x2="${x.toFixed(1)}" y2="${padT + plotH}" class="rc-crosshair"/>` +
            dots +
            `<rect x="${hitX.toFixed(1)}" y="${padT}" width="${Math.max(12, hitW).toFixed(1)}" height="${plotH}" fill="transparent" class="rc-col-hit" data-rc-tip="${esc(tip)}" data-rc-lbl="${esc(labels[i])}" data-rc-items="${esc(JSON.stringify(items))}"><title>${esc(tip)}</title></rect>` +
            `</g>`);
    }
    const xLabels = shownIdx.map(i => {
        const x = padL + (i / (n - 1)) * plotW;
        const lbl = dispLabels[i] || '';
        if (rotateX) {
            const ly = padT + plotH + 14;
            return `<text x="${x.toFixed(1)}" y="${ly.toFixed(1)}" class="rc-axis rc-x-lbl" text-anchor="end" transform="rotate(-32 ${x.toFixed(1)} ${ly.toFixed(1)})">${esc(lbl)}</text>`;
        }
        return `<text x="${x.toFixed(1)}" y="${(padT + plotH + 18).toFixed(1)}" class="rc-axis rc-x-lbl" text-anchor="middle">${esc(lbl)}</text>`;
    }).join('');
    return `<svg viewBox="0 0 ${W} ${H}" width="${W}" height="${H}" style="max-width:${W}px" class="rc-svg" role="img" aria-label="${esc(spec.title || 'Line chart')}">${grid}${paths.join('')}${cols.join('')}${xLabels}</svg>`;
}
export function renderStatCards(spec) {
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
export function renderDataTable(spec) {
    const labels = spec.labels || [];
    const head = `<tr><th>Metric</th>${spec.series.map(s => `<th>${esc(s.name)}</th>`).join('')}</tr>`;
    const body = labels.map((l, i) => `<tr><td>${esc(l)}</td>${spec.series.map(s => `<td>${esc(fmtVal(s.values[i] ?? 0, s.unit || spec.unit))}</td>`).join('')}</tr>`).join('');
    return `<div class="md-table"><table><thead>${head}</thead><tbody>${body}</tbody></table></div>`;
}
/** Render a complete interactive chart card for a fenced ```relay-chart block. */
export function renderChartCard(raw) {
    const spec = parseChartSpec(raw);
    if (!spec)
        return null;
    return renderChartFromSpec(spec);
}
/**
 * Runtime self-healing guard for chart SVGs: runs `lintChartSvg()` on every
 * rendered `<svg class="rc-svg">` and expands `viewBox` (width/height) if any
 * axis label clips the bottom or right edge so users never see clipped charts.
 */
export function healChartSvg(svg) {
    const errs = lintChartSvg(svg);
    if (!errs.length)
        return { svg, healed: false, errors: [] };
    const vb = svg.match(/viewBox="0 0 (\d+(?:\.\d+)?) (\d+(?:\.\d+)?)"/);
    if (!vb)
        return { svg, healed: false, errors: errs };
    let W = Number(vb[1]);
    let H = Number(vb[2]);
    let changed = false;
    for (const e of errs) {
        const bm = /clips bottom edge \((\d+(?:\.\d+)?) > (\d+(?:\.\d+)?)\)/.exec(e);
        if (bm) {
            const needH = Math.ceil(Number(bm[1]) + 10);
            if (needH > H) {
                H = needH;
                changed = true;
            }
        }
        const rm = /clips right edge \((\d+(?:\.\d+)?) > (\d+(?:\.\d+)?)\)/.exec(e);
        if (rm) {
            const needW = Math.ceil(Number(rm[1]) + 12);
            if (needW > W) {
                W = needW;
                changed = true;
            }
        }
    }
    if (!changed)
        return { svg, healed: false, errors: errs };
    const healedSvg = svg
        .replace(/viewBox="0 0 \d+(?:\.\d+)? \d+(?:\.\d+)?"/, `viewBox="0 0 ${W} ${H}"`)
        .replace(/style="max-width:\d+px"/, `style="max-width:${W}px"`);
    return { svg: healedSvg, healed: true, errors: lintChartSvg(healedSvg) };
}
function healAllChartSvgs(html) {
    return html.replace(/<svg\b[^>]*class="rc-svg"[\s\S]*?<\/svg>/g, (m) => healChartSvg(m).svg);
}
function renderChartFromSpec(spec) {
    const id = `rc-${++chartSeq}`;
    chartStore.set(id, spec);
    if (chartStore.size > 200) {
        const first = chartStore.keys().next().value;
        if (first)
            chartStore.delete(first);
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
function stripMdCell(s) {
    return String(s ?? '').replace(/[*_`~]/g, '').replace(/<[^>]+>/g, '').trim();
}
function parseCellNumber(s) {
    const clean = stripMdCell(s).replace(/,/g, '');
    const m = clean.match(/^(-?\d+(?:\.\d+)?)\s*(%|ms|s|us|ns\/row|ns|KiB|MiB|GiB|KB|MB|GB|B|x|X)?$/);
    if (!m)
        return null;
    const value = Number(m[1]);
    if (!Number.isFinite(value))
        return null;
    return { value, unit: m[2] || '' };
}
/** Detect numeric Markdown comparison tables and derive a ChartSpec automatically. */
export function tableToChartSpec(header, rows) {
    if (!header || header.length < 2 || !rows || rows.length < 2)
        return null;
    const labels = rows.map(r => stripMdCell(r[0] || '') || '#');
    const series = [];
    let detectedUnit = '';
    for (let col = 1; col < header.length; col++) {
        const parsed = rows.map(r => parseCellNumber(r[col] || ''));
        const numericCount = parsed.filter(Boolean).length;
        if (numericCount < 2 || numericCount < Math.ceil(rows.length * 0.6))
            continue;
        const unit = parsed.find(Boolean)?.unit || '';
        if (!detectedUnit && unit)
            detectedUnit = unit;
        series.push({
            name: stripMdCell(header[col] || `Col ${col}`),
            values: parsed.map(p => p ? p.value : 0),
            unit,
        });
    }
    if (!series.length)
        return null;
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
export function autoChartButtonForTable(header, rows) {
    const spec = tableToChartSpec(header, rows);
    if (!spec)
        return '';
    const id = `rc-${++chartSeq}`;
    chartStore.set(id, spec);
    if (chartStore.size > 200) {
        const first = chartStore.keys().next().value;
        if (first)
            chartStore.delete(first);
    }
    return `<button type="button" class="rc-auto-btn" data-rc-expand="${esc(id)}" title="Visualize this comparison table as an interactive chart">Chart</button>`;
}
/** Render a stored ChartSpec by id (used by auto-detected Markdown table toggle). */
export function renderStoredChart(id) {
    const spec = chartStore.get(id);
    return spec ? renderChartFromSpec(spec) : '';
}
