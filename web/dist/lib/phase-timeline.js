import { esc } from './text.js?v=6600c36b';
const round1 = (v) => Math.round(v * 10) / 10;
export function fmtPhaseSec(v) {
    const n = Number(v);
    if (!Number.isFinite(n))
        return '0';
    const r = round1(n);
    return Object.is(r, -0) ? '0' : String(r);
}
const PHASE_TOP_KEYS = new Set(['title', 'run', 'outer_wall_s', 'phases']);
const PHASE_ENTRY_KEYS = new Set(['id', 'start_s', 'end_s', 'wall_s', 'exit', 'parent']);
function strictNum(v) {
    if (typeof v === 'number')
        return v;
    if (typeof v === 'string' && v.trim() !== '')
        return Number(v);
    return NaN;
}
/** Parse a `relay-phases` JSON payload. Strict: unknown keys, malformed
 * values, duplicate ids, and parent cycles are rejected so no supplied field
 * is silently altered. Returns null on invalid JSON or shape. */
export function parsePhaseTimeline(raw) {
    let value;
    try {
        value = JSON.parse(String(raw ?? '').trim());
    }
    catch {
        return null;
    }
    if (!value || typeof value !== 'object' || Array.isArray(value))
        return null;
    if (Object.keys(value).some(k => !PHASE_TOP_KEYS.has(k)))
        return null;
    if (value.title !== undefined && (typeof value.title !== 'string' || value.title === '' || value.title !== value.title.trim()))
        return null;
    if (value.run !== undefined && (typeof value.run !== 'string' || value.run !== value.run.trim()))
        return null;
    if (value.outer_wall_s !== undefined) {
        const outer = strictNum(value.outer_wall_s);
        if (!Number.isFinite(outer) || outer <= 0)
            return null;
    }
    if (!Array.isArray(value.phases) || !value.phases.length)
        return null;
    const phases = [];
    const ids = new Set();
    const parentById = new Map();
    for (const item of value.phases) {
        if (!item || typeof item !== 'object' || Array.isArray(item))
            return null;
        if (Object.keys(item).some(k => !PHASE_ENTRY_KEYS.has(k)))
            return null;
        if (typeof item.id !== 'string' || item.id === '' || item.id !== item.id.trim())
            return null;
        if (ids.has(item.id))
            return null;
        ids.add(item.id);
        const start = strictNum(item.start_s);
        const end = strictNum(item.end_s);
        if (!Number.isFinite(start) || !Number.isFinite(end) || start < 0 || end < start)
            return null;
        let wall = end - start;
        if (item.wall_s !== undefined) {
            const wallRaw = strictNum(item.wall_s);
            if (!Number.isFinite(wallRaw) || wallRaw < 0)
                return null;
            wall = wallRaw;
        }
        let exit = 0;
        if (item.exit !== undefined) {
            const exitRaw = strictNum(item.exit);
            if (!Number.isInteger(exitRaw))
                return null;
            exit = exitRaw;
        }
        let parent = null;
        if (item.parent !== undefined && item.parent !== null) {
            if (typeof item.parent !== 'string' || item.parent === '' || item.parent !== item.parent.trim())
                return null;
            parent = item.parent;
        }
        parentById.set(item.id, parent);
        phases.push({ id: item.id, start_s: start, end_s: end, wall_s: wall, exit, parent });
    }
    for (const p of phases) {
        let cur = p.parent;
        const seen = new Set([p.id]);
        while (cur && ids.has(cur)) {
            if (seen.has(cur))
                return null;
            seen.add(cur);
            cur = parentById.get(cur) ?? null;
        }
    }
    const maxEnd = Math.max(...phases.map(p => p.end_s));
    const outer = value.outer_wall_s !== undefined ? strictNum(value.outer_wall_s) : (maxEnd > 0 ? maxEnd : 1);
    if (outer < maxEnd)
        return null;
    const title = value.title !== undefined ? value.title : 'Phase timeline';
    const run = value.run !== undefined ? value.run : '';
    return { title, run, outer_wall_s: outer, phases };
}
/** True when raw JSON is a valid relay-phases payload that parses losslessly. */
export function isPhaseTimelinePayload(raw) {
    return parsePhaseTimeline(raw) !== null;
}
/**
 * Compute the distributed phase layout:
 * - top-level phases (parent null / dangling) get overlap lanes sorted by start_s
 * - nested children inherit their root lane and group under their direct parent
 * - active = sum(top-level wall_s); union span = merged top-level interval length
 * - overlap = active - union span; lanes = max concurrency
 */
export function computePhaseLayout(data) {
    const byId = new Map();
    const orderOf = new Map();
    data.phases.forEach((p, i) => {
        if (!byId.has(p.id))
            byId.set(p.id, p);
        if (!orderOf.has(p.id))
            orderOf.set(p.id, i);
    });
    const nestedFlag = new Map();
    for (const p of data.phases) {
        let nested = false;
        if (p.parent && p.parent !== p.id && byId.has(p.parent)) {
            const seen = new Set([p.id]);
            let cur = p.parent;
            while (cur) {
                if (seen.has(cur)) {
                    nested = false;
                    break;
                }
                seen.add(cur);
                const par = byId.get(cur);
                if (!par) {
                    nested = true;
                    break;
                }
                if (!par.parent || par.parent === par.id || !byId.has(par.parent)) {
                    nested = true;
                    break;
                }
                cur = par.parent;
            }
        }
        if (!nestedFlag.has(p.id))
            nestedFlag.set(p.id, nested);
    }
    const nodeOf = (p, lane, nested, rootId) => ({
        ...p,
        lane,
        nested,
        rootId,
        isError: p.exit !== 0,
        zero: p.wall_s <= 0,
        order: orderOf.get(p.id) ?? 0,
    });
    const topRaw = data.phases.filter(p => !nestedFlag.get(p.id));
    topRaw.sort((a, b) => (a.start_s - b.start_s) || (a.end_s - b.end_s) || ((orderOf.get(a.id) ?? 0) - (orderOf.get(b.id) ?? 0)));
    const laneEnds = [];
    const topPhases = [];
    for (const p of topRaw) {
        let lane = -1;
        for (let l = 0; l < laneEnds.length; l++) {
            if (p.start_s >= laneEnds[l]) {
                lane = l;
                break;
            }
        }
        if (lane < 0) {
            lane = laneEnds.length;
            laneEnds.push(p.end_s);
        }
        else {
            laneEnds[lane] = Math.max(laneEnds[lane], p.end_s);
        }
        topPhases.push(nodeOf(p, lane, false, p.id));
    }
    // Display lane order: the lane whose first phase starts earliest (and, on a
    // start tie, runs longest) becomes L1. Greedy first-fit otherwise puts a
    // zero-duration phase at the same start ahead of the main phase, leaving L1
    // almost empty and pushing product-compilation down to L2 (cold products CI).
    if (laneEnds.length > 1) {
        const firstOf = new Map();
        for (const n of topPhases) {
            const cur = firstOf.get(n.lane);
            if (!cur || n.start_s < cur.start_s || (n.start_s === cur.start_s && n.end_s > cur.end_s))
                firstOf.set(n.lane, n);
        }
        const order = Array.from({ length: laneEnds.length }, (_, i) => i).sort((a, b) => {
            const fa = firstOf.get(a);
            const fb = firstOf.get(b);
            return (fa.start_s - fb.start_s) || (fb.end_s - fa.end_s) || (a - b);
        });
        const remap = new Map();
        order.forEach((oldLane, newLane) => remap.set(oldLane, newLane));
        for (const n of topPhases)
            n.lane = remap.get(n.lane) ?? n.lane;
        // Re-pack in display-lane priority so serial phases return to the main
        // lane instead of staying in the lane polluted by the same-start ticks.
        // Index-keyed so duplicate phase ids never collapse onto one lane.
        const priority = topPhases.map(n => n.lane);
        const ordered = topRaw.map((p, i) => ({ p, i })).sort((a, b) => (a.p.start_s - b.p.start_s)
            || ((priority[a.i] ?? 0) - (priority[b.i] ?? 0))
            || (a.i - b.i));
        const packedEnds = [];
        const packedLane = [];
        for (const { p, i } of ordered) {
            let lane = -1;
            for (let l = 0; l < packedEnds.length; l++) {
                if (p.start_s >= packedEnds[l]) {
                    lane = l;
                    break;
                }
            }
            if (lane < 0) {
                lane = packedEnds.length;
                packedEnds.push(p.end_s);
            }
            else {
                packedEnds[lane] = Math.max(packedEnds[lane], p.end_s);
            }
            packedLane[i] = lane;
        }
        topPhases.forEach((n, i) => { n.lane = packedLane[i] ?? n.lane; });
        laneEnds.length = 0;
        laneEnds.push(...packedEnds);
    }
    const topById = new Map(topPhases.map(n => [n.id, n]));
    const rootOf = (p) => {
        let cur = p;
        const seen = new Set();
        while (cur.parent && cur.parent !== cur.id && byId.has(cur.parent) && !seen.has(cur.id)) {
            seen.add(cur.id);
            const par = byId.get(cur.parent);
            if (!nestedFlag.get(par.id))
                return par;
            cur = par;
        }
        return cur;
    };
    const rootOrder = new Map();
    [...topPhases]
        .sort((a, b) => (a.lane - b.lane) || (a.start_s - b.start_s) || (a.order - b.order))
        .forEach((n, i) => rootOrder.set(n.id, i));
    const nestedRaw = data.phases.filter(p => nestedFlag.get(p.id));
    nestedRaw.sort((a, b) => {
        const ra = rootOf(a);
        const rb = rootOf(b);
        return ((rootOrder.get(ra.id) ?? 0) - (rootOrder.get(rb.id) ?? 0))
            || (a.start_s - b.start_s)
            || ((orderOf.get(a.id) ?? 0) - (orderOf.get(b.id) ?? 0));
    });
    const nestedPhases = [];
    const childrenByParent = new Map();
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
        .map(p => [p.start_s, p.end_s])
        .sort((a, b) => (a[0] - b[0]) || (a[1] - b[1]));
    let rawUnion = 0;
    let curStart = NaN;
    let curEnd = NaN;
    for (const [s, e] of intervals) {
        if (!Number.isFinite(curStart)) {
            curStart = s;
            curEnd = e;
            continue;
        }
        if (s <= curEnd) {
            if (e > curEnd)
                curEnd = e;
        }
        else {
            rawUnion += curEnd - curStart;
            curStart = s;
            curEnd = e;
        }
    }
    if (Number.isFinite(curStart))
        rawUnion += curEnd - curStart;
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
function pctNum(v) {
    return String(Math.round(v * 100) / 100);
}
/** Bars narrower than this percentage hide their inline label and rely on hover/focus + the phase list. */
const NARROW_BAR_PCT = 5;
function laneNote(lane, lanes) {
    return `Concurrent execution lane ${lane + 1} of ${lanes}: phases in the same lane run one after another; phases in different lanes overlap in wall time.`;
}
function phaseTipJson(n, lanes, startTxt, endTxt, wallTxt) {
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
function phaseBarHtml(n, outerWall, lanes, isChild) {
    const outer = outerWall > 0 ? outerWall : 1;
    const start = Math.max(0, Math.min(outer, n.start_s));
    const end = Math.max(start, Math.min(outer, n.end_s));
    const left = (start / outer) * 100;
    const width = ((end - start) / outer) * 100;
    const narrow = width < NARROW_BAR_PCT;
    const leftCss = narrow ? `min(${pctNum(left)}%, calc(100% - 2px))` : `${pctNum(left)}%`;
    const startTxt = fmtPhaseSec(n.start_s);
    const endTxt = fmtPhaseSec(n.end_s);
    const wallTxt = fmtPhaseSec(n.wall_s);
    const parentTxt = n.parent || 'none';
    const tooltip = `[${startTxt}->${endTxt}] · ${wallTxt}s · exit ${n.exit} · lane ${n.lane + 1} · parent ${parentTxt}`;
    const exitTxt = n.isError ? ` · exit ${n.exit}` : '';
    const barText = `${n.id} · ${wallTxt}s${exitTxt}`;
    const cls = ['pt-bar', isChild ? 'pt-child' : '', n.isError ? 'pt-err' : '', n.zero ? 'pt-zero' : '', narrow ? 'pt-narrow' : '']
        .filter(Boolean).join(' ');
    const tip = phaseTipJson(n, lanes, startTxt, endTxt, wallTxt);
    return `<span class="${cls}" style="left:${leftCss};width:${pctNum(width)}%"` +
        ` data-phase-id="${esc(n.id)}" data-phase-lane="${n.lane}" data-phase-start="${startTxt}"` +
        ` data-phase-end="${endTxt}" data-phase-wall="${wallTxt}" data-phase-parent="${esc(n.parent ?? '')}"` +
        ` data-phase-exit="${n.exit}" tabindex="0" role="img"` +
        ` data-pt-tip="${esc(tip)}" aria-label="${esc(barText + ' · ' + tooltip)}">` +
        `<span class="pt-bar-txt">${esc(barText)}</span></span>`;
}
/** Transparent track-relative hover target for a narrow bar, clamped to the
 * midpoint between neighbors so adjacent hit boxes never overlap. */
function phaseHitHtml(n, outerWall, lanes, prevBound, nextBound) {
    const outer = outerWall > 0 ? outerWall : 1;
    const start = Math.max(0, Math.min(outer, n.start_s));
    const end = Math.max(start, Math.min(outer, n.end_s));
    const width = ((end - start) / outer) * 100;
    if (width >= NARROW_BAR_PCT)
        return '';
    const center = (((start + end) / 2) / outer) * 100;
    const half = Math.max(width / 2, 0.75);
    const prevPct = Math.max(0, Math.min(100, (prevBound / outer) * 100));
    const nextPct = Math.max(0, Math.min(100, (nextBound / outer) * 100));
    let lo = Math.max(prevPct, center - half);
    let hi = Math.min(nextPct, center + half);
    if (hi <= lo) {
        lo = Math.max(0, Math.min(100, center - half));
        hi = Math.min(100, Math.max(0, center + half));
    }
    if (hi <= lo)
        return '';
    const tip = phaseTipJson(n, lanes, fmtPhaseSec(n.start_s), fmtPhaseSec(n.end_s), fmtPhaseSec(n.wall_s));
    return `<span class="pt-hit" aria-hidden="true" style="left:${pctNum(lo)}%;width:${pctNum(hi - lo)}%" data-pt-tip="${esc(tip)}"></span>`;
}
/** Render a `relay-phases` JSON block as a distributed phase timeline card. */
export function renderPhaseTimeline(raw) {
    const data = parsePhaseTimeline(raw);
    if (!data)
        return null;
    const layout = computePhaseLayout(data);
    const { outerWall, lanes, active, overlap, topPhases, nestedPhases } = layout;
    const outerTxt = fmtPhaseSec(outerWall);
    const laneWord = lanes === 1 ? 'lane' : 'lanes';
    const meta = `outer ${outerTxt}s · ${lanes} ${laneWord} · active ${fmtPhaseSec(active)}s · overlap ${fmtPhaseSec(overlap)}s`;
    const metaTitle = 'outer = job wall time · active = sum of top-level phase wall time · overlap = active − merged top-level phase span';
    const laneIds = Array.from({ length: Math.max(1, lanes) }, (_, i) => i);
    const laneRows = laneIds.map(lane => {
        const laneNodes = topPhases.filter(n => n.lane === lane)
            .sort((a, b) => (a.start_s - b.start_s) || (a.order - b.order));
        const bars = laneNodes.map((n, i) => {
            const prevEnd = i > 0 ? laneNodes[i - 1].end_s : 0;
            const nextStart = i + 1 < laneNodes.length ? laneNodes[i + 1].start_s : outerWall;
            const prevBound = i > 0 ? (prevEnd + n.start_s) / 2 : 0;
            const nextBound = i + 1 < laneNodes.length ? (n.end_s + nextStart) / 2 : outerWall;
            return phaseHitHtml(n, outerWall, lanes, prevBound, nextBound) + phaseBarHtml(n, outerWall, lanes, false);
        }).join('');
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
            `<div class="pt-track">${phaseHitHtml(n, outerWall, lanes, 0, outerWall)}${phaseBarHtml(n, outerWall, lanes, true)}</div></div>`;
    }).join('');
    const runLine = data.run ? `<div class="pt-run">run ${esc(data.run)}</div>` : '';
    const legend = lanes > 1
        ? `L1–L${lanes} = concurrent execution lanes · same lane runs serially · different lanes overlap in wall time`
        : `L1 = single serial lane · no overlapping top-level phases`;
    const legendHtml = `<div class="pt-legend" data-pt-legend="1">${esc(legend)}${nestedPhases.length ? ' · ↳ = nested child phase' : ''}</div>`;
    const detailNodes = [...topPhases, ...nestedPhases].sort((a, b) => (a.lane - b.lane) || (a.start_s - b.start_s) || (a.order - b.order));
    const detailRows = detailNodes.map(n => {
        const wallTxt = fmtPhaseSec(n.wall_s);
        const exitTxt = n.isError ? `exit ${n.exit}` : 'exit 0';
        const spanTxt = `${fmtPhaseSec(n.start_s)}s → ${fmtPhaseSec(n.end_s)}s`;
        const tip = phaseTipJson(n, lanes, fmtPhaseSec(n.start_s), fmtPhaseSec(n.end_s), wallTxt);
        return `<div data-pt-tip="${esc(tip)}" class="pt-list-row${n.nested ? ' pt-list-child' : ''}${n.isError ? ' pt-list-err' : ''}" data-phase-ref="${esc(n.id)}">` +
            `<span class="pt-list-id" title="${esc(n.id)}">${n.nested ? '↳ ' : ''}${esc(n.id)}</span>` +
            `<span class="pt-list-lane">L${n.lane + 1}</span>` +
            `<span class="pt-list-span">${esc(spanTxt)}</span>` +
            `<span class="pt-list-wall">${esc(wallTxt)}s</span>` +
            `<span class="pt-list-exit">${esc(exitTxt)}</span>` +
            `<span class="pt-list-parent" title="${esc(n.parent || 'none')}">${esc(n.parent || 'none')}</span>` +
            `</div>`;
    }).join('');
    const detailsHtml = detailNodes.length
        ? `<details class="pt-details"><summary>All phases (${detailNodes.length})</summary><div class="pt-list">${detailRows}</div></details>`
        : '';
    return `<section class="phase-timeline" data-phase-timeline="1" data-phase-lanes="${lanes}"` +
        ` data-phase-outer-wall="${outerTxt}" data-phase-active="${fmtPhaseSec(active)}"` +
        ` data-phase-overlap="${fmtPhaseSec(overlap)}" aria-label="Phase timeline">` +
        `<div class="pt-head"><span class="pt-title">${esc(data.title)}</span><span class="pt-meta" title="${esc(metaTitle)}">${esc(meta)}</span></div>` +
        legendHtml +
        runLine +
        `<div class="pt-axis"><span>0s</span><span>${fmtPhaseSec(outerWall / 2)}s</span><span>${outerTxt}s</span></div>` +
        `<div class="pt-lanes">${laneRows}</div>` +
        (childRows ? `<div class="pt-children">${childRows}</div>` : '') +
        detailsHtml +
        `</section>`;
}
