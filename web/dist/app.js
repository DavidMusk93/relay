import { esc, initials, utf8Bytes, relTime, hue, oneLine, plainTitle, clip } from './lib/text.js?v=6600c36b';
import { fmtBody, mdBlock, mdInline, codeStore, renderDiff, extractMdPaths, setRenderLintObserver, setAutoUiMetricsObserver, testSummaryChart } from './lib/markdown.js?v=f3ca5a3e';
import { parseReport, reportParts, isTimeout, parseRelayNotes, suggestReviewer, splitPatchByFile } from './lib/report.js?v=1f7ab1f5';
import { getChartSpec, renderChartBody, defaultChartKind, renderDataTable, renderStoredChart } from './lib/charts.js?v=33e4afd1';
import { parseProgress, merge, parseEvents, phaseOf, signalBars, summarizeActivity, buildTraceTimeline, summarizeTraceSpan, traceGanttHtml, traceSpanLabel, traceLaneChip, formatSpanDuration, buildLineageTimeline, lineageFlowHtml, lineageEdgeRelation } from './lib/trace.js?v=5f62abd0';
import { cleanTargets, subjectOf, handoffChainLabel, queueAgentDisplay, selectVisibleReplies, progressStructKey, extractSubJobThread, expandActiveJobs, buildTaskGraph, computeBusEdges, computeAdaptiveRunBodyHeight, shouldRenderRunOutput, RUN_LAZY_INITIAL, RUN_LAZY_STEP, computeRunWindowStart, resolveDispatchDuplex, isInternalNoiseMessage, filterSignalThreads, signalToggleLabel, summarizeTaskBoardCard, computeAgentWorkingSlots, latestNewsId, selectAttentionItems, NavHistory } from './lib/view.js?v=5da3895c';
import { RelayBrowserCache, mergeMessagesWithCache, mergeStateDelta } from './lib/cache.js?v=25773e57';
import { UxTelemetry, AutoUiMetrics } from './lib/telemetry.js?v=181d4a31';
import { extractAutoTodos, mergeTrackedTodos, detectPendingContinuation, selectTodoMessages } from './lib/todo.js?v=4b519b8d';
import { applyMarkdownAction, compareSortText, markdownTableText } from './lib/interact.js?v=162a24eb';
import { planOrderedNotifications, planRaftEventSync, computeCommittedEventCursor, raftEventNotificationTarget, shouldToastInAppCompletion, NOTIFY_JOB_COOLDOWN_MS, contentClaimLive, prunePersistedClaims, reportSignal, operatorPresent, notificationContentKey } from './lib/notify.js?v=de6515b0';
import { foregroundResume, nextPollDelay } from './lib/poll.js?v=d6337f4a';
import { parseDirectiveNote, renderDirectivePill, resolveEscalationMessageId } from './lib/directives.js?v=14df72cb';
import { composerHistoryKey, normalizeComposerHistory, pushComposerHistory, stepComposerHistory, LIVE_DRAFT_INDEX } from './lib/composer-history.js?v=503115bf';
import { admitPendingImages, alignImageDataUrlMime, composeMessageWithImages, removePendingImage, describeImageRejection, validateImageFileMeta, MAX_MESSAGE_BYTES } from './lib/composer-images.js?v=1b33d895';
import { buildConversationTree, inferAgentGraph } from './lib/dialogue.js?v=c41a47f9';
import { collectPendingApprovals, collectAsyncWakeups, parseTaskBrief, parseSessionContextHealth, renderEvidenceCard } from './lib/operator-view.js?v=5b64b88f';
import { aggregateFeedback, formatFeedbackPayload, buildInterruptRestartBody } from './lib/feedback.js?v=73f749a3';
import { buildMissionDags, renderMissionDagSvg, missionDagKey } from './lib/mission-dag.js?v=fc02b351';
const base = location.pathname.replace(/\/(index\.html)?$/, '').replace(/\/+$/, '');
// DOM lookups are checked by the browser tests; the shell stays loosely typed.
const $ = (id) => document.getElementById(id);
let toastTimer = null;
const toast = msg => {
    const el = $('toast');
    el.textContent = msg;
    el.classList.add('show');
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => el.classList.remove('show'), 2000);
};
function copyText(text, done) {
    const after = () => { if (typeof done === 'function')
        done(); };
    const fallback = () => {
        try {
            const ta = document.createElement('textarea');
            ta.value = text;
            ta.style.position = 'fixed';
            ta.style.opacity = '0';
            document.body.appendChild(ta);
            ta.select();
            document.execCommand('copy');
            ta.remove();
            after();
            // code-lint: allow(taste.swallowed-failure) - clipboard API fallback is best-effort
        }
        catch { /* clipboard unavailable */ }
    };
    if (navigator.clipboard && navigator.clipboard.writeText)
        navigator.clipboard.writeText(text).then(after).catch(fallback);
    else
        fallback();
}
function reportChip(text, status = '') {
    if (!text)
        return '';
    const s = String(status || '').toLowerCase();
    let tone = '';
    if (['error', 'failed', 'failure', 'fail'].includes(s) || /\b(?:fail(?:ed|ure)?|error|timed out|blocked|rejected)\b/i.test(String(text)))
        tone = 'err';
    else if (['timeout', 'stopped', 'partial', 'warn', 'warning'].includes(s) || /\b(?:stopped|partial|timeout|timed out)\b/i.test(String(text)))
        tone = 'warn';
    else if (['ok', 'success', 'succeeded', 'passed', 'done'].includes(s) || /\b(?:passed|succeeded|success|green|verified)\b/i.test(String(text)))
        tone = 'ok';
    const cls = tone ? ` st-${tone}` : '';
    return `<div class="report-status${cls}"${tone ? ` data-tone="${tone}"` : ''}>${esc(text)}</div>`;
}
function reportNotes(notes, id = 0, hasDiff = false, narrative = '') {
    const lines = Array.isArray(notes) ? notes.filter(Boolean) : [];
    if (!lines.length)
        return '';
    const narNorm = String(narrative || '').replace(/\s+/g, ' ').trim();
    const primary = [];
    const secondary = [];
    const rest = [];
    const ctxHealth = parseSessionContextHealth(lines);
    if (ctxHealth) {
        const hTone = ctxHealth.tier === 'healthy' ? 'positive' : ctxHealth.tier === 'heavy' ? 'critical' : ctxHealth.tier === 'warm' ? 'warning' : 'info';
        primary.push(`<span class="meta-pill ctx-health-pill aui-tone-${hTone}" title="Session ${esc(ctxHealth.sessionId)} (${esc(ctxHealth.runner || 'runner')}) · ${ctxHealth.tokensInK}k in (${ctxHealth.budgetPct}% budget) · cache ${ctxHealth.cachePct}% · ${ctxHealth.turns} turns">${esc(ctxHealth.summary)}</span>`);
    }
    for (const raw of lines) {
        const s = String(raw).trim();
        if (/^docs:\s*\d+\s+attached$/i.test(s))
            continue;
        const sm = s.match(/^session:\s*(.+)$/i);
        if (sm) {
            secondary.push(`<span class="meta-pill session-pill" title="Thread-bound persistent session">session · ${esc(sm[1])}</span>`);
            continue;
        }
        const dm = s.match(/^diff:\s*(\d+)\s*file\(s\)\s*\(\+(\d+)\s*-(\d+)\)$/i);
        if (dm) {
            const [, fc, adds, dels] = dm;
            if (hasDiff && id) {
                primary.push(`<button type="button" class="meta-pill diff-pill" data-open-diff="${esc(id)}" title="Open interactive Code Diff drawer">diff · ${esc(fc)} files <span class="add">+${esc(adds)}</span> <span class="del">−${esc(dels)}</span></button>`);
            }
            else {
                primary.push(`<span class="meta-pill diff-pill-static" title="Diff stats">diff · ${esc(fc)} files <span class="add">+${esc(adds)}</span> <span class="del">−${esc(dels)}</span></span>`);
            }
            continue;
        }
        const wr = s.match(/^worktree retained \(([^)]+)\):\s*(.+)$/i);
        if (wr) {
            secondary.push(`<button type="button" class="meta-pill wt-pill" data-copy-path="${esc(wr[2].trim())}" title="Click to copy worktree path">worktree · ${esc(wr[1])} · ${esc(wr[2].trim())}</button>`);
            continue;
        }
        if (/^worktree removed \(clean\)/i.test(s)) {
            secondary.push(`<span class="meta-pill wt-clean">worktree · clean</span>`);
            continue;
        }
        const fm = s.match(/^followup:\s*(.+)$/i);
        if (fm) {
            const cleanFm = fm[1].replace(/\*\*/g, '').trim();
            primary.push(`<span class="meta-pill followup-pill" title="Agent exited with an unfinished successor_id — continue this thread">${esc(cleanFm)}</span>`);
            continue;
        }
        const tg = s.match(/^todo_gate:\s*open\s+(.+?)\s+—\s+(scheduling continuation\s+(\d+)\/(\d+)|continuation budget exhausted.*)$/i);
        if (tg) {
            const sched = !!tg[3];
            const lbl = sched ? `↻ continuation ${tg[3]}/${tg[4]}` : '⚠ continuation budget exhausted';
            primary.push(`<span class="meta-pill continuation-pill${sched ? '' : ' warn'}" title="${esc(s)}">${esc(lbl)} · ${esc(tg[1])}</span>`);
            continue;
        }
        const aw = s.match(/^async wait scheduled\s*(?:\((.+)\))?/i);
        if (aw) {
            primary.push(`<span class="meta-pill wait-pill" title="${esc(s)}">⏳ async wait${aw[1] ? ` · ${esc(aw[1])}` : ''}</span>`);
            continue;
        }
        const dispNote = parseDirectiveNote(s);
        if (dispNote && dispNote.kind === 'dispatch') {
            primary.push(renderDirectivePill(dispNote));
            continue;
        }
        const sch = s.match(/^scheduler:\s*(.+)$/i);
        if (sch) {
            secondary.push(`<span class="meta-pill sched-pill" title="Dispatch load-balancing reroute">scheduler · ${esc(sch[1].trim())}</span>`);
            continue;
        }
        const ctm = s.match(/^contract:\s*(\d+)\/(\d+)\s+closed(?:\s*\(open:\s*([\s\S]*)\))?/i);
        if (ctm) {
            const closedN = Number(ctm[1]);
            const totalN = Number(ctm[2]);
            const allOk = totalN > 0 && closedN >= totalN;
            const cleanOpen = (ctm[3] || '').replace(/\.\.\.\[truncated[^\]]*\]/gi, '').replace(/\)$/, '').trim();
            primary.push(`<span class="meta-pill contract-pill ${allOk ? 'ok' : 'warn'}" title="${esc(cleanOpen ? `Open: ${cleanOpen}` : 'All contract items closed')}">contract · ${esc(closedN)}/${esc(totalN)} closed</span>`);
            continue;
        }
        const gm = s.match(/^gate:\s*(.+)$/i);
        if (gm) {
            const fail = /\bfail/i.test(gm[1]);
            primary.push(`<span class="meta-pill ${fail ? 'lint-fail' : 'lint-ok'}" title="Deterministic execution-path gate">gate · ${esc(gm[1])}</span>`);
            continue;
        }
        const escNote = parseDirectiveNote(s);
        if (escNote) {
            // relay-loop only learns the review message id after the report is posted,
            // so resolve the reply it created to keep the pill jumpable like a dispatch pill.
            const mid = escNote.messageId || resolveEscalationMessageId(Number(id) || 0, escNote.target, state.messages || []);
            primary.push(renderDirectivePill({ ...escNote, messageId: mid }));
            continue;
        }
        const fan = s.match(/^fanout:\s*(.+)$/i);
        if (fan) {
            primary.push(`<span class="meta-pill fanout-pill" title="Parallel fan-out / fan-in join barrier">${esc(fan[1])}</span>`);
            continue;
        }
        const lm = s.match(/^lint:\s*(.+)$/i);
        if (lm) {
            const rawLint = lm[1].trim();
            const fail = /\b(fail|error)\b/i.test(rawLint);
            const cleanLint = rawLint.includes('{"schema_version"')
                ? rawLint.replace(/\s*\(\{.*$/, ' (error)')
                : rawLint;
            primary.push(`<span class="meta-pill ${fail ? 'lint-fail' : 'lint-ok'}" title="${esc(rawLint)}">lint · ${esc(cleanLint)}</span>`);
            continue;
        }
        const tm = s.match(/^tools:\s*nmem=(\d+)\s+cbm=(\d+)\s+grep=(\d+)\s+total=(\d+)/i);
        if (tm) {
            const [, nm, cb, gr, tot] = tm;
            const grepHeavy = Number(gr) >= 4 && Number(nm) === 0 && Number(cb) === 0;
            const pill = `<span class="meta-pill tools-pill${grepHeavy ? ' grep-heavy' : ''}" title="Tool routing breakdown (nmem / codebase-memory-mcp / grep / total)">tools · nmem ${esc(nm)} · cbm ${esc(cb)} · grep ${esc(gr)} / ${esc(tot)}</span>`;
            if (grepHeavy)
                primary.push(pill);
            else
                secondary.push(pill);
            continue;
        }
        const flat = s.replace(/\s+/g, ' ').trim();
        if (flat.length >= 16 && narNorm && narNorm.includes(flat))
            continue;
        if (!rest.includes(s))
            rest.push(s);
    }
    let html = '';
    if (primary.length || secondary.length) {
        // Every note pill is visible by default: these are a small finite set of
        // tags, and hiding them behind a disclosure added interaction with no value.
        html += `<div class="meta-pills">${primary.join('')}${secondary.join('')}</div>`;
    }
    if (rest.length) {
        const kv = rest.map(s => /^([A-Za-z_][A-Za-z0-9_.-]{0,40})\s*[:=]\s*(.+)$/.exec(s));
        if (rest.length >= 2 && kv.filter(Boolean).length >= Math.ceil(rest.length * 0.7)) {
            const rows = rest.map((s, i) => {
                const m = kv[i];
                return m
                    ? `<div class="note-kv-row"><dt>${esc(m[1].replace(/_/g, ' '))}</dt><dd>${mdInline(esc(m[2]))}</dd></div>`
                    : `<div class="note-kv-row"><dt>·</dt><dd>${mdInline(esc(s))}</dd></div>`;
            }).join('');
            html += `<section class="report-notes report-notes-kv" aria-label="Report notes"><div class="report-notes-hd"><span>Notes</span><span class="report-notes-lbl">${rest.length} fields</span></div><dl class="note-kv">${rows}</dl></section>`;
        }
        else {
            const items = rest.map(s => `<li>${mdInline(esc(s))}</li>`).join('');
            html += `<section class="report-notes" aria-label="Report notes"><div class="report-notes-hd"><span>Notes</span><span class="report-notes-lbl">${rest.length} note${rest.length === 1 ? '' : 's'}</span></div><ul class="report-note-list">${items}</ul></section>`;
        }
    }
    return html;
}
function parsedEvents(tr) {
    if (!tr || !tr.lines || !tr.lines.length)
        return [];
    const k = tr.lines.length + '|' + (tr.lines[tr.lines.length - 1] || '');
    if (tr._evKey === k && tr._evs)
        return tr._evs;
    tr._evKey = k;
    tr._evs = parseEvents(tr.lines);
    return tr._evs;
}
function hasExecutionTrace(events) {
    return Array.isArray(events) && events.some(e => e.kind === 'tool' || e.kind === 'diff' || e.kind === 'out' || e.kind === 'warn');
}
function traceNotesPreview(events, narrative) {
    const normNar = String(narrative || '').replace(/\s+/g, ' ').trim();
    const notes = events.filter(e => {
        if (e.kind !== 'text' || !e.lines || !e.lines.length)
            return false;
        const joined = e.lines.join(' ').replace(/\s+/g, ' ').trim();
        if (!joined)
            return false;
        if (normNar && normNar.includes(joined.slice(0, 80)))
            return false;
        return true;
    });
    if (!notes.length)
        return '';
    const renderNote = (e) => {
        const t = e.t !== null ? `<span class="trace-note-t">+${esc(e.t)}s</span>` : '';
        return `<div class="trace-note">${t}<div class="trace-note-body md-mini">${fmtBody(e.lines.join('\n'))}</div></div>`;
    };
    return `<div class="trace-notes">${notes.map(renderNote).join('')}</div>`;
}
function traceSummaryLabel(events) {
    let tools = 0, diffs = 0, texts = 0, warns = 0;
    for (const e of events) {
        if (e.kind === 'tool') {
            tools++;
            if (e.diff && e.diff.length)
                diffs++;
        }
        else if (e.kind === 'diff')
            diffs++;
        else if (e.kind === 'text')
            texts++;
        else if (e.kind === 'warn')
            warns++;
    }
    const parts = [];
    if (tools)
        parts.push(`${tools} ${tools === 1 ? 'tool' : 'tools'}`);
    if (diffs)
        parts.push(`${diffs} ${diffs === 1 ? 'edit' : 'edits'}`);
    if (texts)
        parts.push(`${texts} ${texts === 1 ? 'note' : 'notes'}`);
    if (warns)
        parts.push(`${warns} ${warns === 1 ? 'warn' : 'warns'}`);
    return parts.length ? parts.join(' · ') : `${events.length} ${events.length === 1 ? 'event' : 'events'}`;
}
const reportTraceEvents = new Map();
function reportTrace(trace, id) {
    const lines = Array.isArray(trace) ? trace : String(trace || '').split('\n');
    const events = parseEvents(lines);
    if (!hasExecutionTrace(events))
        return '';
    const numId = Number(id) || 0;
    if (numId) {
        reportTraceEvents.set(numId, events);
        if (reportTraceEvents.size > 1000) {
            const oldest = reportTraceEvents.keys().next().value;
            if (oldest !== undefined)
                reportTraceEvents.delete(oldest);
        }
    }
    const open = reportTraceOpen.has(numId);
    // Collapsed trace bodies are hidden from the reader: keep only the summary
    // and hydrate the event rows lazily when the details opens.
    const bodyHtml = open ? eventsHtml('rt' + id, events, 0) : '';
    return `<details class="report-trace" data-trace-id="${esc(id)}"${open ? ' open' : ''}>` +
        `<summary>execution trace · ${esc(traceSummaryLabel(events))}</summary>` +
        `<div class="report-trace-body"${open ? '' : ' data-trace-lazy="1"'}>${bodyHtml}</div></details>`;
}
function reportFields(raw) {
    return reportParts(raw);
}
function outcomeBar(trace) {
    const lines = Array.isArray(trace) ? trace : String(trace || '').split('\n');
    const events = parseEvents(lines);
    if (!hasExecutionTrace(events))
        return '';
    const s = summarizeActivity(events);
    if (!s.files.length && !s.checks.length)
        return '';
    const files = s.files.slice(0, 6).map(f => {
        const base = f.path.split('/').pop() || f.path;
        const stat = (f.adds || f.dels) ? ` +${f.adds}/−${f.dels}` : '';
        return `<button type="button" class="outcome-file" data-copy-path="${esc(f.path)}" title="Click to copy ${esc(f.path)}">${esc(base)}${esc(stat)}</button>`;
    }).join('');
    const moreFiles = s.files.length > 6 ? `<span class="outcome-more">+${s.files.length - 6}</span>` : '';
    const checks = s.checks.slice(0, 4).map(c => {
        const cls = c.ok === true ? 'ok' : c.ok === false ? 'fail' : '';
        const icon = c.ok === true ? '✓' : c.ok === false ? '✗' : '·';
        return `<span class="outcome-chk ${cls}" title="${esc(c.cmd)}">${icon} ${esc(oneLine(c.cmd, 120))}${c.dur ? ` ${esc(c.dur)}` : ''}</span>`;
    }).join('');
    return `<div class="outcome-bar">${checks}${files}${moreFiles}</div>`;
}
function diffStatBar(adds, dels) {
    const total = Math.max(1, adds + dels);
    const aPct = adds > 0 ? Math.max(10, Math.round((adds / total) * 100)) : 0;
    const dPct = dels > 0 ? Math.max(10, 100 - aPct) : 0;
    return `<span class="diff-stat-bar" aria-hidden="true">${aPct ? `<i class="a" style="width:${aPct}%"></i>` : ''}${dPct ? `<i class="d" style="width:${dPct}%"></i>` : ''}</span>`;
}
function diffCard(diff, id, author = '') {
    if (!diff || !Array.isArray(diff.files) || !diff.files.length)
        return '';
    const reviewer = suggestReviewer(diff.files.map((x) => x.path), author);
    const byFile = splitPatchByFile(diff.patch || '');
    const capCount = diff.files.length === 1 && diff.patch ? 1 : diff.files.filter((x) => byFile.has(x.path)).length;
    const truncBadge = diff.truncated
        ? `<span class="diff-trunc-pill" title="Patch preview is capped at 24 KB">${capCount}/${diff.files.length} hunks</span>`
        : '';
    return `<div class="diff-card">
      <span class="diff-card-stat">
        <strong>${diff.files.length} file${diff.files.length === 1 ? '' : 's'}</strong>
        <span class="add">+${diff.adds || 0}</span>
        <span class="del">−${diff.dels || 0}</span>
        ${diffStatBar(diff.adds || 0, diff.dels || 0)}
        ${truncBadge}
      </span>
      <span class="diff-card-actions">
        <button type="button" class="ghost sm" data-open-diff="${esc(id)}">View Diff</button>
        <button type="button" class="ghost sm" data-request-review="${esc(id)}" data-reviewer="${esc(reviewer)}">Review @${esc(reviewer)}</button>
      </span>
    </div>`;
}
function closeDiffDrawer() {
    const el = document.getElementById('diffOverlay');
    if (el) {
        if (el._onKey)
            document.removeEventListener('keydown', el._onKey);
        el.remove();
    }
    flushTimelineAfterUnhide();
}
function openDiffDrawer(msgId) {
    trackUx('diff_open');
    closeDiffDrawer();
    const msg = (state.messages || []).find((m) => m.id === msgId);
    if (!msg) {
        toast('Report not loaded');
        return;
    }
    const f = reportFields(msg.body);
    const diff = f.diff;
    if (!diff || !diff.files || !diff.files.length) {
        toast('No diff attached to #' + msgId);
        return;
    }
    const notes = parseRelayNotes(f.narrative || '');
    const byFile = splitPatchByFile(diff.patch || '');
    const hasHunk = (path) => byFile.has(path) || (diff.files.length === 1 && !!diff.patch);
    const capturedFiles = diff.files.filter((df) => hasHunk(df.path));
    const reviewer = suggestReviewer(diff.files.map((x) => x.path), msg.from || '');
    let activeFile = (capturedFiles[0] || diff.files[0]).path;
    let onlyCaptured = false;
    let query = '';
    const overlay = document.createElement('div');
    overlay.id = 'diffOverlay';
    overlay.className = 'diff-overlay';
    overlay.onclick = (e) => { if (e.target === overlay)
        closeDiffDrawer(); };
    const truncBadge = diff.truncated
        ? `<span class="diff-trunc-pill" title="Patch preview is capped at 24 KB">${capturedFiles.length}/${diff.files.length} hunks</span>`
        : '';
    overlay.innerHTML = `<div class="diff-drawer" role="dialog" aria-label="Code Diff #${esc(msgId)}">
      <div class="diff-drawer-hd">
        <span class="title">Diff #${esc(msgId)}</span>
        ${msg.from ? `<span class="diff-author">@${esc(msg.from)}</span>` : ''}
        <span class="diff-card-stat">
          <span>${diff.files.length} file${diff.files.length === 1 ? '' : 's'}</span>
          <span class="add">+${diff.adds || 0}</span>
          <span class="del">−${diff.dels || 0}</span>
          ${diffStatBar(diff.adds || 0, diff.dels || 0)}
          ${truncBadge}
        </span>
        <span class="spacer"></span>
        <button type="button" class="ghost sm diff-nav-btn" id="diffPrevBtn" title="Previous file (k)">↑</button>
        <button type="button" class="ghost sm diff-nav-btn" id="diffNextBtn" title="Next file (j)">↓</button>
        <button type="button" class="ghost sm diff-rev-btn" id="diffReqRev">Review @${esc(reviewer)}</button>
        <button type="button" class="ghost sm" id="diffCloseBtn">Close</button>
      </div>
      <div class="diff-mob-tabs" role="tablist">
        <button type="button" class="diff-mob-tab on" data-diff-pane="files">Files (${diff.files.length})</button>
        <button type="button" class="diff-mob-tab" data-diff-pane="code">Code</button>
      </div>
      <div class="diff-drawer-body" data-mob-pane="code">
        <aside class="diff-sidebar">
          <div class="diff-side-ctrl">
            <input type="search" id="diffSearch" class="diff-search" placeholder="Filter files…" autocomplete="off"/>
            <div class="diff-filter-pills">
              <button type="button" class="diff-fp on" data-diff-filter="all">All (${diff.files.length})</button>
              <button type="button" class="diff-fp" data-diff-filter="hunk">Diff (${capturedFiles.length})</button>
            </div>
          </div>
          <div class="diff-files" id="diffFiles"></div>
        </aside>
        <section class="diff-main" id="diffMain"></section>
      </div>
    </div>`;
    const bodyGrid = overlay.querySelector('.diff-drawer-body');
    const setMobPane = (pane) => {
        bodyGrid.setAttribute('data-mob-pane', pane);
        overlay.querySelectorAll('[data-diff-pane]').forEach(b => b.classList.toggle('on', b.getAttribute('data-diff-pane') === pane));
    };
    setMobPane('code');
    const filesEl = overlay.querySelector('#diffFiles');
    const mainEl = overlay.querySelector('#diffMain');
    const searchEl = overlay.querySelector('#diffSearch');
    const visibleFiles = () => diff.files.filter((df) => {
        if (onlyCaptured && !hasHunk(df.path))
            return false;
        if (query && !String(df.path).toLowerCase().includes(query))
            return false;
        return true;
    });
    const renderFiles = () => {
        const list = visibleFiles();
        if (!list.length) {
            filesEl.innerHTML = '<div class="diff-empty-side">No matching files.</div>';
            return;
        }
        filesEl.innerHTML = list.map((df) => {
            const parts = String(df.path).split('/');
            const base = parts.pop() || df.path;
            const dir = parts.join('/');
            const hasNote = notes.has(df.path) || notes.has(base);
            const cap = hasHunk(df.path);
            return `<button type="button" class="diff-file-btn ${df.path === activeFile ? 'on' : ''} ${cap ? '' : 'dim'}" data-df="${esc(df.path)}" title="${esc(df.path)}">
          <span class="diff-file-meta">
            <span class="diff-file-top">${hasNote ? '<span class="note-dot" title="Agent note"></span>' : ''}<span class="nm">${esc(base)}</span></span>
            ${dir ? `<span class="dir">${esc(dir)}</span>` : ''}
          </span>
          <span class="st">${cap ? `<span class="add">+${df.adds || 0}</span> <span class="del">−${df.dels || 0}</span>` : '<span class="trunc">truncated</span>'}</span>
        </button>`;
        }).join('');
        filesEl.querySelectorAll('[data-df]').forEach(btn => {
            btn.addEventListener('click', () => {
                activeFile = btn.getAttribute('data-df') || activeFile;
                filesEl.querySelectorAll('[data-df]').forEach(b => b.classList.toggle('on', b.getAttribute('data-df') === activeFile));
                renderMain();
                setMobPane('code');
            });
        });
    };
    const renderMain = () => {
        const df = diff.files.find((x) => x.path === activeFile) || diff.files[0];
        const base = df.path.split('/').pop() || df.path;
        const noteText = notes.get(df.path) || notes.get(base) || '';
        const rawChunk = byFile.get(df.path) || (diff.files.length === 1 ? (diff.patch || '') : '');
        const rendered = rawChunk
            ? `<div class="diff-frame">${renderDiff(rawChunk).html}</div>`
            : `<div class="diff-empty-main"><strong>Patch truncated for this file</strong><span>${esc(df.path)} (+${df.adds || 0} −${df.dels || 0}) exceeded the 24 KB inline preview cap.</span></div>`;
        const askTarget = msg.from && msg.from !== 'lead' && msg.from !== 'system' ? `@${msg.from}` : '';
        mainEl.innerHTML = `
        <div class="diff-file-hd">
          <span class="diff-file-path" data-copy-path="${esc(df.path)}" title="Click to copy path">${esc(df.path)}</span>
          <span class="diff-card-stat"><span class="add">+${df.adds || 0}</span><span class="del">−${df.dels || 0}</span>${diffStatBar(df.adds || 0, df.dels || 0)}</span>
          <span class="spacer"></span>
          <button type="button" class="ghost sm" id="diffAskFile">Ask${askTarget ? ' ' + esc(askTarget) : ''}</button>
        </div>
        ${noteText ? `<div class="diff-note-box"><strong>Agent note:</strong> ${esc(noteText)}</div>` : ''}
        ${rendered}`;
        mainEl.scrollTop = 0;
        mainEl.querySelector('#diffAskFile')?.addEventListener('click', () => {
            closeDiffDrawer();
            openTask(threadOfMessage(msgId)?.root.id || msgId);
            bodyEl.value = `${askTarget ? askTarget + ' ' : ''}关于 \`${df.path}\` (#${msgId})：`;
            expandComposer(true);
            bodyEl.setSelectionRange(bodyEl.value.length, bodyEl.value.length);
            syncInput();
        });
    };
    const stepFile = (delta) => {
        const list = visibleFiles();
        if (!list.length)
            return;
        const idx = Math.max(0, list.findIndex((x) => x.path === activeFile));
        const next = list[(idx + delta + list.length) % list.length];
        activeFile = next.path;
        filesEl.querySelectorAll('[data-df]').forEach(b => b.classList.toggle('on', b.getAttribute('data-df') === activeFile));
        const activeBtn = filesEl.querySelector('.diff-file-btn.on');
        activeBtn?.scrollIntoView({ block: 'nearest' });
        renderMain();
    };
    overlay.querySelectorAll('[data-diff-pane]').forEach(btn => {
        btn.addEventListener('click', () => {
            setMobPane(btn.getAttribute('data-diff-pane') === 'files' ? 'files' : 'code');
        });
    });
    overlay.querySelector('#diffCloseBtn')?.addEventListener('click', closeDiffDrawer);
    overlay.querySelector('#diffPrevBtn')?.addEventListener('click', () => stepFile(-1));
    overlay.querySelector('#diffNextBtn')?.addEventListener('click', () => stepFile(1));
    overlay.querySelector('#diffReqRev')?.addEventListener('click', () => { closeDiffDrawer(); void requestCodeReview(msgId, reviewer); });
    searchEl.addEventListener('input', () => { query = searchEl.value.trim().toLowerCase(); renderFiles(); });
    overlay.querySelectorAll('[data-diff-filter]').forEach(btn => {
        btn.addEventListener('click', () => {
            onlyCaptured = btn.getAttribute('data-diff-filter') === 'hunk';
            overlay.querySelectorAll('[data-diff-filter]').forEach(b => b.classList.toggle('on', b === btn));
            renderFiles();
        });
    });
    const onKey = (ev) => {
        if (document.activeElement === searchEl)
            return;
        if (ev.key === 'j' || ev.key === 'ArrowDown') {
            ev.preventDefault();
            stepFile(1);
        }
        else if (ev.key === 'k' || ev.key === 'ArrowUp') {
            ev.preventDefault();
            stepFile(-1);
        }
    };
    overlay._onKey = onKey;
    document.addEventListener('keydown', onKey);
    renderFiles();
    renderMain();
    document.body.appendChild(overlay);
}
async function requestCodeReview(msgId, reviewerHint) {
    trackUx('review_req');
    const msg = (state.messages || []).find((m) => m.id === msgId);
    if (!msg) {
        toast('Report not loaded');
        return;
    }
    const f = reportFields(msg.body);
    const files = f.diff && Array.isArray(f.diff.files) ? f.diff.files : [];
    const reviewer = reviewerHint || suggestReviewer(files.map((x) => x.path), msg.from || '');
    const fileList = files.map((x) => `- ${x.path} (+${x.adds || 0} -${x.dels || 0})`).join('\n');
    const th = threadOfMessage(msgId);
    const rootId = th ? th.root.id : msgId;
    const body = `Please review changes from #${msgId} (author @${msg.from}).\n${fileList ? `\nChanged files:\n${fileList}\n` : ''}\nFocus on bugs, ownership/lifecycle issues, edge cases, and regressions. Cite concrete \`path:line\` findings.`;
    try {
        await api('/messages', { method: 'POST', body: JSON.stringify({
                from: 'lead', to: ['@' + reviewer], kind: 'review', body, reply_to: rootId
            }) });
        toast(`Review requested from @${reviewer}`);
        lastStructKey = '';
        await load();
    }
    catch (e) {
        toast(e.message);
    }
}
document.addEventListener('click', (ev) => {
    const t = ev.target;
    if (!t)
        return;
    const loadFullBtn = t.closest('[data-load-full]');
    if (loadFullBtn) {
        ev.preventDefault();
        ev.stopPropagation();
        const id = Number(loadFullBtn.getAttribute('data-load-full'));
        if (id)
            void loadFullMessage(id, false);
        return;
    }
    const updBar = t.closest('[data-upd-id]');
    if (updBar) {
        ev.preventDefault();
        const idx = Number(updBar.getAttribute('data-upd-idx'));
        jumpToUpdate(Number(updBar.getAttribute('data-upd-id')), Number.isFinite(idx) ? idx : undefined);
        return;
    }
    const updStep = t.closest('[data-upd-step]');
    if (updStep) {
        ev.preventDefault();
        stepUpdate(Number(updStep.getAttribute('data-upd-step')) || 0);
        return;
    }
    const openTaskBtn = t.closest('[data-open]');
    if (openTaskBtn) {
        ev.preventDefault();
        ev.stopPropagation();
        openTask(Number(openTaskBtn.getAttribute('data-open')));
        return;
    }
    const sessInputBtn = t.closest('[data-session-input]');
    if (sessInputBtn) {
        ev.preventDefault();
        ev.stopPropagation();
        const targetRoot = Number(sessInputBtn.getAttribute('data-session-input')) || 0;
        if (targetRoot) {
            if (focusRoot !== targetRoot)
                openTask(targetRoot);
            setReply(null, false);
            updateHint();
            expandComposer(true);
            trackUx('session_input_jump');
        }
        return;
    }
    const openBtn = t.closest('[data-open-diff]');
    if (openBtn) {
        openDiffDrawer(Number(openBtn.getAttribute('data-open-diff')));
        return;
    }
    const docBtn = t.closest('[data-open-doc]');
    if (docBtn) {
        openDocReader(Number(docBtn.getAttribute('data-open-doc')), docBtn.getAttribute('data-doc-path') || undefined);
        return;
    }
    const mdChip = t.closest('[data-open-md-path]');
    if (mdChip) {
        ev.preventDefault();
        ev.stopPropagation();
        const mdPath = mdChip.getAttribute('data-open-md-path') || '';
        const hostMsg = mdChip.closest('[data-msg-id]');
        const msgId = hostMsg ? Number(hostMsg.getAttribute('data-msg-id')) : 0;
        if (mdPath && msgId) {
            openDocReader(msgId, mdPath);
        }
        else if (mdPath) {
            openStandaloneDoc(mdPath);
        }
        return;
    }
    const taskRef = t.closest('.mention.task-ref');
    if (taskRef) {
        ev.preventDefault();
        const m = taskRef.getAttribute('data-m') || '';
        if (/^#\d+$/.test(m))
            openTask(Number(m.slice(1)));
        return;
    }
    const thEl = t.closest('.md-table thead th');
    if (thEl) {
        const table = thEl.closest('table');
        const rowParent = thEl.parentElement;
        const tbody = table ? table.querySelector('tbody') : null;
        if (table && rowParent && tbody) {
            const col = Array.from(rowParent.children).indexOf(thEl);
            const dir = thEl.getAttribute('aria-sort') === 'ascending' ? 'descending' : 'ascending';
            const rows = Array.from(tbody.querySelectorAll('tr'));
            rows.sort((a, b) => compareSortText(a.children[col]?.textContent || '', b.children[col]?.textContent || '', dir));
            rows.forEach(r => tbody.appendChild(r));
            rowParent.querySelectorAll('th').forEach(h => h.removeAttribute('aria-sort'));
            thEl.setAttribute('aria-sort', dir);
            thEl.title = `Sorted ${dir} — click to reverse`;
            toast(`Sorted ${dir} by column ${col + 1}`);
            trackUx('table_sort');
        }
        return;
    }
    const copyTblBtn = t.closest('[data-copy-table]');
    if (copyTblBtn) {
        const table = copyTblBtn.closest('.md-table')?.querySelector('table');
        if (table) {
            const rows = Array.from(table.querySelectorAll('tr')).map(tr => Array.from(tr.children).map(cell => (cell.textContent || '').trim()));
            copyText(markdownTableText(rows), () => {
                const orig = copyTblBtn.textContent;
                copyTblBtn.textContent = 'Copied';
                window.setTimeout(() => { copyTblBtn.textContent = orig; }, 1200);
                toast('Table copied as Markdown');
                trackUx('table_copy');
            });
        }
        return;
    }
    const codeWrapBtn = t.closest('[data-code-wrap]');
    if (codeWrapBtn) {
        const host = codeWrapBtn.closest('figure.code, .codebox');
        if (host) {
            const on = host.classList.toggle('wrapped');
            codeWrapBtn.setAttribute('aria-pressed', String(on));
            codeWrapBtn.textContent = on ? 'No wrap' : 'Wrap';
            trackUx('code_wrap');
        }
        return;
    }
    const jsonToggle = t.closest('[data-json-toggle]');
    if (jsonToggle) {
        const host = jsonToggle.closest('.aui-json');
        if (host) {
            const details = Array.from(host.querySelectorAll('details.jv-node'));
            const expand = jsonToggle.getAttribute('aria-pressed') !== 'true';
            details.forEach(d => { d.open = expand; });
            jsonToggle.setAttribute('aria-pressed', String(expand));
            jsonToggle.textContent = expand ? 'Collapse' : 'Expand';
            trackUx('json_tree_' + (expand ? 'expand' : 'collapse'));
        }
        return;
    }
    const revBtn = t.closest('[data-request-review]');
    if (revBtn) {
        void requestCodeReview(Number(revBtn.getAttribute('data-request-review')), revBtn.getAttribute('data-reviewer') || undefined);
        return;
    }
    const lbImg = t.closest('[data-lightbox], img.md-img, img.attach-thumb');
    if (lbImg) {
        ev.preventDefault();
        const isImg = lbImg.tagName === 'IMG';
        const src = lbImg.getAttribute('data-lightbox') || (isImg ? lbImg.getAttribute('src') : '') || '';
        const alt = lbImg.getAttribute('data-lightbox-alt') || (isImg ? lbImg.getAttribute('alt') : '') || '';
        if (!src)
            return;
        document.getElementById('imgLightbox')?.remove();
        const ov = document.createElement('div');
        ov.id = 'imgLightbox';
        ov.className = 'img-lightbox';
        ov.setAttribute('role', 'dialog');
        ov.setAttribute('aria-modal', 'true');
        ov.innerHTML = `<figure class="img-lightbox-fig"><img src="${esc(src)}" alt="${esc(alt)}"/>${alt ? `<figcaption>${esc(alt)}</figcaption>` : ''}</figure>`;
        ov.onclick = () => ov.remove();
        document.body.appendChild(ov);
        trackUx('md_img_zoom');
        return;
    }
    const copyIdEl = t.closest('[data-copy-id]');
    if (copyIdEl) {
        ev.stopPropagation();
        ev.preventDefault();
        const cid = copyIdEl.getAttribute('data-copy-id') || '';
        if (!cid)
            return;
        const text = '#' + cid;
        const done = () => {
            const orig = copyIdEl.getAttribute('data-orig-text') || copyIdEl.textContent || text;
            copyIdEl.setAttribute('data-orig-text', orig);
            copyIdEl.textContent = 'Copied';
            copyIdEl.classList.add('copied');
            window.setTimeout(() => {
                copyIdEl.textContent = orig;
                copyIdEl.classList.remove('copied');
            }, 900);
            trackUx('copy_id');
        };
        if (navigator.clipboard && navigator.clipboard.writeText) {
            navigator.clipboard.writeText(text).then(done).catch(() => {
                try {
                    const ta = document.createElement('textarea');
                    ta.value = text;
                    document.body.appendChild(ta);
                    ta.select();
                    document.execCommand('copy');
                    ta.remove();
                    done();
                }
                // code-lint: allow(taste.swallowed-failure) - clipboard fallback execCommand copy failed; nothing else to copy from
                catch { }
            });
        }
        else {
            try {
                const ta = document.createElement('textarea');
                ta.value = text;
                document.body.appendChild(ta);
                ta.select();
                document.execCommand('copy');
                ta.remove();
                done();
            }
            // code-lint: allow(taste.swallowed-failure) - clipboard fallback execCommand copy failed; nothing else to copy from
            catch { }
        }
        return;
    }
    const checkToggle = t.closest('[data-aui-check-toggle]');
    if (checkToggle) {
        const wrap = checkToggle.closest('.aui-checklist-wrap');
        if (!wrap)
            return;
        const hidden = wrap.classList.toggle('hide-done');
        checkToggle.setAttribute('aria-pressed', String(hidden));
        checkToggle.textContent = hidden ? 'Show done' : 'Hide done';
        trackUx('checklist_toggle');
        return;
    }
    const chkItem = t.closest('.aui-checklist-wrap .task-item');
    if (chkItem && !t.closest('button')) {
        const wrap = chkItem.closest('.aui-checklist-wrap');
        chkItem.classList.toggle('done');
        chkItem.classList.toggle('todo');
        const box = chkItem.querySelector('.task-box');
        if (box)
            box.textContent = chkItem.classList.contains('done') ? '✓' : '';
        if (wrap) {
            const items = Array.from(wrap.querySelectorAll('.task-item'));
            const doneN = items.filter(x => x.classList.contains('done')).length;
            const chip = wrap.querySelector('.aui-checklist-hd .md-lint');
            if (chip) {
                chip.textContent = `${doneN}/${items.length} done`;
                chip.classList.toggle('lint-ok', doneN === items.length);
                chip.classList.toggle('lint-warn', doneN !== items.length);
            }
            const bar = wrap.querySelector('.aui-check-bar > span');
            if (bar)
                bar.style.width = `${Math.round((doneN / Math.max(1, items.length)) * 100)}%`;
        }
        trackUx('checklist_toggle');
        return;
    }
    const expandChart = t.closest('[data-rc-expand]');
    if (expandChart) {
        const id = expandChart.getAttribute('data-rc-expand') || '';
        const tbl = expandChart.closest('.md-table');
        if (!tbl || !id)
            return;
        const existing = tbl.querySelector('.rc-card');
        if (existing) {
            existing.remove();
            expandChart.textContent = 'Chart';
        }
        else {
            const html = renderStoredChart(id);
            if (html) {
                tbl.insertAdjacentHTML('afterbegin', html);
                expandChart.textContent = 'Hide chart';
                trackUx('chart_auto_open');
            }
        }
        return;
    }
    const modeBtn = t.closest('[data-rc-mode]');
    if (modeBtn) {
        const id = modeBtn.getAttribute('data-rc-for') || '';
        const mode = modeBtn.getAttribute('data-rc-mode') || 'chart';
        const spec = getChartSpec(id);
        const card = modeBtn.closest('.rc-card');
        const bodyElChart = document.getElementById(id + '-body');
        if (!spec || !card || !bodyElChart)
            return;
        card.setAttribute('data-rc-view', mode);
        card.querySelectorAll('[data-rc-mode]').forEach(b => b.classList.toggle('on', b === modeBtn));
        const hidden = new Set();
        card.querySelectorAll('[data-rc-leg].off').forEach(b => hidden.add(Number(b.getAttribute('data-rc-idx'))));
        if (mode === 'table')
            bodyElChart.innerHTML = renderDataTable(spec);
        else if (mode === 'json')
            bodyElChart.innerHTML = `<figure class="code"><pre><code>${esc(JSON.stringify(spec, null, 2))}</code></pre></figure>`;
        else
            bodyElChart.innerHTML = renderChartBody(spec, (card.getAttribute('data-rc-kind') || defaultChartKind(spec)), hidden);
        trackUx('chart_mode_' + mode);
        return;
    }
    const kindBtn = t.closest('[data-rc-kind-btn]');
    if (kindBtn) {
        const id = kindBtn.getAttribute('data-rc-for') || '';
        const kind = (kindBtn.getAttribute('data-rc-kind-btn') || 'bar');
        const spec = getChartSpec(id);
        const card = kindBtn.closest('.rc-card');
        const bodyElChart = document.getElementById(id + '-body');
        if (!spec || !card || !bodyElChart)
            return;
        card.setAttribute('data-rc-kind', kind);
        card.setAttribute('data-rc-view', 'chart');
        card.querySelectorAll('[data-rc-kind-btn]').forEach(b => b.classList.toggle('on', b === kindBtn));
        card.querySelectorAll('[data-rc-mode]').forEach(b => b.classList.toggle('on', b.getAttribute('data-rc-mode') === 'chart'));
        const hidden = new Set();
        card.querySelectorAll('[data-rc-leg].off').forEach(b => hidden.add(Number(b.getAttribute('data-rc-idx'))));
        bodyElChart.innerHTML = renderChartBody(spec, kind, hidden);
        const ftip = document.getElementById(id + '-ftip');
        if (ftip)
            ftip.classList.remove('show');
        const tipEl = document.getElementById(id + '-tip');
        if (tipEl)
            tipEl.textContent = 'Hover bars or points for exact values';
        trackUx('chart_kind_' + kind);
        return;
    }
    const legBtn = t.closest('[data-rc-leg]');
    if (legBtn) {
        const id = legBtn.getAttribute('data-rc-leg') || '';
        const spec = getChartSpec(id);
        const card = legBtn.closest('.rc-card');
        const bodyElChart = document.getElementById(id + '-body');
        if (!spec || !card || !bodyElChart)
            return;
        legBtn.classList.toggle('off');
        legBtn.classList.toggle('on', !legBtn.classList.contains('off'));
        if (card.getAttribute('data-rc-view') === 'chart') {
            const hidden = new Set();
            card.querySelectorAll('[data-rc-leg].off').forEach(b => hidden.add(Number(b.getAttribute('data-rc-idx'))));
            bodyElChart.innerHTML = renderChartBody(spec, (card.getAttribute('data-rc-kind') || defaultChartKind(spec)), hidden);
        }
    }
});
const hideChartTip = (card) => {
    if (!card)
        return;
    const id = card.getAttribute('data-rc-id') || '';
    const ftip = document.getElementById(id + '-ftip');
    if (ftip)
        ftip.classList.remove('show');
    const tipEl = document.getElementById(id + '-tip');
    if (tipEl)
        tipEl.textContent = 'Hover bars or points for exact values';
};
const showChartTip = (ev) => {
    const t = ev.target;
    if (!t || !t.closest)
        return;
    const hit = t.closest('[data-rc-tip]');
    const card = (hit || t).closest('.rc-card');
    if (!hit || !card)
        return;
    const id = card.getAttribute('data-rc-id') || '';
    const tip = hit.getAttribute('data-rc-tip') || '';
    const lbl = hit.getAttribute('data-rc-lbl') || '';
    const itemsRaw = hit.getAttribute('data-rc-items') || '';
    const tipEl = document.getElementById(id + '-tip');
    if (tipEl)
        tipEl.textContent = tip;
    const ftip = document.getElementById(id + '-ftip');
    if (!ftip)
        return;
    let items = [];
    if (itemsRaw) {
        try {
            const parsed = JSON.parse(itemsRaw);
            if (Array.isArray(parsed))
                items = parsed;
        }
        catch {
            items = [];
        }
    }
    if (items.length) {
        ftip.innerHTML =
            `<div class="rc-ft-lbl">${esc(lbl)}</div>` +
                items.map(it => `<div class="rc-ft-row"><span class="rc-swatch" style="background:${esc(it.c || 'var(--accent)')}"></span>` +
                    `<span class="rc-ft-name">${esc(it.n)}</span>` +
                    `<span class="rc-ft-val">${esc(it.v)}</span></div>`).join('');
    }
    else {
        ftip.textContent = tip;
    }
    ftip.classList.add('show');
    const crect = card.getBoundingClientRect();
    const tw = ftip.offsetWidth || 140;
    const th = ftip.offsetHeight || 42;
    let x = ev.clientX - crect.left + 12;
    let y = ev.clientY - crect.top - th - 10;
    if (x + tw + 8 > crect.width)
        x = Math.max(8, ev.clientX - crect.left - tw - 12);
    if (y < 8)
        y = Math.min(crect.height - th - 8, ev.clientY - crect.top + 14);
    ftip.style.left = `${Math.round(x)}px`;
    ftip.style.top = `${Math.round(y)}px`;
};
document.addEventListener('mouseover', (ev) => {
    showChartTip(ev);
});
document.addEventListener('mousemove', (ev) => {
    const t = ev.target;
    if (!t || !t.closest)
        return;
    if (t.closest('[data-rc-tip]'))
        showChartTip(ev);
});
document.addEventListener('mouseout', (ev) => {
    const t = ev.target;
    const rel = ev.relatedTarget;
    if (!t || !t.closest)
        return;
    const hit = t.closest('[data-rc-tip]');
    if (!hit)
        return;
    if (rel && rel.closest && rel.closest('[data-rc-tip]') === hit)
        return;
    if (!rel || !rel.closest || !rel.closest('[data-rc-tip]')) {
        hideChartTip(hit.closest('.rc-card'));
    }
});
// Phase timeline hover/focus card: the in-bar label truncates on narrow
// phases, so hovering or focusing reveals the full phase id, span, wall
// time, exit code, lane meaning and parent. Lane labels and child rows use
// the same `data-pt-tip` payload so L1/L2/... are explained on hover.
let phaseTipEl = null;
const phaseTip = () => {
    if (phaseTipEl && phaseTipEl.isConnected)
        return phaseTipEl;
    phaseTipEl = document.getElementById('ptTip');
    if (!phaseTipEl) {
        phaseTipEl = document.createElement('div');
        phaseTipEl.id = 'ptTip';
        phaseTipEl.className = 'pt-tip';
        phaseTipEl.setAttribute('role', 'tooltip');
        document.body.appendChild(phaseTipEl);
    }
    return phaseTipEl;
};
const hidePhaseTip = () => {
    if (phaseTipEl)
        phaseTipEl.classList.remove('show');
};
const placePhaseTip = (anchor) => {
    const el = phaseTip();
    const r = anchor.getBoundingClientRect();
    const tw = el.offsetWidth || 240;
    const th = el.offsetHeight || 120;
    const vw = window.innerWidth || 1024;
    const vh = window.innerHeight || 768;
    const x = Math.min(Math.max(8, r.left), Math.max(8, vw - tw - 8));
    let y = r.top - th - 8;
    if (y < 8)
        y = Math.min(Math.max(8, r.bottom + 8), Math.max(8, vh - th - 8));
    el.style.left = `${Math.round(x)}px`;
    el.style.top = `${Math.round(y)}px`;
};
const renderPhaseTip = (el, raw) => {
    let d = null;
    try {
        d = JSON.parse(raw);
    }
    catch {
        d = null;
    }
    if (!d || typeof d !== 'object') {
        el.textContent = raw;
        return;
    }
    if (d.k === 'lane') {
        el.innerHTML = `<div class="pt-tip-hd">${esc(d.id || 'lane')}</div>` +
            `<div class="pt-tip-note">${esc(d.note || '')}</div>`;
        return;
    }
    const rows = [
        ['span', String(d.span || '')],
        ['wall', String(d.wall || '')],
        ['exit', String(d.exit ?? '')],
        ['lane', String(d.lane || '')],
        ['parent', String(d.parent || 'none')],
    ];
    el.innerHTML = `<div class="pt-tip-hd">${esc(d.id || 'phase')}</div>` +
        rows.map(([k, v]) => `<div class="pt-tip-row"><span>${esc(k)}</span><b>${esc(v)}</b></div>`).join('') +
        (d.note ? `<div class="pt-tip-note">${esc(d.note)}</div>` : '');
};
const showPhaseTip = (target) => {
    const hit = target && target.closest ? target.closest('[data-pt-tip]') : null;
    if (!hit) {
        hidePhaseTip();
        return;
    }
    const el = phaseTip();
    renderPhaseTip(el, hit.getAttribute('data-pt-tip') || '');
    el.classList.add('show');
    placePhaseTip(hit);
};
document.addEventListener('mouseover', (ev) => {
    const t = ev.target;
    if (t && t.closest && t.closest('[data-pt-tip]'))
        showPhaseTip(t);
});
document.addEventListener('mouseout', (ev) => {
    const t = ev.target;
    const rel = ev.relatedTarget;
    if (!t || !t.closest)
        return;
    const hit = t.closest('[data-pt-tip]');
    if (!hit)
        return;
    if (rel && rel.closest && rel.closest('[data-pt-tip]') === hit)
        return;
    hidePhaseTip();
});
document.addEventListener('focusin', (ev) => {
    const t = ev.target;
    if (t && t.closest && t.closest('[data-pt-tip]'))
        showPhaseTip(t);
});
document.addEventListener('focusout', (ev) => {
    const t = ev.target;
    if (t && t.closest && t.closest('[data-pt-tip]'))
        hidePhaseTip();
});
document.addEventListener('click', (ev) => {
    const t = ev.target;
    if (t && t.closest && t.closest('[data-pt-tip]'))
        showPhaseTip(t);
    else
        hidePhaseTip();
});
document.addEventListener('scroll', hidePhaseTip, true);
window.addEventListener('resize', hidePhaseTip);
document.addEventListener('keydown', (ev) => {
    if (ev.key === 'Escape')
        hidePhaseTip();
    if (ev.key === 'Escape' && document.getElementById('imgLightbox')) {
        document.getElementById('imgLightbox')?.remove();
    }
    else if (ev.key === 'Escape' && document.getElementById('docOverlay')) {
        closeDocReader();
    }
    else if (ev.key === 'Escape' && document.getElementById('diffOverlay')) {
        closeDiffDrawer();
    }
    else if (ev.key === 'Escape' && document.body.classList.contains('insp-open')) {
        setInspOpen(false);
    }
});
function canReadDoc(m) {
    if (!m || !m.body)
        return false;
    const raw = m.kind === 'report' ? (reportFields(m.body).narrative || m.body) : String(m.body);
    return raw.length >= 280 || /^#{1,4}\s+/m.test(raw) || /```(?:text|relay-chart|markdown|md)/i.test(raw) || /\.md\b/.test(raw);
}
function closeDocReader() {
    const ov = document.getElementById('docOverlay');
    if (ov) {
        if (ov._onKey)
            document.removeEventListener('keydown', ov._onKey);
        ov.remove();
    }
    document.body.classList.remove('doc-open');
    flushTimelineAfterUnhide();
}
const browserCache = new RelayBrowserCache();
const docFetchCache = new Map();
async function fetchRemoteDoc(path, agent, rootId) {
    const cacheKey = `${rootId || 0}:${agent || ''}:${path}`;
    const hit = docFetchCache.get(cacheKey);
    if (hit)
        return hit;
    const persisted = browserCache.getDoc(cacheKey);
    if (persisted) {
        const val = { content: persisted.content, source: persisted.source };
        docFetchCache.set(cacheKey, val);
        return val;
    }
    const qs = new URLSearchParams({ path });
    if (agent)
        qs.set('agent', agent);
    if (rootId)
        qs.set('root', String(rootId));
    const resp = await fetch(`${base}/api/doc?${qs.toString()}`, { credentials: 'same-origin' });
    if (!resp.ok) {
        let errMsg = `HTTP ${resp.status}`;
        try {
            const j = await resp.json();
            if (j && j.error)
                errMsg = j.error;
        }
        // code-lint: allow(taste.swallowed-failure) - non-JSON error body keeps the HTTP status fallback
        catch { }
        throw new Error(errMsg);
    }
    const data = await resp.json();
    const out = { content: String(data.content || ''), source: String(data.source || '') };
    docFetchCache.set(cacheKey, out);
    browserCache.putDoc(cacheKey, out.content, out.source);
    return out;
}
function openStandaloneDoc(path) {
    openDocReader(0, path);
}
function openDocReader(msgId, initialPath) {
    const msg = msgId ? (state.messages || []).find((m) => m.id === msgId) : null;
    if (msgId && !msg) {
        toast('Report not loaded');
        return;
    }
    closeDocReader();
    const isRep = !!msg && msg.kind === 'report';
    const fields = isRep ? reportFields(msg.body) : null;
    const reportMd = msg ? ((fields && fields.narrative) ? fields.narrative : String(msg.body || '')) : '';
    const attachedDocs = (fields && Array.isArray(fields.docs)) ? fields.docs : [];
    const attachedMap = new Map();
    for (const d of attachedDocs)
        attachedMap.set(d.path, { content: d.content, source: 'attached' });
    const rootId = msg ? (msg.root || msg.reply_to || msg.id || 0) : 0;
    const agentName = msg ? String(msg.from || '') : '';
    const allDocPaths = [];
    const pushPath = (p) => { if (p && !allDocPaths.includes(p))
        allDocPaths.push(p); };
    for (const d of attachedDocs)
        pushPath(d.path);
    for (const p of extractMdPaths(reportMd))
        pushPath(p);
    if (initialPath)
        pushPath(initialPath);
    let activeKey = initialPath ? initialPath : (msg ? '__report__' : (allDocPaths[0] || '__report__'));
    const overlay = document.createElement('div');
    overlay.id = 'docOverlay';
    overlay.className = 'diff-overlay doc-overlay';
    overlay.onclick = (e) => { if (e.target === overlay)
        closeDocReader(); };
    const tabBtns = [
        ...(msg ? [`<button type="button" class="doc-tab" data-doc-tab="__report__">Report</button>`] : []),
        ...allDocPaths.map(p => {
            const baseName = p.split('/').pop() || p;
            return `<button type="button" class="doc-tab" data-doc-tab="${esc(p)}" title="${esc(p)}">${esc(baseName)}</button>`;
        }),
    ].join('');
    const refsHtml = allDocPaths.length
        ? `<div class="doc-refs" aria-label="Documents">${tabBtns}</div>`
        : '';
    overlay.innerHTML = `<div class="diff-drawer doc-drawer" role="dialog" aria-modal="true" aria-label="Document Reader">
      <div class="diff-drawer-hd doc-drawer-hd">
        <span class="title">Doc</span>
        ${msgId ? idBadge(msgId) : ''}
        ${agentName ? `<span class="doc-meta-pill">${esc(agentName)}</span>` : ''}
        <span class="doc-meta-muted" id="docMetaRead">–</span>
        <div class="spacer"></div>
        <div class="doc-mode-seg" role="group" aria-label="View mode">
          <button type="button" class="on" data-doc-mode="render">Rendered</button>
          <button type="button" data-doc-mode="source">Source</button>
        </div>
        <button type="button" class="ghost sm hide" id="docCopyPathBtn">Copy path</button>
        <button type="button" class="ghost sm" id="docCopyBtn">Copy MD</button>
        <button type="button" class="ghost sm" id="docPrintBtn">Print</button>
        <button type="button" class="ghost sm" id="docCloseBtn" aria-label="Close reader">Close</button>
      </div>
      ${refsHtml}
      <div class="doc-progress" aria-hidden="true"><i id="docProgBar"></i></div>
      <div class="doc-drawer-body">
        <aside class="doc-toc-col" id="docTocCol" aria-label="Table of contents"></aside>
        <div class="doc-main-col">
          <article class="doc-article" id="docArticle">
            <header class="doc-article-hd">
              <div class="doc-article-kicker" id="docKicker"></div>
              <h1 class="doc-article-title" id="docTitle"></h1>
            </header>
            <div class="doc-rendered body" id="docRendered"></div>
            <pre class="doc-source hide" id="docSource"><code></code></pre>
          </article>
          <button type="button" class="doc-top-btn hide" id="docTopBtn" title="Back to top">↑ Top</button>
        </div>
      </div>
    </div>`;
    document.body.appendChild(overlay);
    document.body.classList.add('doc-open');
    trackUx('doc_reader_open');
    const article = overlay.querySelector('#docRendered');
    const sourceEl = overlay.querySelector('#docSource');
    const sourceCode = sourceEl.querySelector('code');
    const tocCol = overlay.querySelector('#docTocCol');
    const bodyGrid = overlay.querySelector('.doc-drawer-body');
    const mainCol = overlay.querySelector('.doc-main-col');
    const kickerEl = overlay.querySelector('#docKicker');
    const titleEl = overlay.querySelector('#docTitle');
    const metaReadEl = overlay.querySelector('#docMetaRead');
    const copyPathBtn = overlay.querySelector('#docCopyPathBtn');
    const progBar = overlay.querySelector('#docProgBar');
    const topBtn = overlay.querySelector('#docTopBtn');
    let currentMd = reportMd;
    let currentMode = 'render';
    let renderSeq = 0;
    const updateScrollUi = () => {
        const maxScroll = Math.max(0, mainCol.scrollHeight - mainCol.clientHeight);
        const pct = maxScroll > 0 ? Math.min(100, Math.round((mainCol.scrollTop / maxScroll) * 100)) : 0;
        progBar.style.width = pct + '%';
        topBtn.classList.toggle('hide', mainCol.scrollTop < 320);
        const tocBtns = [...tocCol.querySelectorAll('[data-doc-jump]')];
        if (!tocBtns.length)
            return;
        let activeId = '';
        for (const h of [...article.querySelectorAll('h1, h2, h3, h4')]) {
            if (h.offsetTop <= mainCol.scrollTop + 64)
                activeId = h.id;
        }
        if (!activeId && tocBtns[0])
            activeId = tocBtns[0].getAttribute('data-doc-jump') || '';
        for (const b of tocBtns) {
            b.classList.toggle('active', b.getAttribute('data-doc-jump') === activeId);
        }
    };
    mainCol.addEventListener('scroll', updateScrollUi, { passive: true });
    topBtn.onclick = () => mainCol.scrollTo({ top: 0, behavior: 'smooth' });
    const onKey = (ev) => {
        const tag = ev.target?.tagName || '';
        if (tag === 'INPUT' || tag === 'TEXTAREA' || ev.metaKey || ev.ctrlKey || ev.altKey)
            return;
        if (ev.key === 's' || ev.key === 'S') {
            ev.preventDefault();
            const next = currentMode === 'render' ? 'source' : 'render';
            if (next === 'source')
                autoUiMetrics.recordOverride('doc_source_view');
            overlay.querySelector(`[data-doc-mode="${next}"]`)?.click();
        }
        else if (ev.key === 'c' || ev.key === 'C') {
            ev.preventDefault();
            overlay.querySelector('#docCopyBtn')?.click();
        }
    };
    overlay._onKey = onKey;
    document.addEventListener('keydown', onKey);
    const paintMarkdown = (md, kicker, headingTitle, pathForCopy) => {
        currentMd = md;
        const wordCount = md.trim().split(/\s+/).filter(Boolean).length;
        const readMin = Math.max(1, Math.ceil(wordCount / 220));
        metaReadEl.textContent = `${readMin} min read · ${md.length.toLocaleString()} chars`;
        kickerEl.textContent = kicker;
        titleEl.textContent = headingTitle;
        copyPathBtn.classList.toggle('hide', !pathForCopy);
        copyPathBtn.setAttribute('data-copy-path', pathForCopy);
        article.innerHTML = fmtBody(md);
        sourceCode.textContent = md;
        article.classList.toggle('hide', currentMode === 'source');
        sourceEl.classList.toggle('hide', currentMode !== 'source');
        const heads = [...article.querySelectorAll('h1, h2, h3, h4')];
        if (heads.length >= 2) {
            const items = heads.map((h, idx) => {
                if (!h.id)
                    h.id = `doc-h-${msgId || 'x'}-${idx}`;
                const lvl = Number(h.tagName.slice(1));
                const label = (h.textContent || '').replace(/#$/, '').trim();
                return `<button type="button" class="doc-toc-item lvl-${lvl}" data-doc-jump="${esc(h.id)}">${esc(label)}</button>`;
            }).join('');
            tocCol.innerHTML = `<div class="doc-toc-title">Contents</div><nav class="doc-toc-nav">${items}</nav>`;
            tocCol.classList.remove('empty');
            bodyGrid.classList.remove('no-toc');
        }
        else {
            tocCol.innerHTML = '';
            tocCol.classList.add('empty');
            bodyGrid.classList.add('no-toc');
        }
        mainCol.scrollTop = 0;
        updateScrollUi();
        overlay.querySelectorAll('[data-doc-jump]').forEach(btn => {
            btn.onclick = () => {
                const id = btn.getAttribute('data-doc-jump') || '';
                const target = overlay.querySelector(`#${CSS.escape(id)}`);
                if (!target)
                    return;
                mainCol.scrollTo({ top: Math.max(0, target.offsetTop - 24), behavior: 'smooth' });
                target.classList.add('sec-flash');
                setTimeout(() => target.classList.remove('sec-flash'), 900);
            };
        });
        overlay.querySelectorAll('.copy-code').forEach(b => {
            b.onclick = async () => {
                try {
                    await navigator.clipboard.writeText(codeStore.get(b.getAttribute('data-code')) || '');
                    const prev = b.textContent;
                    b.textContent = 'Copied ✓';
                    setTimeout(() => { b.textContent = prev || 'Copy'; }, 1400);
                    toast('Code copied');
                }
                // code-lint: allow(taste.swallowed-failure) - code copy fallback failed; button state stays unchanged
                catch { }
            };
        });
        overlay.querySelectorAll('[data-code-expand]').forEach(b => {
            b.onclick = () => {
                const fig = b.closest('figure.code');
                if (!fig)
                    return;
                const total = b.getAttribute('data-code-expand') || '';
                const folded = fig.classList.toggle('code-fold');
                b.textContent = folded ? `Expand ${total} lines` : 'Collapse';
            };
        });
    };
    const renderActive = async () => {
        const mySeq = ++renderSeq;
        overlay.querySelectorAll('[data-doc-tab]').forEach(btn => {
            btn.classList.toggle('on', btn.getAttribute('data-doc-tab') === activeKey);
        });
        if (activeKey === '__report__') {
            paintMarkdown(reportMd, `${msg?.kind || 'doc'} · #${msgId} · ${msg ? relTime(msg.ts) : ''}`, plainTitle(reportMd, 200) || `Message #${msgId}`, '');
            return;
        }
        const embedded = attachedMap.get(activeKey);
        if (embedded) {
            paintMarkdown(embedded.content, activeKey, plainTitle(embedded.content, 200) || activeKey.split('/').pop() || activeKey, activeKey);
            return;
        }
        // Fetch live from agent host via /api/doc (handles all historical & existing repo docs!).
        kickerEl.textContent = activeKey;
        titleEl.textContent = activeKey.split('/').pop() || activeKey;
        metaReadEl.textContent = 'Loading…';
        copyPathBtn.classList.remove('hide');
        copyPathBtn.setAttribute('data-copy-path', activeKey);
        tocCol.innerHTML = '';
        tocCol.classList.add('empty');
        bodyGrid.classList.add('no-toc');
        article.innerHTML = `<div class="doc-loading">Loading <code>${esc(activeKey)}</code>…</div>`;
        article.classList.remove('hide');
        sourceEl.classList.add('hide');
        try {
            const fetched = await fetchRemoteDoc(activeKey, agentName, rootId);
            if (mySeq !== renderSeq)
                return;
            attachedMap.set(activeKey, fetched);
            paintMarkdown(fetched.content, `${activeKey}${fetched.source ? ` · ${fetched.source}` : ''}`, plainTitle(fetched.content, 200) || activeKey.split('/').pop() || activeKey, activeKey);
        }
        catch (e) {
            if (mySeq !== renderSeq)
                return;
            metaReadEl.textContent = 'Unavailable';
            article.innerHTML = `<div class="doc-error">Could not load <code>${esc(activeKey)}</code>: ${esc(e?.message || 'not found')}</div>`;
        }
    };
    void renderActive();
    overlay.querySelectorAll('[data-doc-tab]').forEach(btn => {
        btn.onclick = () => {
            activeKey = btn.getAttribute('data-doc-tab') || '__report__';
            void renderActive();
            trackUx('doc_reader_switch');
        };
    });
    overlay.querySelector('#docCloseBtn').onclick = () => closeDocReader();
    overlay.querySelector('#docPrintBtn').onclick = () => { window.print(); trackUx('doc_reader_print'); };
    overlay.querySelector('#docCopyBtn').onclick = async () => {
        try {
            await navigator.clipboard.writeText(currentMd);
            const btn = overlay.querySelector('#docCopyBtn');
            btn.textContent = 'Copied ✓';
            setTimeout(() => { btn.textContent = 'Copy MD'; }, 1400);
            toast('Markdown copied');
        }
        // code-lint: allow(taste.swallowed-failure) - markdown copy fallback failed; button state stays unchanged
        catch { }
    };
    overlay.querySelectorAll('[data-doc-mode]').forEach(btn => {
        btn.onclick = () => {
            currentMode = (btn.getAttribute('data-doc-mode') === 'source') ? 'source' : 'render';
            overlay.querySelectorAll('[data-doc-mode]').forEach(b => b.classList.toggle('on', b === btn));
            article.classList.toggle('hide', currentMode === 'source');
            sourceEl.classList.toggle('hide', currentMode !== 'source');
            trackUx('doc_reader_mode_' + currentMode);
        };
    });
}
function docsStrip(docs, id, narrative = '') {
    const paths = [];
    if (Array.isArray(docs)) {
        for (const d of docs) {
            if (d && d.path && !paths.includes(d.path))
                paths.push(d.path);
        }
    }
    for (const p of extractMdPaths(narrative)) {
        if (!paths.includes(p))
            paths.push(p);
    }
    if (!paths.length)
        return '';
    const chips = paths.map((p) => {
        const baseName = p.split('/').pop() || p;
        return `<button type="button" class="doc-strip-chip" data-open-doc="${esc(id)}" data-doc-path="${esc(p)}" title="Open rendered Markdown: ${esc(p)}">${esc(baseName)}</button>`;
    }).join('');
    return `<div class="docs-strip" aria-label="Referenced Markdown documents"><span class="docs-strip-lbl">${paths.length} ${paths.length === 1 ? 'doc' : 'docs'}</span>${chips}</div>`;
}
function continuationBadge(body) {
    const m = /^\s*\[relay-todo\s+([^\]]+?)\s+attempt=(\d+)\]/i.exec(String(body || ''));
    if (!m)
        return '';
    return `<span class="meta-pill continuation-pill" title="Auto-continuation by Todo gate (${esc(m[1])})">↻ auto-continue ${esc(m[2])}/${MAX_TODO_CONTINUATIONS_LABEL}</span>`;
}
const MAX_TODO_CONTINUATIONS_LABEL = 3;
function reportPendingHint(f, raw, id) {
    const nar = f && f.narrative ? String(f.narrative) : '';
    if (!nar)
        return '';
    const structured = /```relay-(?:wait|contract|dispatch|approve|blocker)\b/i.test(String(raw || '')) || /successor_id:\s*(?!none\b|null\b|n\/a\b|-\b)/i.test(nar);
    if (structured)
        return '';
    const pending = detectPendingContinuation(nar);
    if (!pending.pending)
        return '';
    return `<div class="pending-hint" title="${esc(pending.evidence)}"><span class="meta-pill pending-pill">↻ pending next step</span><span class="pending-ev">${esc(pending.evidence)}</span><button type="button" class="act" data-reply="${esc(id)}" title="Reply to continue this thread">Continue thread</button></div>`;
}
function reportChartHtml(f) {
    const chart = testSummaryChart(f && f.narrative);
    return chart ? `<div class="report-chart" aria-label="Test summary chart">${chart}</div>` : '';
}
function fmtReport(raw, id) {
    const f = reportFields(raw);
    let html = reportChip(f.chip, f.status);
    html += outcomeBar(f.trace);
    html += diffCard(f.diff, id, '');
    html += docsStrip(f.docs, id, f.narrative);
    html += reportChartHtml(f);
    if (f.narrative)
        html += `<div class="report-narrative">${fmtBody(f.narrative)}</div>`;
    html += reportTrace(f.trace, id);
    html += reportPendingHint(f, raw, id);
    html += reportNotes(f.notes, id, !!f.diff, f.narrative);
    return html;
}
/* Render structured delegation forward/wakeup callbacks (e.g. #15677 -> #15676,
 * #13814 -> #13812) as a sleek single-line reference strip instead of duplicating
 * the full report body a second time in the timeline. */
function renderForwardCallbackStrip(raw, c) {
    const s = String(raw ?? '').trim();
    const m = s.match(/^(?:@(\S+)\s+)?Delegated subtask #(\d+) finished \(report #(\d+),\s*status=([^)]+)\) by ([^\s.]+)/);
    if (m) {
        const toAgent = m[1] || (Array.isArray(c?.to) && c.to[0] ? String(c.to[0]).replace(/^@/, '') : '');
        const subId = m[2];
        const repId = m[3];
        const status = m[4].trim();
        const fromAgent = m[5];
        const stCls = status === 'ok' ? 'ok' : status === 'timeout' ? 'warn' : 'err';
        return `<div class="cb-forward-strip">
        <span class="cb-fwd-icon" aria-hidden="true">↪</span>
        <span class="cb-fwd-txt">Forwarded <strong>report #${esc(repId)}</strong> <span class="muted">(subtask #${esc(subId)} · <span class="cb-fwd-st ${stCls}">${esc(status)}</span> · @${esc(fromAgent)}${toAgent ? ` → @${esc(toAgent)}` : ''})</span></span>
        <button type="button" class="cb-fwd-jump" data-open="${esc(repId)}">Jump to #${esc(repId)}</button>
      </div>`;
    }
    const rm = s.match(/^(L1 fast review & dispatch|SOTA review & dynamic dispatch) requested by @(\S+) \(([^)]+)\)/);
    if (rm) {
        const tierTag = rm[1].startsWith('L1') ? 'L1 review' : 'SOTA review';
        const fromAgent = rm[2];
        const meta = rm[3];
        const toAgent = Array.isArray(c?.to) && c.to[0] ? String(c.to[0]).replace(/^@/, '') : '';
        const repM = meta.match(/report #(\d+)/);
        const taskM = meta.match(/task #(\d+)/);
        const reasonM = meta.match(/reason:\s*(.+)$/);
        const jumpId = repM ? repM[1] : (taskM ? taskM[1] : '');
        const jumpLabel = repM ? `report #${repM[1]}` : (taskM ? `task #${taskM[1]}` : 'source');
        const reason = reasonM ? clip(reasonM[1].trim(), 96) : '';
        return `<div class="cb-forward-strip">
        <span class="cb-fwd-icon" aria-hidden="true">⚑</span>
        <span class="cb-fwd-txt"><strong>${esc(tierTag)}</strong> <span class="muted">(@${esc(fromAgent)}${toAgent ? ` → @${esc(toAgent)}` : ''}${taskM ? ` · task #${esc(taskM[1])}` : ''}${reason ? ` · ${esc(reason)}` : ''})</span></span>
        ${jumpId ? `<button type="button" class="cb-fwd-jump" data-open="${esc(jumpId)}">Jump to ${esc(jumpLabel)}</button>` : ''}
      </div>`;
    }
    return null;
}
function renderKindBody(m, raw) {
    const kind = String(m && m.kind || '');
    const text = String(raw ?? '');
    const sym = kind === 'shutdown' ? '⏻' : kind === 'control' ? '⌘' : kind === 'status' ? '●' : kind === 'review' ? '◐' : '!';
    if (kind === 'control' || kind === 'shutdown') {
        return `<div class="kind-body kb-system" data-kind="${esc(kind)}"><span class="kb-symbol" aria-hidden="true">${sym}</span><span class="kb-label">${esc(kind)}</span><code class="kb-code">${esc(text.trim())}</code></div>`;
    }
    if (kind === 'status') {
        const st = text.trim();
        return `<div class="kind-body kb-system" data-kind="status"><span class="kb-symbol" aria-hidden="true">${sym}</span><span class="kb-label">status</span><span class="status-chip ${esc(st)}">${esc(st)}</span></div>`;
    }
    if (kind === 'review_escalation') {
        return `<section class="kind-body kb-escalation" data-kind="review_escalation"><div class="kb-escalation-hd"><span class="kb-symbol" aria-hidden="true">${sym}</span><span class="kb-label">Review escalation</span><span class="kb-chip">needs human decision</span></div><div class="kb-escalation-body">${fmtBody(text)}</div></section>`;
    }
    if (kind === 'review') {
        return `<div class="kind-body kb-request" data-kind="review"><div class="kb-request-hd"><span class="kb-symbol" aria-hidden="true">${sym}</span><span class="kb-label">Review requested</span></div><div class="kb-request-body">${fmtBody(text)}</div></div>`;
    }
    if (kind === 'task')
        return `<div class="kind-body kb-task" data-kind="task">${fmtBody(text)}</div>`;
    if (kind === 'msg')
        return `<div class="kind-body kb-msg" data-kind="msg">${fmtBody(text)}</div>`;
    return `<div class="kind-body" data-kind="${esc(kind)}">${fmtBody(text)}</div>`;
}
/* A reply: reports always render their full final output without truncation
 * or duplicate intermediate process text. */
const replyHtmlCache = new Map();
const evidenceByDigest = new Map();
const evidenceInFlight = new Set();
function replyHtml(c) {
    const raw = String(c.body ?? '');
    const ck = `${c.id}|${c.kind}|${raw.length}|${reportTraceOpen.has(Number(c.id)) ? 1 : 0}`;
    const hit = replyHtmlCache.get(ck);
    if (hit !== undefined)
        return hit;
    let html;
    if (c.kind !== 'report') {
        const fwdStrip = c.kind === 'msg' ? renderForwardCallbackStrip(raw, c) : null;
        html = (fwdStrip
            ? `<div class="reply-body is-fwd-strip" id="body-${esc(c.id)}">${fwdStrip}</div>`
            : `<div class="reply-body kind-wrap" id="body-${esc(c.id)}">${renderKindBody(c, raw)}</div>`) + cutNotice(c);
    }
    else {
        const f = reportFields(raw);
        html = reportChip(f.chip, f.status);
        html += outcomeBar(f.trace);
        html += diffCard(f.diff, c.id, c.from || '');
        html += docsStrip(f.docs, c.id, f.narrative);
        html += reportChartHtml(f);
        if (f.narrative)
            html += `<div class="reply-body" id="body-${esc(c.id)}">${fmtBody(f.narrative)}</div>`;
        html += reportTrace(f.trace, c.id);
        html += reportPendingHint(f, raw, c.id);
        html += reportNotes(f.notes, c.id, !!f.diff, f.narrative);
        if (f.receipt) {
            const rd = f.receipt;
            const srv = rd && rd.artifact_digest ? evidenceByDigest.get(String(rd.artifact_digest)) : null;
            html += renderEvidenceCard(srv || f.receipt);
        }
        html += cutNotice(c);
    }
    if (replyHtmlCache.size > 400)
        replyHtmlCache.clear();
    replyHtmlCache.set(ck, html);
    return html;
}
/* ---------- state ---------- */
let authenticated = false, timer = null, busy = false, firstLoad = true;
let state = { cluster: {}, agents: [], groups: [], messages: [], live_progress: [] };
let stateSince = 0; // incremental /state cursor: max message id already loaded
let activeRoom = '';
let replyTo = null;
let kind = 'task';
let collapsed = new Set();
let runOpen = new Set();
let probeOpen = new Set();
let showProbes = true;
let signalOnly = true;
// Declared before the Signal toggle init below calls paintSignalToggle(); a
// later `let` would throw a module-eval TDZ ReferenceError and blank the app.
let hiddenSignalThreads = 0;
let evOpen = new Set();
let reportTraceOpen = new Set();
// Read state per task, persisted: a task is "new" when an agent reply arrived
// after the id you last saw for it.
let readMark = null; // loaded from storage after `store` is defined below
let view = 'feed';
let unreadByTask = new Map();
let raftUnreadRoots = {};
let paletteItems = [];
let paletteSel = 0;
let alertsOn = false;
let lastUnreadCount = 0;
let lastNotifiedReportId = -1;
let apLocks = {};
let askLocks = {};
let follow = true;
/* Only an explicit "go to latest" may move the feed: a local toggle or a poll
 * with the reader mid-feed must not yank the view. */
let stickBottom = false;
/* While following, the feed should track the bottom of the content even when
 * the first paint was measured before fonts and the composer settled. */
let anchoring = false;
let filter = 'all';
let lastStructKey = '', lastStripKey = '', lastAgentsKey = '', lastAgentsRenderKey = '', lastQueueKey = '';
let occludedPending = false;
const deferredRuns = new Set();
let runObserver = null;
let queueTab = 'all';
let queueIds = [];
let serverMetrics = null;
const metrics = { rtts: [], pollsOk: 0, pollsErr: 0 };
const traces = new Map(); // "rootId:agent" -> { lines, status, secs, ... }
const runLoaded = new Map(); // "taskId:agent" -> how many latest events are mounted (lazy-loaded upward)
const perf = {
    renderMs: [], frames: [], longTasks: [],
    stateBytes: 0, nodes: 0, lastScrollP50: 0, lastScrollP95: 0,
    push(list, v, cap) { list.push(v); if (list.length > (cap || 60))
        list.shift(); },
    p(list, q) { if (!list.length)
        return 0; const a = [...list].sort((x, y) => x - y); return Math.round(a[Math.min(a.length - 1, Math.floor(a.length * q))] * 10) / 10; },
};
if ('PerformanceObserver' in window) {
    try {
        new PerformanceObserver(list => {
            list.getEntries().forEach(e => perf.push(perf.longTasks, Math.round(e.duration), 20));
        }).observe({ type: 'longtask', buffered: true });
    }
    // code-lint: allow(taste.swallowed-failure) - longtask PerformanceObserver is optional telemetry
    catch (e) { }
}
let frameSampling = false, frameStopTimer = null;
function sampleFrames() {
    if (frameSampling)
        return;
    frameSampling = true;
    let last = performance.now();
    const tick = () => {
        const now = performance.now();
        perf.push(perf.frames, Math.round((now - last) * 10) / 10, 180);
        last = now;
        if (frameSampling)
            requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
}
const store = {
    get(k, d) { try {
        const v = localStorage.getItem('relay.' + k);
        return v === null ? d : JSON.parse(v);
    }
    catch (e) {
        return d;
    } },
    set(k, v) {
        try {
            localStorage.setItem('relay.' + k, JSON.stringify(v));
        }
        // code-lint: allow(taste.swallowed-failure) - localStorage quota or private-mode failure keeps in-memory state
        catch (e) { }
    },
};
readMark = store.get('read', null);
apLocks = store.get('apLocks', {}) || {};
askLocks = store.get('askLocks', {}) || {};
const dismissedNeeds = new Map(Object.entries(store.get('dismissedNeeds', {}) || {}).map(([k, v]) => [Number(k), Number(v)]));
function saveDismissedNeeds() {
    store.set('dismissedNeeds', Object.fromEntries([...dismissedNeeds.entries()].slice(-300)));
}
const dismissedTodos = new Set(Array.isArray(store.get('dismissedTodosV2', [])) ? store.get('dismissedTodosV2', []) : []);
const saveDismissedTodos = () => store.set('dismissedTodosV2', [...dismissedTodos].slice(-300));
const trackedTodos = { ...(store.get('trackedTodos', {}) || {}) };
const saveTrackedTodos = () => store.set('trackedTodos', trackedTodos);
let latestAutoTodos = [];
const savedAlerts = store.get('alerts', null);
alertsOn = savedAlerts === null
    ? (typeof Notification !== 'undefined' && Notification.permission === 'granted')
    : !!savedAlerts;
const savedView = store.get('view', 'feed');
view = (savedView === 'board' || savedView === 'dag') ? savedView : 'feed';
activeRoom = store.get('room', '') || '';
async function api(path, opts = {}) {
    const t0 = performance.now();
    const r = await fetch(base + '/api' + path, {
        credentials: 'same-origin', ...opts,
        headers: { 'Content-Type': 'application/json', ...(opts.headers || {}) }
    });
    const rtt = Math.round(performance.now() - t0);
    if (path === '/state') {
        metrics.rtts.push(rtt);
        if (metrics.rtts.length > 60)
            metrics.rtts.shift();
    }
    if (r.status === 401) {
        showLogin('Session expired. Sign in again.');
        throw new Error('unauthorized');
    }
    if (!r.ok) {
        let d = '';
        try {
            const j = await r.json();
            d = j && j.error ? j.error : '';
        }
        // code-lint: allow(taste.swallowed-failure) - non-JSON error body falls back to HTTP status
        catch (e) { }
        throw new Error(d || ('HTTP ' + r.status));
    }
    return r.json();
}
function showLogin(msg) {
    authenticated = false;
    stateSince = 0;
    $('app').classList.add('hide');
    $('login').classList.add('show');
    if (timer) {
        clearTimeout(timer);
        timer = null;
    }
    $('loginMsg').textContent = msg || '';
    const f = document.querySelector('.otp-row input');
    if (f)
        f.focus();
}
let pollDelay = 1500;
function showApp() {
    authenticated = true;
    stateSince = 0;
    firstLoad = true;
    lastStructKey = '';
    lastStripKey = '';
    lastAgentsKey = '';
    lastAgentsRenderKey = '';
    $('login').classList.remove('show');
    $('app').classList.remove('hide');
    if (!timer) {
        pollDelay = 1500;
        scheduleNext();
    }
}
function scheduleNext() {
    timer = setTimeout(async () => {
        timer = null;
        if (!authenticated)
            return;
        await load();
        const failing = metrics.pollsErr > 0 && metrics.pollsOk === 0;
        $('offlineBar').classList.toggle('show', failing);
        if (failing)
            $('offlineTxt').textContent = `Reconnecting… (${metrics.pollsErr} failed polls)`;
        // A hidden tab polls slowly on purpose: desktop notifications are the only
        // consumer of a background poll, so 20s keeps them timely while cutting
        // the poll rate by >10x against the foreground cadence.
        pollDelay = nextPollDelay(document.hidden, failing, pollDelay);
        if (authenticated)
            scheduleNext();
    }, pollDelay);
}
/* ---------- login ---------- */
const boxes = [...document.querySelectorAll('.otp-row input')];
const otp = () => boxes.map(b => b.value).join('');
let submitting = false;
boxes.forEach((b, i) => {
    b.addEventListener('input', () => {
        b.value = b.value.replace(/\D/g, '').slice(-1);
        if (b.value && i < 5)
            boxes[i + 1].focus();
        if (otp().length === 6)
            submitLogin();
    });
    b.addEventListener('keydown', (e) => {
        if (e.key === 'Backspace' && !b.value && i > 0)
            boxes[i - 1].focus();
        if (e.key === 'Enter')
            submitLogin();
    });
    b.addEventListener('paste', (e) => {
        const t = (e.clipboardData.getData('text') || '').replace(/\D/g, '').slice(0, 6);
        if (!t)
            return;
        e.preventDefault();
        boxes.forEach((x, k) => { x.value = t[k] || ''; });
        if (t.length === 6)
            submitLogin();
        else
            boxes[Math.min(t.length, 5)].focus();
    });
});
async function submitLogin() {
    const code = otp();
    if (code.length !== 6 || submitting)
        return;
    submitting = true;
    $('loginBtn').disabled = true;
    $('loginMsg').textContent = '';
    try {
        const r = await fetch(base + '/api/auth/login', {
            method: 'POST', credentials: 'same-origin',
            headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ code })
        });
        if (!r.ok) {
            const j = await r.json().catch(() => ({}));
            throw new Error(j.error || 'Invalid code');
        }
        boxes.forEach(b => { b.value = ''; });
        showApp();
        load();
    }
    catch (e) {
        const c = $('loginCard');
        c.classList.remove('shake');
        void c.offsetWidth;
        c.classList.add('shake');
        boxes.forEach(b => { b.value = ''; });
        boxes[0].focus();
        $('loginMsg').textContent = e.message;
    }
    finally {
        submitting = false;
        $('loginBtn').disabled = false;
    }
}
$('loginBtn').onclick = submitLogin;
$('logout').onclick = async () => {
    try {
        await fetch(base + '/api/auth/logout', { method: 'POST', credentials: 'same-origin' });
    }
    // code-lint: allow(taste.swallowed-failure) - logout request is best-effort; local UI resets regardless
    catch (e) { }
    showLogin('');
};
/* ---------- panels & UX telemetry ---------- */
const uxTelemetry = UxTelemetry.load();
const autoUiMetrics = AutoUiMetrics.load();
setAutoUiMetricsObserver((ev) => {
    if (ev.kind === 'block')
        autoUiMetrics.recordBlock(ev.pred, !!ev.rejected);
    else
        autoUiMetrics.recordLang(ev.pred);
});
window.__relayAutoUiMetrics = () => autoUiMetrics.summary();
window.__relayAutoUiExport = () => autoUiMetrics.exportJsonl();
setRenderLintObserver((issues) => {
    uxTelemetry.track('render_lint_issue', { issue: issues[0]?.slice(0, 64) || 'unknown', count: issues.length });
});
function trackUx(action, meta) {
    uxTelemetry.track(action, meta);
}
function setInspOpen(open) {
    document.body.classList.toggle('insp-open', open);
    if (open)
        trackUx('agents_drawer_open');
}
if (typeof ResizeObserver === 'function') {
    const followBottom = new ResizeObserver(() => {
        if (!follow || anchoring)
            return;
        const sc = $('feedScroll');
        if (sc.scrollHeight - sc.scrollTop - sc.clientHeight < 400)
            sc.scrollTop = sc.scrollHeight;
    });
    followBottom.observe($('timeline'));
    const fitObserver = new ResizeObserver(() => { fitRunBodies(); });
    fitObserver.observe($('feedScroll'));
}
window.addEventListener('resize', () => fitRunBodies());
$('probeToggle').onclick = () => {
    showProbes = !showProbes;
    store.set('probes', showProbes);
    $('probeToggle').classList.toggle('off', !showProbes);
    withAnchor(() => { lastStructKey = ''; renderTimeline(true); });
};
$('probeToggle').classList.toggle('off', !showProbes);
if ($('signalToggle')) {
    $('signalToggle').onclick = () => {
        signalOnly = !signalOnly;
        store.set('signal_only', signalOnly);
        $('signalToggle').classList.toggle('off', !signalOnly);
        $('signalToggle').classList.toggle('on', signalOnly);
        paintSignalToggle();
        withAnchor(() => { lastStructKey = ''; renderTimeline(true); });
    };
    $('signalToggle').classList.toggle('off', !signalOnly);
    $('signalToggle').classList.toggle('on', signalOnly);
    paintSignalToggle();
}
$('viewToggle').querySelectorAll('[data-view]').forEach(b => b.onclick = () => {
    const v = b.getAttribute('data-view');
    trackUx('view_switch', { view: v || '' });
    setView(v);
});
paintView();
$('inspToggle')?.addEventListener('click', () => setInspOpen(!document.body.classList.contains('insp-open')));
$('inspClose')?.addEventListener('click', () => setInspOpen(false));
$('inspBackdrop')?.addEventListener('click', () => setInspOpen(false));
function setMobileTab(tab) {
    document.body.setAttribute('data-mtab', tab);
    document.querySelectorAll('.m-tab').forEach(b => b.classList.toggle('on', b.getAttribute('data-mtab') === tab));
    trackUx('mobile_tab_switch', { tab });
}
document.querySelectorAll('.m-tab').forEach(b => { b.onclick = () => setMobileTab(b.getAttribute('data-mtab')); });
/* ---------- rooms ---------- */
const defaultTarget = () => activeRoom !== 'all' ? activeRoom
    : ((state.groups && state.groups[0]) ? '#' + state.groups[0].name : '*');
function focusedThreadAgent(rootId) {
    if (!rootId)
        return '';
    const th = collectThreads().find(x => x.root.id === rootId);
    if (!th)
        return '';
    const live = [...th.progress.keys()][0];
    if (live)
        return live;
    const latestReport = [...th.replies].reverse().find((x) => x.kind === 'report');
    return latestReport ? latestReport.from : '';
}
function composerTarget(bodyText) {
    const raw = typeof bodyText === 'string' ? bodyText : (bodyEl ? bodyEl.value : '');
    const known = new Set((state.agents || []).map((a) => a.name));
    const ms = [...raw.matchAll(/(^|[\s(])@([A-Za-z0-9._-]+)/g)].map(x => x[2]).filter(n => known.has(n));
    const th = focusRoot
        ? collectThreads().find(t => t.root.id === focusRoot)
        : (replyTo ? threadOfMessage(replyTo.id) : null);
    const threadRootId = th ? th.root.id : 0;
    const boundAgent = threadRootId ? focusedThreadAgent(threadRootId) : '';
    const isLive = !!(th && th.progress.size);
    const fallback = defaultTarget();
    let to;
    if (ms.length)
        to = [...new Set(ms)].map(n => '@' + n);
    else if (boundAgent)
        to = ['@' + boundAgent];
    else if (activeRoom.startsWith('@'))
        to = [activeRoom];
    else
        to = [fallback];
    const replyToId = replyTo ? replyTo.id : (focusRoot || 0);
    const label = to.join(', ');
    return { to, replyToId, threadRootId, boundAgent, isLive, label };
}
const bodyEl = $('c-body');
let composerExpanded = false;
let composerHistory = normalizeComposerHistory(store.get('composerHistory', {}));
let historyKey = '';
let historyCursor = { index: LIVE_DRAFT_INDEX, draft: '' };
let historyNavLock = false;
function paintComposerExpanded() {
    const comp = bodyEl ? bodyEl.closest('.composer') : null;
    if (comp)
        comp.classList.toggle('expanded', composerExpanded);
    const mini = $('composerMini');
    if (mini)
        mini.setAttribute('aria-expanded', String(composerExpanded));
}
function keepFeedAnchored(mutate) {
    const sc = $('feedScroll');
    const stick = !!sc && (follow || (sc.scrollHeight - sc.scrollTop - sc.clientHeight < 32));
    const prevTop = sc ? sc.scrollTop : 0;
    mutate();
    if (!sc)
        return;
    const align = () => {
        if (stick)
            sc.scrollTop = sc.scrollHeight;
        else
            sc.scrollTop = prevTop;
    };
    align();
    if (typeof requestAnimationFrame === 'function')
        requestAnimationFrame(align);
}
function expandComposer(focus = true) {
    const wasExpanded = composerExpanded;
    composerExpanded = true;
    keepFeedAnchored(() => {
        paintComposerExpanded();
        if (!wasExpanded)
            syncInput();
    });
    if (focus && bodyEl) {
        bodyEl.focus();
        try {
            const end = bodyEl.value.length;
            bodyEl.setSelectionRange(end, end);
        }
        catch { }
    }
}
function collapseComposer() {
    if (!composerExpanded)
        return;
    composerExpanded = false;
    hideMention();
    keepFeedAnchored(() => paintComposerExpanded());
    const mini = $('composerMini');
    if (mini && typeof mini.focus === 'function')
        mini.focus();
}
function activeHistoryEntries() {
    const key = historyKey || composerHistoryKey(composerTarget().to, activeRoom);
    const entries = Array.isArray(composerHistory[key]) ? composerHistory[key] : [];
    return { key, entries };
}
function paintHistoryButtons() {
    const prev = $('histPrevBtn');
    const next = $('histNextBtn');
    if (!prev || !next)
        return;
    const { entries } = activeHistoryEntries();
    const has = entries.length > 0;
    prev.hidden = !has;
    next.hidden = !has;
    prev.disabled = !has || historyCursor.index === 0;
    next.disabled = !has || historyCursor.index === LIVE_DRAFT_INDEX;
    prev.title = has ? `Previous input (↑) · ${entries.length} saved` : 'Previous input (↑)';
    next.title = 'Next input (↓)';
}
function applyHistoryValue(value) {
    historyNavLock = true;
    bodyEl.value = value;
    syncInput();
    historyNavLock = false;
    try {
        const end = bodyEl.value.length;
        bodyEl.setSelectionRange(end, end);
    }
    catch { }
}
function stepComposerHistoryNav(dir) {
    const { key, entries } = activeHistoryEntries();
    if (!entries.length)
        return false;
    historyKey = key;
    if (dir === 'up' && historyCursor.index === LIVE_DRAFT_INDEX) {
        historyCursor = { ...historyCursor, draft: bodyEl.value };
    }
    const res = stepComposerHistory(entries, historyCursor, dir);
    if (res.value === null)
        return false;
    historyCursor = res.cursor;
    applyHistoryValue(res.value);
    return true;
}
function updateHint() {
    const ct = composerTarget();
    const nextHistoryKey = composerHistoryKey(ct.to, activeRoom);
    if (!historyNavLock && nextHistoryKey !== historyKey) {
        historyKey = nextHistoryKey;
        historyCursor = { index: LIVE_DRAFT_INDEX, draft: '' };
    }
    paintHistoryButtons();
    const mini = $('composerMini');
    const miniText = $('composerMiniText');
    if (mini)
        mini.classList.toggle('bound', !!(focusRoot || replyTo));
    if (miniText) {
        miniText.textContent = focusRoot
            ? `Continue #${focusRoot} · ${ct.label}…`
            : (replyTo && ct.threadRootId)
                ? `Reply #${replyTo.id} · ${ct.label}…`
                : (activeRoom.startsWith('@') ? `Message ${ct.label}…` : `Message ${ct.label}… @ to address one agent`);
    }
    const sBar = $('sessionBar');
    const sCtx = $('sessionCtx');
    const sLoc = $('sessionLocateBtn');
    const sClr = $('sessionClearBtn');
    if (focusRoot) {
        $('targetHint').textContent = `→ ${ct.label} · #${focusRoot} · session bound${ct.isLive ? ' · running' : ''}`;
        $('c-body').placeholder = ct.isLive
            ? `Enter queues for ${ct.label} after this turn · /steer interrupts now`
            : `Continue #${focusRoot} with ${ct.label} in bound session…`;
        if (sBar && sCtx) {
            sBar.classList.add('bound');
            sCtx.textContent = replyTo && replyTo.id !== focusRoot
                ? `↳ Session #${focusRoot} · reply #${replyTo.id} · ${ct.label}`
                : `↳ Session #${focusRoot} · ${ct.label}${ct.isLive ? ' · running' : ' · bound'}`;
        }
        if (sLoc)
            sLoc.hidden = false;
        if (sClr) {
            sClr.hidden = false;
            sClr.title = 'Exit session binding and compose in channel';
        }
    }
    else if (replyTo && ct.threadRootId) {
        $('targetHint').textContent = `→ ${ct.label} · reply #${replyTo.id}`;
        $('c-body').placeholder = `Reply to #${replyTo.id} (${ct.label})…`;
        if (sBar && sCtx) {
            sBar.classList.add('bound');
            sCtx.textContent = `↳ Reply #${replyTo.id} in Session #${ct.threadRootId} · ${ct.label}`;
        }
        if (sLoc)
            sLoc.hidden = false;
        if (sClr) {
            sClr.hidden = false;
            sClr.title = 'Cancel reply and compose in channel';
        }
    }
    else {
        $('targetHint').textContent = activeRoom.startsWith('@') ? `→ ${ct.label} (direct)` : `→ ${ct.label} (new thread)`;
        $('c-body').placeholder = activeRoom.startsWith('@')
            ? `Direct task to ${ct.label}…`
            : `Broadcast to ${ct.label}…  @ to address one agent`;
        if (sBar && sCtx) {
            sBar.classList.remove('bound');
            sCtx.textContent = activeRoom.startsWith('@')
                ? `Direct · ${ct.label}`
                : `New thread · ${ct.label}`;
        }
        if (sLoc)
            sLoc.hidden = true;
        if (sClr)
            sClr.hidden = true;
    }
}
/* An agent belongs to a channel when the channel lists it as a member (or the
 * agent declares the channel itself). Everything else is not hidden, but it
 * does not get a full card in a channel it does not work in. */
const isRealAgent = (a) => !!a && !a.closed && a.name && a.name !== 'lead' && (!!a.harness || !!a.reg_idx || Number(a.slots || 0) > 0);
function channelScope() {
    // A closed agent or auto-stubbed human mailbox (e.g. `lead` with no harness/slots)
    // is never shown as an agent in the roster, header, or mention menu.
    const agents = (state.agents || []).filter(isRealAgent);
    if (!activeRoom.startsWith('#'))
        return { group: null, members: agents, others: [] };
    const name = activeRoom.slice(1);
    const group = (state.groups || []).find(g => g.name === name) || null;
    if (!group)
        return { group: null, members: agents, others: [] };
    const listed = new Set(group.members || []);
    const members = agents.filter(a => listed.has(a.name) || (a.groups || []).includes(name));
    const seen = new Set(members.map(a => a.name));
    return { group, members, others: agents.filter(a => !seen.has(a.name)) };
}
function selectRoom(room) {
    trackUx('room_switch');
    activeRoom = room;
    lastStructKey = '';
    threadWindow = THREAD_WINDOW;
    store.set('room', room);
    if (focusRoot)
        focusTask(0);
    setMobileTab('chat');
    updateClusterText();
    updateHint();
    renderRooms();
    renderAgents();
    renderTimeline(true);
}
function renderRooms() {
    const items = [{ id: 'all', label: 'All' }];
    (state.groups || []).forEach(g => items.push({ id: '#' + g.name, label: '#' + g.name }));
    // Agent chips follow the channel scope: a wall of unrelated @names is noise.
    const scope = channelScope();
    const chips = scope.members.length && scope.group ? scope.members : (state.agents || []).filter(isRealAgent);
    chips.filter(isRealAgent).forEach(a => items.push({ id: '@' + a.name, label: '@' + a.name, dot: a.pending ? 'busy' : (a.online ? 'on' : '') }));
    $('roomStrip').innerHTML = items.map(i => `<button type="button" class="r-chip ${activeRoom === i.id ? 'active' : ''}" data-room="${esc(i.id)}">${i.dot ? `<span class="dot ${i.dot}"></span>` : ''}${esc(i.label)}</button>`).join('');
    $('roomStrip').querySelectorAll('[data-room]').forEach(b => { b.onclick = () => selectRoom(b.getAttribute('data-room')); });
}
/* ---------- composer ---------- */
let composerPreviewOn = false;
let pendingImages = [];
let imageSeq = 0;
const composerEl = bodyEl ? bodyEl.closest('.composer') : null;
const attachStripEl = $('attachStrip');
const imageInputEl = $('imageInput');
function formatAttachSize(bytes) {
    const n = Number(bytes) || 0;
    if (n >= 1024 * 1024)
        return (n / (1024 * 1024)).toFixed(1) + ' MB';
    return Math.max(1, Math.round(n / 1024)) + ' KB';
}
function composeDraftBody() {
    return composeMessageWithImages(bodyEl.value, pendingImages);
}
function paintAttachStrip() {
    if (!attachStripEl)
        return;
    attachStripEl.hidden = pendingImages.length === 0;
    attachStripEl.innerHTML = pendingImages.map(img => `
      <div class="attach-chip" role="listitem" data-attach-id="${esc(img.id)}" title="${esc(img.name)} · ${esc(formatAttachSize(img.size))}">
        <img class="attach-thumb" src="${esc(img.dataUrl)}" alt="${esc(img.name)}"/>
        <button type="button" class="attach-x" data-remove-attach="${esc(img.id)}" title="Remove image" aria-label="Remove ${esc(img.name)}">×</button>
      </div>`).join('');
    attachStripEl.querySelectorAll('[data-remove-attach]').forEach((btn) => {
        btn.onclick = () => {
            pendingImages = removePendingImage(pendingImages, btn.getAttribute('data-remove-attach'));
            paintAttachStrip();
            syncInput();
            trackUx('composer_image_remove');
        };
    });
}
function addImageFiles(files) {
    const list = Array.from(files || []);
    if (!list.length)
        return;
    expandComposer(true);
    const candidates = [];
    const rejected = [];
    let pendingReads = 0;
    const finish = () => {
        const admission = admitPendingImages(pendingImages, candidates, bodyEl.value);
        pendingImages = admission.pending;
        const allRejected = rejected.concat(admission.rejected);
        paintAttachStrip();
        syncInput();
        if (allRejected.length) {
            const msg = describeImageRejection(allRejected[0]);
            $('err').textContent = allRejected.length > 1 ? `${msg} (+${allRejected.length - 1} more)` : msg;
            trackUx('composer_image_reject');
        }
        else {
            $('err').textContent = '';
            trackUx('composer_image_add');
        }
    };
    for (const file of list) {
        const name = String((file && file.name) || 'image');
        const meta = validateImageFileMeta({ name, mime: file && file.type, size: file && file.size });
        if (!meta.ok) {
            rejected.push({ name, reason: meta.reason || 'bad-data' });
            continue;
        }
        pendingReads++;
        const reader = new FileReader();
        reader.onload = () => {
            const raw = typeof reader.result === 'string' ? reader.result : '';
            const dataUrl = alignImageDataUrlMime(raw, meta.mime);
            candidates.push({ id: 'img-' + (++imageSeq), name, mime: meta.mime || '', size: Number(file.size), dataUrl });
            if (--pendingReads === 0)
                finish();
        };
        reader.onerror = () => {
            rejected.push({ name, reason: 'bad-data' });
            if (--pendingReads === 0)
                finish();
        };
        reader.readAsDataURL(file);
    }
    if (pendingReads === 0)
        finish();
}
function clipboardImageFiles(clipboard) {
    const out = [];
    if (!clipboard)
        return out;
    if (clipboard.items && clipboard.items.length) {
        for (const item of Array.from(clipboard.items)) {
            if (item && item.kind === 'file' && String(item.type || '').startsWith('image/')) {
                const f = item.getAsFile && item.getAsFile();
                if (f)
                    out.push(f);
            }
        }
    }
    if (!out.length && clipboard.files && clipboard.files.length) {
        for (const f of Array.from(clipboard.files)) {
            if (f && String(f.type || '').startsWith('image/'))
                out.push(f);
        }
    }
    return out;
}
if (composerEl) {
    composerEl.addEventListener('paste', (ev) => {
        const files = clipboardImageFiles(ev.clipboardData);
        if (!files.length)
            return;
        ev.preventDefault();
        addImageFiles(files);
    });
    composerEl.addEventListener('dragover', (ev) => {
        const dt = ev.dataTransfer;
        const types = dt && dt.types ? Array.from(dt.types) : [];
        if (!types.includes('Files'))
            return;
        ev.preventDefault();
        if (dt)
            dt.dropEffect = 'copy';
        composerEl.classList.add('dropping');
    });
    composerEl.addEventListener('dragleave', (ev) => {
        const next = ev.relatedTarget;
        if (next && composerEl.contains(next))
            return;
        composerEl.classList.remove('dropping');
    });
    composerEl.addEventListener('drop', (ev) => {
        composerEl.classList.remove('dropping');
        const files = ev.dataTransfer && ev.dataTransfer.files ? Array.from(ev.dataTransfer.files) : [];
        if (!files.length)
            return;
        ev.preventDefault();
        addImageFiles(files);
    });
}
const attachBtn = $('attachBtn');
if (attachBtn && imageInputEl) {
    attachBtn.onclick = () => { expandComposer(true); imageInputEl.click(); };
}
if (imageInputEl) {
    imageInputEl.addEventListener('change', () => {
        const files = imageInputEl.files ? Array.from(imageInputEl.files) : [];
        if (files.length)
            addImageFiles(files);
        imageInputEl.value = '';
    });
}
paintComposerExpanded();
const composerMini = $('composerMini');
if (composerMini)
    composerMini.onclick = () => expandComposer(true);
const composerCollapseBtn = $('composerCollapseBtn');
if (composerCollapseBtn)
    composerCollapseBtn.onclick = () => collapseComposer();
const histPrevBtn = $('histPrevBtn');
if (histPrevBtn)
    histPrevBtn.onclick = () => { stepComposerHistoryNav('up'); bodyEl.focus(); };
const histNextBtn = $('histNextBtn');
if (histNextBtn)
    histNextBtn.onclick = () => { stepComposerHistoryNav('down'); bodyEl.focus(); };
function paintComposerMeta() {
    const countEl = $('composerCount');
    if (countEl) {
        const bytes = utf8Bytes(composeDraftBody());
        countEl.textContent = bytes >= 1024 ? `${(bytes / 1024).toFixed(1)} KB` : `${bytes} B`;
        countEl.classList.toggle('warn', bytes > 1024 * 1024);
        countEl.classList.toggle('over', bytes > MAX_MESSAGE_BYTES);
        countEl.title = `UTF-8 ${bytes} B / 2 MiB message limit`;
    }
    if (composerPreviewOn) {
        const prev = $('composerPreview');
        const draft = composeDraftBody();
        if (prev)
            prev.innerHTML = draft.trim()
                ? fmtBody(draft)
                : '<span class="composer-preview-empty">Preview appears here — rendered exactly as it will appear in the feed.</span>';
    }
}
function syncInput() {
    bodyEl.style.height = 'auto';
    const cap = Math.min(420, Math.max(180, Math.round(window.innerHeight * 0.45)));
    bodyEl.style.height = Math.min(bodyEl.scrollHeight, cap) + 'px';
    $('c-send').disabled = (!bodyEl.value.trim() && pendingImages.length === 0) || !authenticated;
    updateHint();
    updateMention();
    paintComposerMeta();
}
function applyComposerAction(action) {
    const r = applyMarkdownAction(bodyEl.value, bodyEl.selectionStart, bodyEl.selectionEnd, action);
    bodyEl.value = r.value;
    bodyEl.focus();
    if (typeof bodyEl.setSelectionRange === 'function')
        bodyEl.setSelectionRange(r.start, r.end);
    syncInput();
    trackUx('composer_fmt_' + action);
}
const composerTools = $('composerTools');
if (composerTools)
    composerTools.querySelectorAll('[data-md-action]').forEach((btn) => {
        btn.onclick = () => applyComposerAction(btn.getAttribute('data-md-action'));
    });
const previewToggle = $('composerPreviewToggle');
if (previewToggle)
    previewToggle.onclick = () => {
        composerPreviewOn = !composerPreviewOn;
        previewToggle.setAttribute('aria-pressed', String(composerPreviewOn));
        const plbl = previewToggle.querySelector('.composer-preview-label');
        if (plbl)
            plbl.textContent = composerPreviewOn ? 'Edit' : 'Preview';
        const prev = $('composerPreview');
        if (prev)
            prev.hidden = !composerPreviewOn;
        const comp = bodyEl.closest('.composer');
        if (comp)
            comp.classList.toggle('previewing', composerPreviewOn);
        paintComposerMeta();
        if (!composerPreviewOn)
            bodyEl.focus();
        trackUx('composer_preview_' + (composerPreviewOn ? 'on' : 'off'));
    };
bodyEl.addEventListener('input', () => {
    historyKey = '';
    historyCursor = { index: LIVE_DRAFT_INDEX, draft: '' };
    syncInput();
});
bodyEl.addEventListener('keydown', e => {
    if ((e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey) {
        const k = String(e.key || '').toLowerCase();
        const act = k === 'b' ? 'bold' : k === 'i' ? 'italic' : k === 'k' ? 'code' : '';
        if (act) {
            e.preventDefault();
            applyComposerAction(act);
            return;
        }
    }
    if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') {
        e.preventDefault();
        send();
        return;
    }
    if (menuOpen()) {
        if (e.key === 'ArrowDown') {
            e.preventDefault();
            moveMention(1);
            return;
        }
        if (e.key === 'ArrowUp') {
            e.preventDefault();
            moveMention(-1);
            return;
        }
        if (e.key === 'Enter' || e.key === 'Tab') {
            e.preventDefault();
            pickMention(mentionIdx);
            return;
        }
        if (e.key === 'Escape') {
            hideMention();
            return;
        }
    }
    if (!menuOpen() && !e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey && !e.isComposing && (e.key === 'ArrowUp' || e.key === 'ArrowDown')) {
        const atStart = bodyEl.selectionStart === 0 && bodyEl.selectionEnd === 0;
        const atEnd = bodyEl.selectionStart === bodyEl.value.length && bodyEl.selectionEnd === bodyEl.value.length;
        if ((e.key === 'ArrowUp' && atStart) || (e.key === 'ArrowDown' && atEnd)) {
            if (stepComposerHistoryNav(e.key === 'ArrowUp' ? 'up' : 'down')) {
                e.preventDefault();
                return;
            }
        }
    }
    if (e.key === 'Escape' && !menuOpen()) {
        e.preventDefault();
        collapseComposer();
        return;
    }
    if (e.key === 'Enter' && !e.shiftKey && !e.altKey && !e.isComposing) {
        e.preventDefault();
        send();
    }
});
$('atBtn').onclick = () => {
    if (bodyEl.value && !bodyEl.value.endsWith(' '))
        bodyEl.value += ' ';
    bodyEl.value += '@';
    bodyEl.focus();
    syncInput();
    showMention();
};
$('kindSeg').querySelectorAll('[data-kind]').forEach(b => {
    b.onclick = () => { kind = b.getAttribute('data-kind'); $('kindSeg').querySelectorAll('[data-kind]').forEach(x => x.classList.toggle('on', x === b)); };
});
let mentionIdx = 0, mentionQuery = null;
/* In a channel you can only address its members: the channel decides who is
 * reachable, and the mailbox narrows recipients to whoever is named. */
const candidates = () => {
    const scope = channelScope();
    const pool = scope.group ? scope.members : (state.agents || []);
    const q = (mentionQuery || '').toLowerCase();
    return pool.filter((a) => isRealAgent(a) && (!q || a.name.toLowerCase().includes(q)));
};
const menuOpen = () => $('mentionMenu').classList.contains('show');
function showMention() {
    const items = candidates();
    if (!items.length) {
        hideMention();
        return;
    }
    mentionIdx = Math.min(mentionIdx, items.length - 1);
    $('mentionMenu').innerHTML = items.map((a, i) => {
        const busy = (runningByAgent.get(a.name) || []).length;
        const slots = a.slots || 1;
        const slotInfo = slots > 1 ? ` · ${busy}/${slots} slots` : (busy ? ' · busy' : '');
        return `
      <button type="button" class="m-opt ${i === mentionIdx ? 'sel' : ''}" data-idx="${i}">
        <span class="sigil" style="background:${hue(a.name)}">${esc(initials(a.name))}</span>
        <span class="meta"><span class="nm">@${esc(a.name)}</span><span class="sub">${esc((a.harness || 'agent') + slotInfo)}</span></span>
        <span class="dot ${busy || a.pending ? 'busy' : (a.online ? 'on' : '')}"></span>
      </button>`;
    }).join('');
    $('mentionMenu').querySelectorAll('[data-idx]').forEach(b => {
        b.onmousedown = e => { e.preventDefault(); pickMention(Number(b.getAttribute('data-idx'))); };
    });
    $('mentionMenu').classList.add('show');
}
function hideMention() { mentionQuery = null; $('mentionMenu').classList.remove('show'); }
function moveMention(d) { const n = candidates().length; if (!n)
    return; mentionIdx = (mentionIdx + d + n) % n; showMention(); }
function pickMention(i) {
    const a = candidates()[i];
    if (!a)
        return;
    const v = bodyEl.value;
    const at = v.lastIndexOf('@');
    bodyEl.value = (at >= 0 ? v.slice(0, at) : v + ' ') + '@' + a.name + ' ';
    hideMention();
    bodyEl.focus();
    syncInput();
}
function updateMention() {
    const v = bodyEl.value;
    const at = v.lastIndexOf('@');
    if (at < 0 || /\s/.test(v.slice(at + 1))) {
        if (menuOpen())
            hideMention();
        return;
    }
    const q = v.slice(at + 1).toLowerCase();
    if (q !== mentionQuery) {
        mentionQuery = q;
        mentionIdx = 0;
    }
    if (!candidates().some(a => a.name.toLowerCase().includes(q))) {
        hideMention();
        return;
    }
    showMention();
}
function threadOfMessage(msgId) {
    if (!msgId)
        return null;
    const threads = collectThreads();
    return threads.find(t => t.root.id === msgId || t.replies.some((r) => r.id === msgId)) || null;
}
function setReply(m, focus = true) {
    if (!m) {
        replyTo = null;
        $('replyBar').classList.remove('show');
        updateHint();
        return;
    }
    const th = threadOfMessage(m.id);
    if (th && focus && focusRoot !== th.root.id) {
        openTask(th.root.id);
    }
    // In focused mode, the top focusBar already represents the root thread.
    // Only show the secondary replyBar when targeting a specific child message.
    if (th && focusRoot === th.root.id && m.id === th.root.id) {
        replyTo = null;
        $('replyBar').classList.remove('show');
    }
    else {
        replyTo = m;
        $('replyTxt').textContent = `Replying to #${m.id} (${m.from}): ${oneLine(m.body || '', 260)}`;
        $('replyBar').classList.add('show');
    }
    updateHint();
    if (focus)
        expandComposer(true);
}
$('clearReply').onclick = () => setReply(null);
if ($('sessionLocateBtn')) {
    $('sessionLocateBtn').onclick = () => {
        const targetId = replyTo ? Number(replyTo.id) : focusRoot;
        if (!targetId)
            return;
        const el = document.querySelector(`[data-msg-id="${CSS.escape(String(targetId))}"]`);
        if (el) {
            el.scrollIntoView({ block: 'center', behavior: 'smooth' });
            el.classList.add('upd-target');
            window.setTimeout(() => el.classList.remove('upd-target'), 1300);
        }
        else if (replyTo) {
            const th = threadOfMessage(replyTo.id);
            if (th)
                openTask(th.root.id);
        }
        trackUx('session_locate');
    };
}
if ($('sessionClearBtn')) {
    $('sessionClearBtn').onclick = () => {
        if (replyTo) {
            setReply(null, false);
        }
        else if (focusRoot) {
            closeFocus();
        }
        expandComposer(true);
        trackUx('session_unbind');
    };
}
function insertMention(name) {
    const v = bodyEl.value;
    bodyEl.value = v + (v && !v.endsWith(' ') ? ' ' : '') + '@' + name + ' ';
    expandComposer(true);
    syncInput();
}
let sending = false;
async function send() {
    if (sending)
        return;
    const typed = bodyEl.value;
    if (!typed.trim() && pendingImages.length === 0)
        return;
    sending = true;
    $('c-send').disabled = true;
    $('err').textContent = '';
    try {
        // Slash commands in the composer for keyboard-first control.
        const trimmed = typed.trim();
        if (trimmed.startsWith('/')) {
            const sp = trimmed.indexOf(' ');
            const cmd = (sp >= 0 ? trimmed.slice(1, sp) : trimmed.slice(1)).toLowerCase();
            const rest = sp >= 0 ? trimmed.slice(sp + 1).trim() : '';
            const th = focusRoot
                ? collectThreads().find(t => t.root.id === focusRoot)
                : (replyTo ? threadOfMessage(replyTo.id) : null);
            const tid = th ? th.root.id : 0;
            const agent = tid ? focusedThreadAgent(tid) : '';
            if (['stop', 'steer', 'compact', 'done', 'review', 'open', 'rerun'].includes(cmd)) {
                if (!tid) {
                    toast(`Focus or reply to a task before using /${cmd}`);
                    return;
                }
                if (cmd === 'steer' && !rest) {
                    toast('Usage: /steer <new instruction>');
                    return;
                }
                bodyEl.value = '';
                hideMention();
                syncInput();
                if (cmd === 'stop') {
                    const pm = th && agent ? th.progress.get(agent) : null;
                    const sid = (pm && pm.reply_to) ? pm.reply_to : tid;
                    if (agent)
                        await stopTask(agent, sid);
                    else
                        toast('No active agent on this task');
                }
                else if (cmd === 'steer') {
                    await steerTask(agent, tid, rest);
                }
                else if (cmd === 'compact') {
                    await compactSession(agent, tid);
                }
                else if (cmd === 'rerun') {
                    await rerunTask(tid, agent);
                }
                else {
                    await postStatus(tid, cmd, agent);
                }
                return;
            }
        }
        const body = composeDraftBody();
        if (!body.trim())
            return;
        if (utf8Bytes(body) > MAX_MESSAGE_BYTES) {
            $('err').textContent = 'Message exceeds 2 MiB (images included).';
            return;
        }
        const ct = composerTarget(typed);
        const sentKey = composerHistoryKey(ct.to, activeRoom);
        await api('/messages', { method: 'POST', body: JSON.stringify({ from: 'lead', to: ct.to, kind, body, reply_to: ct.replyToId }) });
        // Keep large inline image payloads out of localStorage-backed input history.
        composerHistory = pushComposerHistory(composerHistory, sentKey, pendingImages.length ? typed : body);
        store.set('composerHistory', composerHistory);
        historyKey = sentKey;
        historyCursor = { index: LIVE_DRAFT_INDEX, draft: '' };
        trackUx('send');
        bodyEl.value = '';
        pendingImages = [];
        paintAttachStrip();
        // Never re-open a redundant replyBar after sending; focusRoot already anchors the thread.
        setReply(null, false);
        hideMention();
        syncInput();
        collapseComposer();
        follow = true;
        lastStructKey = '';
        await load();
    }
    catch (e) {
        $('err').textContent = e.message;
        syncInput();
    }
    finally {
        sending = false;
        syncInput();
    }
}
$('c-send').onclick = send;
/* ---------- thread model ---------- */
/* Every thread, unfiltered: unread counting and the search palette need the
 * whole board, not just the room or the focused task. */
function collectThreads() {
    const msgs = state.messages || [];
    const byId = new Map(msgs.map(m => [m.id, m]));
    const rootOf = m => { let c = m, g = 0; while (c.reply_to && byId.has(c.reply_to) && g++ < 12)
        c = byId.get(c.reply_to); return c; };
    const threads = new Map();
    msgs.forEach(m => {
        const r = rootOf(m);
        if (!threads.has(r.id))
            threads.set(r.id, { root: r, replies: [], progress: new Map(), progressByTarget: new Map() });
        const th = threads.get(r.id);
        if (m.id === r.id)
            return;
        if (m.kind === 'status') {
            th.status = m.body.trim();
        }
        else if (m.kind !== 'progress' && m.kind !== 'feedback') {
            th.replies.push(m);
        }
    });
    // Ephemeral live progress comes from relayd's in-memory table,
    // augmented by Raft-authoritative `state === 'running'` tasks so restarts
    // or quiet intervals between heartbeats never drop active jobs from the UI.
    const closedAgents = new Set((state.agents || []).filter((a) => a && a.closed).map((a) => a.name));
    const liveList = Array.isArray(state.live_progress) ? state.live_progress : [];
    liveList.forEach((lp) => {
        if (closedAgents.has(lp.from))
            return;
        const tid = Number(lp.task_id || 0);
        if (!tid || !byId.has(tid))
            return;
        const tm = byId.get(tid);
        // Do not attach ghost live_progress to tasks that Raft already marks queued/done/failed
        // or owned by another agent.
        if (tm && tm.state && tm.state !== 'running')
            return;
        const owner = String((tm && (tm.owner || tm.claimed_by)) || '').replace(/^@/, '').trim();
        if (owner && owner !== String(lp.from || '').replace(/^@/, '').trim())
            return;
        const r = rootOf(tm);
        if (!r || !threads.has(r.id))
            return;
        const th = threads.get(r.id);
        const synthetic = { id: Number(lp.seq || 0), from: lp.from, kind: 'progress', body: lp.body, ts: lp.ts, reply_to: tid };
        th.progress.set(lp.from, synthetic);
        if (!th.progressByTarget.has(tid))
            th.progressByTarget.set(tid, new Map());
        th.progressByTarget.get(tid).set(lp.from, synthetic);
    });
    msgs.forEach((m) => {
        if (m.state !== 'running')
            return;
        const tid = Number(m.id || 0);
        if (!tid)
            return;
        const r = rootOf(m);
        if (!r || !threads.has(r.id))
            return;
        const th = threads.get(r.id);
        if (th.progressByTarget.has(tid))
            return;
        const ag = String(m.owner || m.claimed_by || subjectOf(m).name || m.from || '');
        if (!ag || closedAgents.has(ag))
            return;
        const synthetic = { id: 0, from: ag, kind: 'progress', body: `#${tid} · running`, ts: m.ts, reply_to: tid };
        if (!th.progress.has(ag))
            th.progress.set(ag, synthetic);
        th.progressByTarget.set(tid, new Map([[ag, synthetic]]));
    });
    return [...threads.values()].filter(th => !['progress', 'control', 'shutdown'].includes(th.root.kind))
        .map(th => {
        // Keep replies strictly ordered by ascending Raft message ID.
        if (th.replies.length > 1)
            th.replies.sort((a, b) => Number(a.id || 0) - Number(b.id || 0));
        return th;
    })
        .sort((a, b) => {
        const al = a.progress.size > 0 ? 1 : 0;
        const bl = b.progress.size > 0 ? 1 : 0;
        if (al !== bl)
            return al - bl;
        // Keep active jobs in a stable order (by root.id) so heartbeats never leapfrog them.
        if (al === 1)
            return a.root.id - b.root.id;
        return threadLastActivity(a) - threadLastActivity(b);
    }).slice(-300);
}
function threadLastActivity(th) {
    let last = th.root.id || 0;
    for (const r of th.replies)
        if (r.id > last)
            last = r.id;
    // Exclude progress heartbeats: they arrive every 10-25s and would cause layout jumping.
    return last;
}
/* The Signal pill is a display filter only (it never touches notifications);
 * render the hidden-thread count so the toggle's effect is observable. */
function paintSignalToggle() {
    const btn = $('signalToggle');
    if (!btn)
        return;
    btn.textContent = signalToggleLabel(signalOnly, hiddenSignalThreads);
    const n = hiddenSignalThreads;
    btn.title = signalOnly
        ? `Signal mode on: hiding ${n} internal scheduler / L1 review ${n === 1 ? 'thread' : 'threads'} (display filter only — notifications are unchanged)`
        : 'Signal mode off: showing internal scheduler / L1 review noise (display filter only — notifications are unchanged)';
}
function buildThreads() {
    if (focusRoot) {
        hiddenSignalThreads = 0;
        const sub = extractSubJobThread(state.messages || [], state.live_progress || [], focusRoot);
        if (sub)
            return [sub];
    }
    const roomThreads = collectThreads()
        .filter(th => (!focusRoot || th.root.id === focusRoot) &&
        (activeRoom === 'all' || matches(th.root, activeRoom) || th.replies.some(r => matches(r, activeRoom))));
    const filtered = filterSignalThreads(roomThreads, signalOnly && !focusRoot);
    hiddenSignalThreads = filtered.hiddenCount;
    return filtered.visible.slice(-80);
}
function matches(m, room) {
    if (room === 'all')
        return true;
    const to = m.to || [], rec = m.recipients || [];
    if (room.startsWith('#')) {
        if (to.includes(room) || to.includes('*') || to.includes('all'))
            return true;
        // Include direct @agent tasks addressed to members of this channel (e.g. #9212 -> @e2e).
        const gname = room.slice(1);
        const grp = (state.groups || []).find(g => g.name === gname);
        if (grp && Array.isArray(grp.members) && grp.members.length) {
            const members = new Set(grp.members);
            if (rec.some(n => members.has(n)))
                return true;
            if (to.some(t => typeof t === 'string' && t.startsWith('@') && members.has(t.slice(1))))
                return true;
        }
        return false;
    }
    const n = room.slice(1);
    return m.from === n || to.includes(room) || to.includes(n) || rec.includes(n);
}
function rebuildTraces() {
    const msgs = state.messages || [];
    const byId = new Map(msgs.map(m => [m.id, m]));
    const rootOf = m => { let c = m, g = 0; while (c && c.reply_to && byId.has(c.reply_to) && g++ < 12)
        c = byId.get(c.reply_to); return c; };
    const seen = new Set();
    const liveList = Array.isArray(state.live_progress) ? state.live_progress : [];
    liveList.forEach((lp) => {
        const tid = Number(lp.task_id || 0);
        if (!tid || !byId.has(tid))
            return;
        const root = rootOf(byId.get(tid));
        if (!root)
            return;
        const key = tid + ':' + lp.from;
        const p = parseProgress(lp.body);
        const cur = traces.get(key) || { lines: [], agent: lp.from, taskId: tid, rootId: root.id, closed: false };
        cur.lines = merge(cur.lines, p.lines);
        if (p.secs)
            cur.secs = p.secs;
        if (p.status)
            cur.status = p.status;
        cur.live = true;
        cur.closed = false;
        if (!cur.lastId || Number(lp.seq || 0) > cur.lastId)
            cur.lastId = Number(lp.seq || 0);
        traces.set(key, cur);
        seen.add(key);
        browserCache.putTrace(key, cur);
    });
    msgs.forEach(m => {
        if (m.kind !== 'report' || !m.reply_to)
            return;
        const root = rootOf(m);
        if (!root)
            return;
        const targetId = m.reply_to || root.id;
        const key = targetId + ':' + m.from;
        const tr = traces.get(key);
        if (tr && (!tr.lastId || m.id > tr.lastId)) {
            tr.closed = true;
            browserCache.putTrace(key, tr);
        }
    });
    traces.forEach((tr, k) => {
        if (!seen.has(k) && !tr.closed) {
            tr.closed = true;
            browserCache.putTrace(k, tr);
        }
    });
}
/* ---------- rendering ---------- */
async function stopTask(agent, taskId) {
    if (!confirm(`Stop task #${taskId} on @${agent}?`))
        return;
    try {
        await api('/messages', { method: 'POST', body: JSON.stringify({
                from: 'lead', to: ['@' + agent], kind: 'control', body: `stop ${taskId}`, reply_to: taskId
            }) });
        toast(`Stop requested for #${taskId}`);
    }
    catch (e) {
        toast(e.message);
    }
}
function hashTask() {
    const m = location.hash.match(/^#task-(\d+)$/);
    return m ? Number(m[1]) : 0;
}
/* Which agents are working on what, derived from the message log: a progress
   without a report means the task is still running. */
let runningByAgent = new Map();
let focusId = 0;
const pinned = new Map(); // messages fetched for a deep link or full-body expansion outside the state window
const fullThreadInFlight = new Set();
const hydrationFailed = new Set();
function cutNotice(c) {
    if (!c || !c.body_cut)
        return '';
    const bytes = Number(c.body_bytes || 0);
    const size = bytes >= 1024 ? `${Math.round(bytes / 1024)} KB` : `${bytes} B`;
    return `<div class="cut-notice"><span>Fetching full content · ${esc(size)}</span><button type="button" class="act" data-load-full="${esc(c.id)}" title="Fetch the complete body now">Load now</button></div>`;
}
async function loadFullMessage(id, quiet = true) {
    if (!id || fullThreadInFlight.has(id))
        return;
    fullThreadInFlight.add(id);
    try {
        const d = await api('/messages/' + id + '?single=1');
        const msgs = Array.isArray(d && d.messages) ? d.messages : [];
        let mergedCount = 0;
        const byId = new Map((state.messages || []).map((m) => [Number(m.id), m]));
        for (const m of msgs) {
            if (!m || !m.id)
                continue;
            m.body_cut = false;
            m.hydration_failed = false;
            hydrationFailed.delete(Number(m.id));
            pinned.set(Number(m.id), m);
            byId.set(Number(m.id), m);
            mergedCount++;
        }
        if (!mergedCount)
            return;
        browserCache.putMessages(msgs);
        withAnchor(() => {
            state.messages = [...byId.values()].sort((a, b) => Number(a.id) - Number(b.id));
            replyHtmlCache.clear();
            lastStructKey = '';
            renderTimeline(false);
        });
        if (!quiet)
            toast('Loaded full message');
    }
    catch (e) {
        hydrationFailed.add(id);
        for (const m of (state.messages || [])) {
            if (Number(m.id) === id)
                m.hydration_failed = true;
        }
        lastStructKey = '';
        renderTimeline(false);
        if (!quiet)
            toast(e && e.message ? e.message : 'Could not load full message');
    }
    finally {
        fullThreadInFlight.delete(id);
    }
}
const fullLoadQueue = [];
let fullLoadActive = 0;
let cutObserver = null;
function pumpFullLoadQueue() {
    while (fullLoadActive < 2 && fullLoadQueue.length) {
        const id = fullLoadQueue.shift();
        if (!id || fullThreadInFlight.has(id))
            continue;
        fullLoadActive++;
        void loadFullMessage(id).finally(() => { fullLoadActive--; pumpFullLoadQueue(); });
    }
}
function queueFullLoad(id) {
    if (!id || fullThreadInFlight.has(id) || fullLoadQueue.includes(id))
        return;
    fullLoadQueue.push(id);
    pumpFullLoadQueue();
}
/* Any body_cut preview must be hydrated via GET /v1/messages/{id}?single=1
 * before verdict/todo parsing; until then those consumers treat it as unknown. */
function hydrateCutMessages() {
    for (const m of (state.messages || [])) {
        if (!m || !m.body_cut)
            continue;
        const id = Number(m.id || 0);
        if (!id || hydrationFailed.has(id) || fullThreadInFlight.has(id) || fullLoadQueue.includes(id))
            continue;
        queueFullLoad(id);
    }
}
/* Resolve report receipts against the server evidence store (GET /v1/evidence/{digest})
 * so forged/revoked/expired receipts are authoritative over agent-embedded JSON. */
function hydrateEvidenceReceipts() {
    const digests = new Set();
    for (const m of (state.messages || [])) {
        if (!m || m.kind !== 'report')
            continue;
        const f = reportFields(m.body);
        const rec = f && f.receipt;
        const d = rec && typeof rec.artifact_digest === 'string' ? rec.artifact_digest : '';
        if (/^[0-9a-f]{64}$/.test(d))
            digests.add(d);
    }
    for (const d of digests) {
        if (evidenceByDigest.has(d) || evidenceInFlight.has(d))
            continue;
        evidenceInFlight.add(d);
        api('/evidence/' + d).then((srv) => {
            evidenceByDigest.set(d, srv && typeof srv === 'object' ? srv : { state: 'unknown', digest: d });
        }).catch((e) => {
            evidenceByDigest.set(d, { state: 'unknown', digest: d, error: String((e && e.message) || e).slice(0, 120) });
        }).finally(() => {
            evidenceInFlight.delete(d);
            for (const m of (state.messages || [])) {
                if (!m || m.kind !== 'report')
                    continue;
                const f = reportFields(m.body);
                const rec = f && f.receipt;
                if (rec && rec.artifact_digest === d)
                    m.receipt_server = evidenceByDigest.get(d);
            }
            lastStructKey = '';
            lastDagKey = '';
            renderTimeline(false);
        });
    }
}
function observeCutNotices() {
    const host = $('feedScroll');
    if (!host || typeof IntersectionObserver === 'undefined')
        return;
    if (!cutObserver) {
        cutObserver = new IntersectionObserver((entries) => {
            for (const entry of entries) {
                if (!entry.isIntersecting)
                    continue;
                const el = entry.target;
                cutObserver?.unobserve(el);
                const id = Number(el.getAttribute('data-load-full') || 0);
                if (id)
                    queueFullLoad(id);
            }
        }, { root: host, rootMargin: '160px 0px' });
    }
    host.querySelectorAll('.cut-notice [data-load-full]').forEach((el) => cutObserver.observe(el));
}
const expandedReplies = new Set();
const threadMore = new Map(); // rootId -> has_more from the thread endpoint
function continuePrompt(agent, id, timedOut) {
    const mention = agent ? `@${agent} ` : '';
    return timedOut
        ? `${mention}从 #${id} 中断处继续，直接处理未完成部分。`
        : `${mention}基于 #${id} 继续：`;
}
/* A rerun is only useful if the agent inherits what went wrong last time:
   the previous report, its status, and the tail of the execution trace. */
function rerunBody(rootId, agent) {
    const msgs = state.messages || [];
    const root = msgs.find(m => m.id === rootId);
    if (!root)
        return null;
    const reports = msgs.filter(m => m.reply_to === rootId && m.kind === 'report' && (!agent || m.from === agent));
    const last = reports[reports.length - 1];
    const tr = traces.get(rootId + ':' + (agent || (last && last.from) || ''));
    const trace = tr ? tr.lines.slice(-15).join('\n') : '';
    const parts = [`[rerun #${rootId}]`, '', '任务:', clip(root.body, 4000)];
    if (last) {
        const rep = parseReport(last.body);
        const stopped = !!rep && rep.status === 'stopped';
        const prev = rep ? (rep.narrative || rep.chip || '') : String(last.body || '');
        parts.push('', `上次结果 (#${last.id}${stopped ? ', stopped' : ''}):`, clip(prev, 2500));
    }
    if (trace)
        parts.push('', 'Trace:', '```', clip(trace, 1800), '```');
    parts.push('', '跳过已完成项，直接处理未完成或失败部分。');
    const body = parts.join('\n');
    return { body: body.length > 15000 ? body.slice(0, 15000) : body, previousReport: last ? last.id : 0 };
}
async function rerunTask(rootId, agent) {
    const built = rerunBody(rootId, agent);
    if (!built) {
        toast('Task is not loaded');
        return;
    }
    if (!confirm(`Rerun task #${rootId}${agent ? ' on @' + agent : ''}?\nThe previous report and trace tail are attached.`))
        return;
    const body = built.body;
    try {
        await api('/messages', { method: 'POST', body: JSON.stringify({
                from: 'lead', to: [agent ? '@' + agent : defaultTarget()],
                kind: 'task', body, reply_to: rootId
            }) });
        await api('/messages', { method: 'POST', body: JSON.stringify({
                from: 'lead', to: [agent ? '@' + agent : defaultTarget()], kind: 'status', body: 'open', reply_to: rootId
            }) });
        toast(`Rerun dispatched for #${rootId}`);
        lastStructKey = '';
        await load();
    }
    catch (e) {
        toast(e.message);
    }
}
async function loadEarlier(rootId) {
    const msgs = state.messages || [];
    const byId = new Map(msgs.map(m => [m.id, m]));
    const rootOf = m => { let c = m, g = 0; while (c && c.reply_to && byId.has(c.reply_to) && g++ < 12)
        c = byId.get(c.reply_to); return c; };
    const thread = msgs.filter(m => m.id === rootId || (rootOf(m) || {}).id === rootId);
    const oldest = thread.reduce((n, m) => Math.min(n, m.id), rootId);
    try {
        const d = await api(`/messages/${rootId}?before=${oldest}&limit=50`);
        (d.messages || []).forEach(m => pinned.set(m.id, m));
        threadMore.set(rootId, !!d.has_more);
        lastStructKey = '';
        await load();
        updateFocusBar();
        syncNavButtons();
    }
    catch (e) {
        toast(e.message);
    }
}
const hydratedThreads = new Set();
async function hydrateThreadReplies(rootId) {
    if (!rootId || hydratedThreads.has(rootId))
        return;
    hydratedThreads.add(rootId);
    try {
        const d = await api(`/messages/${rootId}`);
        const list = Array.isArray(d && d.messages) ? d.messages : [];
        let added = 0;
        const existing = new Set((state.messages || []).map((m) => Number(m.id)));
        for (const m of list) {
            if (!m || !m.id)
                continue;
            pinned.set(m.id, m);
            if (!existing.has(Number(m.id)))
                added++;
        }
        if (d && typeof d.has_more === 'boolean')
            threadMore.set(rootId, !!d.has_more);
        if (added > 0) {
            lastStructKey = '';
            await load();
            updateFocusBar();
        }
    }
    catch {
        hydratedThreads.delete(rootId);
    }
}
function statusOf(th) {
    if (th.status)
        return ['open', 'review', 'done'].includes(th.status) ? th.status : 'open';
    if (th.progress.size)
        return 'running';
    if (th.replies.some(x => x.kind === 'report'))
        return 'done';
    const rs = String(th.root && th.root.state || '');
    if (rs === 'done' || rs === 'failed' || rs === 'running' || rs === 'queued')
        return rs;
    return 'open';
}
function statusChip(status) {
    const s = status === 'running' ? 'running' : status;
    const icons = { running: '●', queued: '○', open: '○', done: '✓', failed: '✗', review: '◐' };
    return `<span class="status-chip ${esc(s)}" title="Task status: ${esc(s)}">${icons[s] || '•'} ${esc(s)}</span>`;
}
async function postStatus(taskId, status, agent) {
    try {
        await api('/messages', { method: 'POST', body: JSON.stringify({
                from: 'lead',
                to: [agent ? '@' + agent : defaultTarget()],
                kind: 'status', body: status, reply_to: taskId
            }) });
        toast(`Marked #${taskId} ${status}`);
        lastStructKey = '';
        await load();
    }
    catch (e) {
        toast(e.message);
    }
}
const HEAT_KEY = 'relay.threadHeat.v1';
const loadHeat = () => {
    try {
        const obj = JSON.parse(localStorage.getItem(HEAT_KEY) || '{}');
        const m = new Map();
        const cutoff = Date.now() - 48 * 3600000;
        for (const [k, v] of Object.entries(obj)) {
            const vv = v;
            if (vv && Number(vv.ts) >= cutoff && Number(vv.c) > 0)
                m.set(Number(k), { c: Number(vv.c), ts: Number(vv.ts) });
        }
        return m;
    }
    catch {
        return new Map();
    }
};
const threadHeat = loadHeat();
const bumpThreadHeat = (id) => {
    if (!id)
        return;
    const now = Date.now();
    const prev = threadHeat.get(id);
    const decayed = prev ? Math.max(0, prev.c * Math.pow(0.5, Math.max(0, now - prev.ts) / (12 * 3600000))) : 0;
    threadHeat.set(id, { c: Math.min(20, decayed + 1), ts: now });
    try {
        const obj = {};
        for (const [k, v] of threadHeat.entries())
            obj[String(k)] = v;
        localStorage.setItem(HEAT_KEY, JSON.stringify(obj));
    }
    // code-lint: allow(taste.swallowed-failure) - thread heat persistence is best-effort UI telemetry
    catch { }
};
let focusRoot = 0;
const navHistory = new NavHistory(50);
let navFromHistory = false;
function newestUnreadEntry() {
    let best = null;
    for (const v of unreadByTask.values()) {
        if (!best || (v && v.lastId > best.lastId))
            best = v;
    }
    return best;
}
function syncNavButtons() {
    const prevBtn = $('navPrevBtn');
    const nextBtn = $('navNextBtn');
    if (prevBtn) {
        const prev = navHistory.peekBack();
        prevBtn.disabled = !prev;
        prevBtn.title = prev ? `Previous visited (#${prev.taskId}) · Alt+[` : 'No previous message (Alt+[)';
    }
    if (nextBtn) {
        const fwd = navHistory.peekForward();
        const nextUnread = !fwd ? newestUnreadEntry() : null;
        nextBtn.disabled = !fwd && !nextUnread;
        nextBtn.title = fwd
            ? `Next visited (#${fwd.taskId}) · Alt+]`
            : nextUnread
                ? `Next unread (#${nextUnread.rootId}) · Alt+]`
                : 'No next or unread message (Alt+])';
    }
}
function navBack() {
    const entry = navHistory.back();
    if (!entry)
        return;
    navFromHistory = true;
    try {
        openTask(entry.taskId);
    }
    finally {
        navFromHistory = false;
    }
    syncNavButtons();
    trackUx('nav_hist_back');
}
function navForwardOrUnread() {
    const entry = navHistory.forward();
    if (entry) {
        navFromHistory = true;
        try {
            openTask(entry.taskId);
        }
        finally {
            navFromHistory = false;
        }
        syncNavButtons();
        trackUx('nav_hist_forward');
        return;
    }
    const best = newestUnreadEntry();
    if (best) {
        markTaskRead(best.rootId);
        openTask(best.targetJobId || best.rootId);
        trackUx('nav_next_unread');
    }
}
const THREAD_WINDOW = 25;
const TRACE_ROWS = 60;
let threadWindow = THREAD_WINDOW;
let scrolling = false, pendingRender = false, scrollTimer = null;
function openTask(id, highlightMsgId = 0) {
    let numId = Number(id) || 0;
    if (!numId) {
        focusTask(0);
        return;
    }
    // If the user clicked a report message id, resolve to the task it replied to
    // (hydrating via deep link if that parent task fell outside the state window).
    const msgs = state.messages || [];
    const targetMsg = msgs.find((m) => Number(m.id) === numId);
    if (targetMsg && (targetMsg.kind === 'report' || targetMsg.kind === 'review_escalation') && targetMsg.reply_to) {
        const parentId = Number(targetMsg.reply_to);
        if (!highlightMsgId)
            highlightMsgId = numId;
        numId = parentId;
    }
    if (!msgs.some((m) => Number(m.id) === numId)) {
        location.hash = `task-${numId}`;
        void openDeepLink().then(() => {
            if (highlightMsgId) {
                const el = document.querySelector(`[data-msg-id="${CSS.escape(String(highlightMsgId))}"]`);
                if (el)
                    el.scrollIntoView({ behavior: 'smooth', block: 'center' });
            }
        });
        return;
    }
    bumpThreadHeat(numId);
    trackUx('open_task');
    if (view === 'board' || view === 'dag')
        setView('feed');
    if (activeRoom !== 'all') {
        const all = collectThreads();
        const th = all.find(t => t.root.id === numId || t.replies.some((r) => r.id === numId));
        const visible = th && (matches(th.root, activeRoom) || th.replies.some((r) => matches(r, activeRoom)));
        if (!visible) {
            activeRoom = 'all';
            store.set('room', 'all');
            renderRooms();
            renderAgents();
        }
    }
    focusTask(numId);
    if (highlightMsgId) {
        requestAnimationFrame(() => {
            const el = document.querySelector(`[data-msg-id="${CSS.escape(String(highlightMsgId))}"]`);
            if (el)
                el.scrollIntoView({ behavior: 'smooth', block: 'center' });
        });
    }
}
function focusTask(id) {
    focusRoot = Number(id) || 0;
    focusId = focusRoot;
    updateCursor = -1;
    scrolling = false;
    pendingRender = false;
    if (focusRoot)
        setMobileTab('chat');
    document.body.classList.toggle('focused', !!focusRoot);
    $('focusBar').hidden = !focusRoot;
    if (focusRoot) {
        if (!navFromHistory)
            navHistory.push({ taskId: focusRoot });
        location.hash = `task-${focusRoot}`;
        const sub = extractSubJobThread(state.messages || [], state.live_progress || [], focusRoot);
        if (sub && sub.parentRootId) {
            $('focusTitle').innerHTML = `<button type="button" class="crumb-parent" data-crumb-open="${esc(sub.parentRootId)}" title="Return to full parent thread #${esc(sub.parentRootId)}">Thread #${esc(sub.parentRootId)}</button><span class="crumb-sep">›</span><span>Job #${esc(focusRoot)}</span>`;
            const cb = $('focusTitle').querySelector('[data-crumb-open]');
            if (cb)
                cb.onclick = () => openTask(Number(cb.getAttribute('data-crumb-open')));
            // Mark only this sub-job read (not the entire parent thread), so unread
            // sibling subtask completions under the same parentRootId are never wiped.
            if (!readMark)
                readMark = {};
            const subLast = latestNewsId(sub.replies || []);
            if (subLast > (readMark[focusRoot] || 0)) {
                readMark[focusRoot] = subLast;
                store.set('read', readMark);
            }
            refreshUnread(collectThreads());
        }
        else {
            $('focusTitle').textContent = `Task #${focusRoot}`;
            markTaskRead(focusRoot);
        }
        replyTo = null;
        $('replyBar').classList.remove('show');
    }
    else {
        $('focusTitle').textContent = '';
        if ($('focusGoalPin')) {
            $('focusGoalPin').hidden = true;
            $('focusGoalPin').innerHTML = '';
        }
        if (location.hash.startsWith('#task-'))
            history.replaceState(null, '', location.pathname + location.search);
        replyTo = null;
        $('replyBar').classList.remove('show');
    }
    updateHint();
    lastStructKey = '';
    lastQueueKey = '';
    stickBottom = false;
    follow = false;
    renderTimeline(true);
    // Deterministic scroll positioning on navigation:
    // - Dedicated sub-jobs & compact tasks (<=3 replies): start at top so header,
    //   Execution Lineage DAG, prompt, and live run panel are immediately in view.
    // - Long multi-reply parent threads (>3 replies): land at bottom where the
    //   latest report and live runs are anchored.
    const sc = $('feedScroll');
    if (sc && focusRoot) {
        const focusedTh = buildThreads().find(t => t.root.id === focusRoot);
        const isLongThread = !!(focusedTh && focusedTh.replies.length > 3);
        requestAnimationFrame(() => {
            sc.scrollTop = isLongThread ? sc.scrollHeight : 0;
            follow = isLongThread;
            updateJump();
        });
    }
    updateFocusBar();
    syncNavButtons();
    if (focusRoot) {
        // If a cached/historical thread has no report reply loaded in the rolling
        // /v1/state window (e.g. #146012 whose report #146842 landed 830 IDs later),
        // hydrate the full thread from /messages/<id> so completed reports appear.
        const focusedTh = buildThreads().find(t => t.root.id === focusRoot);
        const missingReport = !focusedTh || !focusedTh.replies.some((x) => x.kind === 'report');
        if (missingReport)
            void hydrateThreadReplies(focusRoot);
    }
}
async function compactSession(agent, taskId) {
    if (!agent) {
        toast('No agent bound to this thread yet');
        return;
    }
    try {
        await api('/messages', { method: 'POST', body: JSON.stringify({
                from: 'lead', to: ['@' + agent], kind: 'control', body: `compact ${taskId}`, reply_to: taskId
            }) });
        toast(`Compact requested for #${taskId} (@${agent})`);
    }
    catch (e) {
        toast(e.message);
    }
}
async function postFeedback(targetId, payload) {
    try {
        await api('/messages', {
            method: 'POST',
            body: JSON.stringify({
                from: 'lead',
                to: ['#byte-devops'],
                kind: 'feedback',
                reply_to: targetId,
                body: formatFeedbackPayload({ type: payload.type, target: targetId, vote: payload.vote, text: payload.text }),
            }),
        });
        toast(payload.type === 'comment' ? `Reflection note saved on #${targetId} (no execution)` : `Feedback saved on #${targetId}`);
        lastStructKey = '';
        await load();
    }
    catch (e) {
        toast(e?.message || String(e));
    }
}
function openInterruptRestartBar(rootId, agent, stopId) {
    const bar = $('interruptRestartBar');
    if (!bar)
        return;
    const th = collectThreads().find(t => t.root.id === rootId);
    const liveAgent = agent || (th ? [...th.progress.keys()][0] : '');
    const pm = (th && liveAgent) ? th.progress.get(liveAgent) : null;
    const effectiveStopId = stopId || (pm && pm.reply_to) || rootId;
    const rootMsg = (state.messages || []).find(m => m.id === rootId);
    const origGoal = rootMsg ? (parseTaskBrief(rootMsg.body).goal || plainTitle(rootMsg.body, 160)) : '';
    bar.hidden = false;
    bar.innerHTML = `
      <div class="ir-hd"><span>⟳ Interrupt &amp; Restart #${esc(rootId)}${liveAgent ? ' (@' + esc(liveAgent) + ')' : ''}</span><span class="spacer"></span></div>
      ${origGoal ? `<div class="ir-goal" title="${esc(origGoal)}">Original goal: ${esc(origGoal)}</div>` : ''}
      <textarea class="ir-input" id="irInput" placeholder="Enter supplemental input or correction — will abort the running task and restart immediately…"></textarea>
      <div class="ir-actions">
        <button type="button" class="ghost sm" id="irCancel">Cancel</button>
        <button type="button" class="ghost sm btn-primary-soft" id="irSubmit">⟳ Abort &amp; Restart</button>
      </div>`;
    const inp = $('irInput');
    if (inp)
        inp.focus();
    const cancelBtn = $('irCancel');
    if (cancelBtn)
        cancelBtn.onclick = () => { bar.hidden = true; bar.innerHTML = ''; };
    const submitBtn = $('irSubmit');
    if (submitBtn)
        submitBtn.onclick = async () => {
            const instruction = String(inp?.value || '').trim();
            if (!instruction) {
                toast('Enter supplemental input before restarting');
                inp?.focus();
                return;
            }
            submitBtn.disabled = true;
            try {
                if (liveAgent) {
                    await api('/messages', {
                        method: 'POST',
                        body: JSON.stringify({
                            from: 'lead',
                            to: ['@' + liveAgent],
                            kind: 'control',
                            body: `stop ${effectiveStopId}`,
                            reply_to: effectiveStopId,
                        }),
                    });
                }
                const target = liveAgent ? ['@' + liveAgent] : [defaultTarget()];
                const text = buildInterruptRestartBody({ rootId, originalGoal: origGoal, instruction, agent: liveAgent });
                await api('/messages', {
                    method: 'POST',
                    body: JSON.stringify({ from: 'lead', to: target, kind: 'task', body: text, reply_to: rootId }),
                });
                bar.hidden = true;
                bar.innerHTML = '';
                toast(`Aborted #${effectiveStopId} & restarted #${rootId}`);
                follow = true;
                lastStructKey = '';
                await load();
            }
            catch (e) {
                submitBtn.disabled = false;
                toast(e?.message || String(e));
            }
        };
}
async function steerTask(agent, rootId, instruction) {
    const th = collectThreads().find(t => t.root.id === rootId);
    const liveAgent = agent || (th ? [...th.progress.keys()][0] : '');
    const pm = (th && liveAgent) ? th.progress.get(liveAgent) : null;
    const stopId = (pm && pm.reply_to) ? pm.reply_to : rootId;
    try {
        if (liveAgent && pm) {
            await api('/messages', { method: 'POST', body: JSON.stringify({
                    from: 'lead', to: ['@' + liveAgent], kind: 'control', body: `stop ${stopId}`, reply_to: stopId
                }) });
        }
        const target = liveAgent ? ['@' + liveAgent] : [defaultTarget()];
        const text = liveAgent && !instruction.includes('@' + liveAgent) ? `@${liveAgent} ${instruction}` : instruction;
        await api('/messages', { method: 'POST', body: JSON.stringify({
                from: 'lead', to: target, kind: 'task', body: text, reply_to: rootId
            }) });
        toast(`Steered #${rootId}${liveAgent ? ' (@' + liveAgent + ')' : ''}`);
        follow = true;
        lastStructKey = '';
        await load();
    }
    catch (e) {
        toast(e.message);
    }
}
function updateFocusBar() {
    const updatesEl = $('focusUpdates');
    if (updatesEl)
        updatesEl.innerHTML = '';
    if (!focusRoot)
        return;
    const th = buildThreads().find(t => t.root.id === focusRoot);
    const agentEl = document.querySelector(`.entry[data-task="${CSS.escape(String(focusRoot))}"]`);
    const status = th ? statusOf(th) : (agentEl ? agentEl.getAttribute('data-status') : 'open');
    const agent = agentEl ? agentEl.getAttribute('data-agent') : '';
    const hasReport = th && th.replies.some(x => x.kind === 'report');
    const older = threadMore.get(focusRoot)
        ? `<button type="button" class="ghost" data-load-earlier="1">Load earlier messages</button>` : '';
    const rerun = hasReport ? `<button type="button" class="ghost" data-rerun-focus="1" title="Start a new task with the previous report and trace tail attached">Rerun task</button>` : '';
    const isLive = th && th.progress.size > 0;
    const timedOut = th && th.replies.some(x => x.kind === 'report' && isTimeout(x.body));
    const steer = isLive ? `<button type="button" class="ghost sm btn-primary-soft" data-steer-focus="1" title="Stop current run and redirect in the same bound session">Steer</button>` : '';
    const interruptRestart = isLive ? `<button type="button" class="ghost sm" data-ir-focus="1" title="Add supplemental input, abort current run, and restart task">⟳ Interrupt &amp; Restart</button>` : '';
    const contLabel = timedOut ? 'Resume' : 'Continue';
    const cont = (!isLive && agent) ? `<button type="button" class="ghost sm btn-primary-soft ${timedOut ? 'cont-hi' : ''}" data-continue-focus="1" title="${esc(timedOut ? `Resume interrupted task in @${agent}'s bound session` : `Follow up in @${agent}'s bound session`)}">${contLabel}</button>` : '';
    const compact = agent ? `<button type="button" class="ghost" data-compact-focus="1" title="Compress @${esc(agent)}'s bound session context">Compact session</button>` : '';
    const primaryStatus = status === 'done'
        ? `<button type="button" class="ghost sm" data-set-status="open">Reopen</button>`
        : `<button type="button" class="ghost sm" data-set-status="done">Mark done</button>`;
    const reviewOpt = `<button type="button" class="ghost" data-set-status="review">Request review</button>`;
    // A task nobody should run any more (worker died, lease held): clear it.
    const rootMsg = (state.messages || []).find(m => m.id === focusRoot);
    const stale = rootMsg && (rootMsg.state === 'queued' || rootMsg.state === 'running');
    const abandon = stale ? `<button type="button" class="ghost danger" data-abandon="${esc(focusRoot)}">Abandon task</button>` : '';
    const overflowItems = older + compact + rerun + reviewOpt + abandon;
    const moreBtn = overflowItems ? `<button type="button" class="ghost sm" id="focusMoreBtn" aria-haspopup="dialog" title="More task actions" aria-label="More task actions">⋯</button>` : '';
    // Pin the original task input / goal at the top of the focus view so user
    // intent and acceptance criteria are never buried in long reply chains.
    const pinEl = $('focusGoalPin');
    const rootMsgForPin = (state.messages || []).find(m => m.id === focusRoot);
    if (pinEl) {
        if (rootMsgForPin && rootMsgForPin.body) {
            const brief = parseTaskBrief(rootMsgForPin.body);
            const goalTxt = brief.goal || plainTitle(rootMsgForPin.body, 220);
            const pills = [
                brief.scope ? `<span class="fgp-pill">${esc(brief.scope)}</span>` : '',
                brief.environment ? `<span class="fgp-pill">${esc(brief.environment)}</span>` : '',
            ].filter(Boolean).join('');
            pinEl.hidden = false;
            pinEl.innerHTML = `<span class="fgp-lbl">Goal</span>${pills}<span class="fgp-txt" title="${esc(String(rootMsgForPin.body).slice(0, 800))}">${esc(goalTxt.slice(0, 220))}</span>`;
        }
        else {
            pinEl.hidden = true;
            pinEl.innerHTML = '';
        }
    }
    $('focusActions').innerHTML = interruptRestart + steer + cont + primaryStatus + moreBtn;
    const moreList = $('focusMoreList');
    if (moreList)
        moreList.innerHTML = overflowItems;
    const bindActionRoot = (root) => {
        if (!root)
            return;
        root.querySelectorAll('[data-set-status]').forEach((b) => b.onclick = () => {
            $('focusMoreSheet')?.classList.remove('show');
            postStatus(focusRoot, b.getAttribute('data-set-status'), agent);
        });
        const irBtn = root.querySelector('[data-ir-focus]');
        if (irBtn)
            irBtn.onclick = () => {
                const liveAg = (th ? [...th.progress.keys()][0] : '') || agent || '';
                openInterruptRestartBar(focusRoot, liveAg);
            };
        const stBtn = root.querySelector('[data-steer-focus]');
        if (stBtn)
            stBtn.onclick = () => {
                const goalHead = rootMsgForPin ? (parseTaskBrief(rootMsgForPin.body).goal || plainTitle(rootMsgForPin.body, 120)).slice(0, 120) : '';
                bodyEl.value = goalHead ? `/steer [Goal #${focusRoot}: ${goalHead}] Correction: ` : '/steer ';
                expandComposer(true);
                bodyEl.setSelectionRange(bodyEl.value.length, bodyEl.value.length);
                syncInput();
            };
        const contBtn = root.querySelector('[data-continue-focus]');
        if (contBtn)
            contBtn.onclick = () => {
                const lastRep = th && [...th.replies].reverse().find(x => x.kind === 'report');
                const refId = lastRep ? lastRep.id : focusRoot;
                bodyEl.value = continuePrompt(agent, refId, !!timedOut);
                expandComposer(true);
                bodyEl.setSelectionRange(bodyEl.value.length, bodyEl.value.length);
                syncInput();
            };
        const cp = root.querySelector('[data-compact-focus]');
        if (cp)
            cp.onclick = () => { $('focusMoreSheet')?.classList.remove('show'); compactSession(agent, focusRoot); };
        const ab = root.querySelector('[data-abandon]');
        if (ab)
            ab.onclick = async () => {
                $('focusMoreSheet')?.classList.remove('show');
                if (!confirm(`Abandon task #${focusRoot}? It leaves every queue and never runs.`))
                    return;
                try {
                    await api('/messages/' + ab.getAttribute('data-abandon') + '/abandon', { method: 'POST', body: '{}' });
                    toast(`Abandoned #${focusRoot}`);
                    load();
                }
                catch (e) {
                    toast(e.message);
                }
            };
        const le = root.querySelector('[data-load-earlier]');
        if (le)
            le.onclick = () => { $('focusMoreSheet')?.classList.remove('show'); loadEarlier(focusRoot); };
        const rr = root.querySelector('[data-rerun-focus]');
        if (rr)
            rr.onclick = () => { $('focusMoreSheet')?.classList.remove('show'); rerunTask(focusRoot, agent); };
    };
    bindActionRoot($('focusActions'));
    bindActionRoot(moreList);
    const fmBtn = $('focusMoreBtn');
    if (fmBtn)
        fmBtn.onclick = () => {
            if ($('focusMoreTitle'))
                $('focusMoreTitle').textContent = `Task #${focusRoot} actions`;
            $('focusMoreSheet')?.classList.add('show');
        };
}
function closeFocus() {
    if (!focusRoot)
        return;
    focusTask(0);
}
if ($('closeFocusMore'))
    $('closeFocusMore').onclick = () => $('focusMoreSheet')?.classList.remove('show');
if ($('focusMoreSheet'))
    $('focusMoreSheet').onclick = (e) => { if (e.target === $('focusMoreSheet'))
        $('focusMoreSheet').classList.remove('show'); };
const fmtToggleBtn = $('fmtToggleBtn');
if (fmtToggleBtn)
    fmtToggleBtn.onclick = () => {
        const comp = bodyEl.closest('.composer');
        if (!comp)
            return;
        const open = comp.classList.toggle('tools-open');
        fmtToggleBtn.setAttribute('aria-pressed', String(open));
        trackUx('mobile_fmt_tools_' + (open ? 'open' : 'close'));
    };
if (typeof window !== 'undefined' && window.visualViewport) {
    const syncKbd = () => {
        const vv = window.visualViewport;
        const vh = vv?.height || window.innerHeight;
        const shrink = window.innerHeight - vh;
        const open = window.innerWidth <= 860 && shrink > 140;
        document.body.classList.toggle('kbd-open', open);
        // iOS Safari keeps the layout viewport at 100dvh when the keyboard opens;
        // pin #app to the visual viewport so no dead band remains under the composer.
        const app = $('app');
        if (app) {
            if (open) {
                app.style.height = `${Math.round(vh)}px`;
                app.style.transform = vv && vv.offsetTop ? `translateY(${Math.round(vv.offsetTop)}px)` : '';
            }
            else {
                app.style.height = '';
                app.style.transform = '';
            }
        }
        if (open)
            window.scrollTo(0, 0);
    };
    window.visualViewport.addEventListener('resize', syncKbd);
    window.visualViewport.addEventListener('scroll', syncKbd);
    syncKbd();
}
$('focusBack').onclick = closeFocus;
function computeRunning(list) {
    const closedAgents = new Set((state.agents || []).filter((a) => a && a.closed).map((a) => String(a.name || '')));
    const liveList = Array.isArray(state.live_progress) ? state.live_progress : [];
    const slotMap = computeAgentWorkingSlots(state.messages || [], liveList, closedAgents, Date.now());
    const map = new Map();
    for (const [agent, slots] of slotMap.entries()) {
        map.set(agent, slots.map(s => {
            const tr = traces.get(s.stopId + ':' + agent) || traces.get(s.taskId + ':' + agent);
            return { taskId: s.taskId, stopId: s.stopId, status: tr ? tr.status : 'running' };
        }));
    }
    // Fallback if neither Raft running tasks nor live_progress exist (legacy snapshots).
    if (!map.size && !liveList.length) {
        const seen = new Set();
        list.forEach(th => th.progress.forEach((pm, agent) => {
            const stopId = (pm && pm.reply_to) ? pm.reply_to : th.root.id;
            const key = `${agent}:${stopId}`;
            if (seen.has(key))
                return;
            seen.add(key);
            const tr = traces.get(th.root.id + ':' + agent);
            const arr = map.get(agent) || [];
            arr.push({ taskId: th.root.id, stopId, status: tr ? tr.status : '' });
            map.set(agent, arr);
        }));
    }
    runningByAgent = map;
    // Keep numerator and denominator strictly aligned to the same agent scope,
    // clamping per-agent busy count to its configured slot capacity so brief
    // restart lease-handover windows never display impossible counts (e.g. 59/38).
    const scope = channelScope();
    const scopedAgents = scope.members.filter((a) => a.online && !a.closed);
    const slotCapByAgent = new Map(scopedAgents.map((a) => [a.name, Math.max(1, a.slots || 1)]));
    let rawTotal = 0;
    let total = 0;
    for (const [ag, arr] of map.entries()) {
        const cap = slotCapByAgent.get(ag);
        if (cap === undefined)
            continue;
        rawTotal += arr.length;
        total += Math.min(arr.length, cap);
    }
    const totalSlots = scopedAgents.reduce((n, a) => n + Math.max(1, a.slots || 1), 0);
    $('runPill').style.display = total ? '' : 'none';
    $('runPillTxt').textContent = totalSlots > 0 ? `${total}/${totalSlots} slots` : `${total} running`;
    $('runPill').title = rawTotal > total
        ? `${total}/${totalSlots} active slots (${rawTotal - total} expiring lease(s) from recent restart)`
        : '';
}
function chainBadge(m) {
    const label = handoffChainLabel(m);
    if (!label)
        return '';
    return `<span class="kind chain" title="Self-orchestration handoff depth ${esc(m.depth)}">${esc(label)}</span>`;
}
function headIdentity(m) {
    const s = subjectOf(m);
    const extra = s.extraTargets.length
        ? `<span class="to-arrow">+ ${s.extraTargets.map(t => `<span class="to-ag">@${esc(t)}</span>`).join(', ')}</span>`
        : '';
    const by = (s.assignedBy && !m.depth)
        ? `<span class="from-by" title="Dispatched by ${esc(s.assignedBy)}">by ${esc(s.assignedBy)}</span>`
        : '';
    return `<span class="who" data-at="${esc(s.name)}"><span class="sigil" style="background:${hue(s.name)}">${esc(initials(s.name))}</span>${esc(s.name)}</span>${extra}${by}`;
}
function eventsHtml(key, events, cap = 0, secs = 0, live = false) {
    const start = cap > 0 ? computeRunWindowStart(events.length, cap, false) : 0;
    const visible = events.slice(start);
    const timeline = buildTraceTimeline(visible, { secs, live });
    const spans = timeline.spans;
    const gantt = traceGanttHtml(visible, { secs, live });
    const head = start > 0
        ? `<button type="button" class="ev-lazy" data-lazy-run="${esc(key)}">↑ ${start} earlier ${start === 1 ? 'event' : 'events'} · scroll up or click to load</button>` : '';
    const spanAttr = (sp) => sp && sp.start !== null
        ? ` title="interval [${sp.start}s, ${sp.end}s] · ${esc(formatSpanDuration(sp.duration))}${sp.fallback ? ' (endT missing → run end)' : ''}" data-start="${sp.start}" data-end="${sp.end}" data-duration="${sp.duration}"`
        : '';
    return head + gantt + visible.map((e, idx) => {
        let i = idx + start;
        const sp = spans[idx];
        if (e.kind === 'tool') {
            const openKey = key + '#' + i;
            const isOpen = evOpen.has(openKey);
            const hasMore = e.out.length || e.diff.length;
            const failed = /failed/.test(e.result || '');
            const dur = e.result ? (e.result.match(/(\d+(?:\.\d+)?(?:ms|s))/) || [])[1] : '';
            const resPreview = e.result && e.result.includes(' · ') ? e.result.split(' · ').slice(1).join(' · ').trim() : '';
            const previewLine = e.out.length ? e.out[0] : resPreview;
            const extraCount = e.out.length > 1 ? e.out.length - 1 : 0;
            const spanLabel = traceSpanLabel(sp);
            const statusBadge = e.result
                ? `<span class="status ${failed ? 'err' : 'ok'}">${failed ? 'failed' : 'ok'}</span>${dur ? `<span class="dur">${esc(dur)}</span>` : ''}`
                : `<span class="status running">running…</span>`;
            return `<div class="ev ev-tool ${isOpen ? 'open' : ''}" data-ev="${esc(openKey)}"${hasMore ? '' : ' data-static="1"'}>
          <div class="ev-row">
            <span class="ev-t"${spanAttr(sp)}>${e.t !== null ? '+' + e.t + 's' : ''}</span>
            ${spanLabel ? `<span class="ev-range${sp && sp.fallback ? ' fallback' : ''}" title="Run-relative span [t, endT]">${esc(spanLabel)}</span>` : ''}
            <span class="caret" style="opacity:${hasMore ? 1 : 0}">▸</span>
            <span class="ev-call"><span class="name">${esc(e.name || 'tool')}</span>${e.detail ? ` <span class="detail">${esc(e.detail)}</span>` : ''}</span>
            ${e.diff.length ? `<span class="dur">${e.diff.filter(l => l.startsWith('-')).length}−/${e.diff.filter(l => l.startsWith('+')).length}+</span>` : ''}
            ${statusBadge}
          </div>
          ${(!isOpen && previewLine) ? `<div class="ev-preview">${esc(previewLine)}${extraCount ? ` <em>+${extraCount}</em>` : ''}</div>` : ''}
          ${e.out.length ? `<div class="ev-out ${isOpen ? 'show' : ''}">${e.out.map(l => esc(l)).join('\n')}</div>` : ''}
          ${e.diff.length ? `<div class="ev-diff ${isOpen ? 'show' : ''}">${e.diff.map(l => `<div class="${l.startsWith('-') ? 'del' : 'add'}">${esc(l)}</div>`).join('')}</div>` : ''}
        </div>`;
        }
        if (e.kind === 'text')
            return `<div class="ev ev-text-step"><span class="ev-t"${spanAttr(sp)}>${e.t !== null ? '+' + e.t + 's' : ''}</span><div class="ev-text">${mdBlock(e.lines.join('\n'))}</div></div>`;
        if (e.kind === 'meta')
            return `<div class="ev ev-meta"><div class="ev-row"><span class="ev-t"${spanAttr(sp)}>${e.t !== null ? '+' + e.t + 's' : ''}</span><span>${esc(e.text)}</span></div></div>`;
        if (e.kind === 'warn')
            return `<div class="ev ev-warn"><div class="ev-row"><span class="ev-t"${spanAttr(sp)}>${e.t !== null ? '+' + e.t + 's' : ''}</span><span>${esc(e.text)}</span></div></div>`;
        if (e.kind === 'diff')
            return `<div class="ev"><div class="ev-diff show">${e.lines.map(l => `<div class="${l.startsWith('-') ? 'del' : 'add'}">${esc(l)}</div>`).join('')}</div></div>`;
        if (e.kind === 'out')
            return `<div class="ev ev-outline"><span class="ev-t"></span><pre>${e.lines.map(esc).join('\n')}</pre></div>`;
        return `<div class="ev ev-meta"><div class="ev-row"><span class="ev-t"${spanAttr(sp)}>${e.t !== null ? '+' + e.t + 's' : ''}</span><span>${esc(e.text)}</span></div></div>`;
    }).join('');
}
function semSummaryHtml(events, live) {
    const s = summarizeActivity(events);
    if (!s.files.length && !s.checks.length && (!live || !s.currentAction))
        return '';
    const stCls = s.stage === 'Testing' ? 'st-testing' : s.stage === 'Stalled' ? 'st-stalled' : s.stage === 'Reporting' ? 'st-reporting' : '';
    const chks = s.checks.map(c => `<span class="sem-chk ${c.ok === true ? 'ok' : c.ok === false ? 'fail' : ''}">${c.ok === true ? '✓' : c.ok === false ? '✗' : '…'} ${esc(c.cmd)}${c.dur ? ' · ' + esc(c.dur) : ''}</span>`).join('');
    const files = s.files.map(f => `<button type="button" class="sem-file" data-copy-path="${esc(f.path)}" title="Click to copy path">${esc(f.path)}${(f.adds || f.dels) ? ` (+${f.adds}/−${f.dels})` : ''}</button>`).join('');
    return `<div class="sem-summary">
      <div class="sem-top"><span class="sem-stage ${stCls}">${esc(s.stage)}</span>${s.currentAction ? `<span class="sem-act">${esc(s.currentAction)}</span>` : ''}</div>
      ${(chks || files) ? `<div class="sem-chips">${chks}${files}</div>` : ''}
    </div>`;
}
function runFootHtml(events, secs, live) {
    let chars = 0, tools = 0, lastT = secs || 0;
    let usageLine = '';
    let outTokens = 0;
    for (const e of events) {
        if (e.t !== null && e.t > lastT)
            lastT = e.t;
        if (e.kind === 'tool') {
            tools++;
            chars += String(e.detail || '').length;
            if (e.out)
                for (const l of e.out)
                    chars += l.length;
            if (e.diff)
                for (const l of e.diff)
                    chars += l.length;
        }
        else if (e.kind === 'text' && e.lines) {
            for (const l of e.lines)
                chars += l.length;
        }
        else if (e.kind === 'meta' && /^usage\s+/i.test(e.text || '')) {
            usageLine = e.text;
            const om = String(e.text).match(/\bout\s+([\d.]+)([kmb]?)/i);
            if (om) {
                const mul = om[2].toLowerCase() === 'm' ? 1e6 : om[2].toLowerCase() === 'b' ? 1e9 : om[2].toLowerCase() === 'k' ? 1e3 : 1;
                outTokens = Number(om[1]) * mul;
            }
        }
    }
    const fmtTok = (n) => n >= 1e6 ? (n / 1e6).toFixed(1) + 'M' : n >= 1e3 ? (n / 1e3).toFixed(1) + 'k' : String(Math.round(n));
    const fmtDur = (s) => s >= 3600 ? `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m` : s >= 60 ? `${Math.floor(s / 60)}m ${s % 60}s` : `${s}s`;
    const estTok = Math.round(chars / 3.5);
    const tpsBase = outTokens > 0 ? outTokens : estTok;
    const tps = lastT > 0 ? (tpsBase / lastT) : 0;
    const tokLabel = usageLine
        ? `<span class="rf-item rf-usage">${esc(usageLine)}</span>`
        : `<span class="rf-item" title="Estimated from streamed text and tool payloads (~3.5 chars/token)">~${fmtTok(estTok)} tok</span>`;
    const tpsLabel = lastT > 0 && tpsBase > 0
        ? `<span class="rf-item rf-tps" title="${outTokens > 0 ? 'Output tokens / elapsed seconds' : 'Estimated tokens / elapsed seconds'}">${outTokens > 0 ? '' : '~'}${tps >= 10 ? Math.round(tps) : tps.toFixed(1)} tok/s</span>`
        : '';
    const durLabel = lastT > 0 ? `<span class="rf-item">${fmtDur(lastT)}</span>` : '';
    const toolLabel = tools ? `<span class="rf-item">${tools} ${tools === 1 ? 'tool' : 'tools'}</span>` : '';
    const stateLabel = `<span class="rf-dot ${live ? 'live' : 'done'}"></span><span class="rf-item">${live ? 'live' : 'done'}</span>`;
    return `<footer class="run-foot">${stateLabel}${tokLabel}${tpsLabel}<div class="spacer"></div>${toolLabel}${durLabel}</footer>`;
}
function runPanel(key, agent, live, status, secs, events, expanded, stopId = '', rootId = 0) {
    const toolCount = events.filter(e => e.kind === 'tool').length;
    const laneChip = traceLaneChip(events, { secs, live });
    const lastTool = [...events].reverse().find(e => e.kind === 'tool');
    const base = phaseOf(status);
    const phase = !live && base === 'working' ? 'done' : (base === 'working' && lastTool ? lastTool.name : base);
    const stamps = events.filter(e => e.t !== null).map(e => '+' + e.t + 's');
    // Live runs with no trace events yet stay a compact 1-line status bar
    // instead of an empty dark recorder box.
    if (live && !events.length) {
        const focusTarget = String(key).split(':')[0] || rootId;
        return `<section class="run live compact" data-run="${esc(key)}">
        <header class="run-head">
          <span class="tick"></span>
          <span class="agent">${esc(agent)}</span>
          <span class="phase">${esc(phase)}</span>
          <button type="button" class="run-open" data-focus-root="${esc(focusTarget)}" title="Open #${esc(focusTarget)} in its own dedicated job view">#${esc(String(key).split(':')[0])}</button>
          <div class="spacer"></div>
          <span class="chips">${secs ? `<span class="chip">${secs}s</span>` : ''}</span>
          <button type="button" class="run-restart" data-ir-run="${esc(stopId || String(key).split(':')[0])}" data-ir-root="${esc(rootId)}" data-ir-agent="${esc(agent)}" title="Add supplemental input, abort this run, and restart">⟳ Restart</button>
          <button type="button" class="run-stop stop-btn" data-stop-id="${esc(stopId || String(key).split(':')[0])}" title="Interrupt this runner">Stop</button>
        </header>
      </section>`;
    }
    const focusTarget = String(key).split(':')[0] || rootId;
    return semSummaryHtml(events, live) + `<section class="run ${live ? 'live' : 'done'} ${expanded ? 'open' : ''}" data-run="${esc(key)}">
      <header class="run-head">
        <span class="tick"></span>
        <span class="agent">${esc(agent)}</span>
        <span class="phase">${esc(phase)}</span>
        <button type="button" class="run-open" data-focus-root="${esc(focusTarget)}" title="Focus this task">#${esc(String(key).split(':')[0])}</button>
        <span class="signal" aria-hidden="true">${signalBars(stamps)}</span>
        <div class="spacer"></div>
        <span class="chips">
          ${secs ? `<span class="chip">${secs}s</span>` : ''}
          <span class="chip">${toolCount} ${toolCount === 1 ? 'tool' : 'tools'}</span>
          ${laneChip ? `<span class="chip par" title="Parallel tool spans occupy separate gantt lanes">${esc(laneChip)}</span>` : ''}
        </span>
        ${live ? `<button type="button" class="run-restart" data-ir-run="${esc(stopId || String(key).split(':')[0])}" data-ir-root="${esc(rootId)}" data-ir-agent="${esc(agent)}" title="Add supplemental input, abort this run, and restart">⟳ Restart</button>` : ''}
        ${live ? `<button type="button" class="stop-btn run-stop" data-stop-id="${esc(stopId || String(key).split(':')[0])}">Stop</button>` : ''}
        <button type="button" class="run-toggle">${expanded ? 'Shrink' : 'Expand'}</button>
        <button type="button" class="run-copy">Copy</button>
      </header>
      ${(expanded || live) ? `<div class="run-tools">
        ${['all', 'tools', 'text', 'warn'].map(f => `<button type="button" class="f ${filter === f ? 'on' : ''}" data-filter="${f}">${f === 'warn' ? 'warnings' : f}</button>`).join('')}
        <div class="spacer"></div>
        <button type="button" class="f" data-expand="1">open all</button>
      </div>
      <div class="run-body" data-run-body="1"></div>` : ''}
      ${runFootHtml(events, secs, live)}
    </section>`;
}
/* Every local mutation (expand a run, open a thread, switch a filter) rebuilds
 * the timeline. Without an anchor the reader loses the line they were on: the
 * feed keeps its scrollTop while the content above grows. Capture the first
 * entry that is still on screen, then put it back where it was. */
function scrollHost() {
    const feed = $('feedScroll');
    if (feed && feed.scrollHeight > feed.clientHeight + 1)
        return feed;
    return document.scrollingElement || document.documentElement;
}
function withAnchor(mutate) {
    const host = scrollHost();
    anchoring = true;
    const entries = [...document.querySelectorAll('.entry[data-task]')];
    let anchor = null;
    for (const entry of entries) {
        const rect = entry.getBoundingClientRect();
        if (rect.bottom > 64) {
            anchor = { task: entry.getAttribute('data-task'), top: rect.top };
            break;
        }
    }
    const previous = host.style.scrollBehavior;
    host.style.scrollBehavior = 'auto';
    mutate();
    if (anchor) {
        const again = document.querySelector(`.entry[data-task="${anchor.task}"]`);
        if (again) {
            const drift = again.getBoundingClientRect().top - anchor.top;
            if (Math.abs(drift) >= 1)
                host.scrollTop += drift;
        }
    }
    if (previous)
        host.style.scrollBehavior = previous;
    else
        host.style.removeProperty('scroll-behavior');
    anchoring = false;
}
/* Attention is news-only: a delegation callback or a wait-lifecycle line is
 * machine routing, so it must not open a thread as "new" (mailbox #39185). */
function latestReplyId(th) {
    return latestNewsId(th.replies);
}
/* "New" means an agent wrote something in a thread after you last opened it.
 * A fresh browser starts from "everything read" so first visit is calm. */
const UNREAD_MAX_AGE_MS = 12 * 3600 * 1000;
function refreshUnread(threads) {
    if (!readMark) {
        readMark = {};
        threads.forEach(th => { readMark[th.root.id] = latestReplyId(th); });
        store.set('read', readMark);
    }
    const now = Date.now();
    const unread = new Map();
    for (const th of threads) {
        const last = latestReplyId(th);
        if (!last || last <= (readMark[th.root.id] || 0))
            continue;
        const isMeaningful = (x) => !isInternalNoiseMessage(x) && !(x.kind === 'report' && reportSignal(x.body) === 'status');
        const newestReport = [...th.replies].reverse().find(x => x.kind === 'report' && x.from && x.from !== 'lead' && isMeaningful(x));
        const newest = newestReport || th.replies.filter(isMeaningful).reduce((a, b) => (b.id > a.id ? b : a), { id: 0 });
        if (newest && newest.from && newest.from !== 'lead') {
            const newestTs = Number(newest.ts || 0);
            // Never count expired historical threads hydrated from browser cache as "new".
            if (newestTs > 0 && now - newestTs > UNREAD_MAX_AGE_MS)
                continue;
            const targetJobId = newest.kind === 'report' ? Number(newest.reply_to || th.root.id) : Number(newest.id || th.root.id);
            unread.set(th.root.id, { lastId: last, targetJobId, rootId: th.root.id });
        }
    }
    let raftUnreadPruned = false;
    for (const [k, seq] of Object.entries(raftUnreadRoots || {})) {
        const rid = Number(k);
        const evSeq = Number(seq) || 0;
        if (!rid || !evSeq)
            continue;
        if (readMark && Number(readMark[rid] || 0) >= evSeq) {
            delete raftUnreadRoots[k];
            raftUnreadPruned = true;
            continue;
        }
        if (!unread.has(rid)) {
            unread.set(rid, { lastId: evSeq, targetJobId: rid, rootId: rid });
        }
    }
    if (raftUnreadPruned)
        store.set('raft_unread', raftUnreadRoots);
    notifyNewUnread(unread);
    unreadByTask = unread;
    const pill = $('unreadPill');
    if (pill) {
        pill.hidden = unread.size === 0;
        pill.textContent = `${unread.size} new`;
    }
    syncNavButtons();
    if (document.title !== (unread.size ? `(${unread.size}) ` : '') + 'Relay — signal') {
        document.title = (unread.size ? `(${unread.size}) ` : '') + 'Relay — signal';
    }
    return unread;
}
const tabInstanceId = Math.random().toString(36).slice(2, 10);
const notifiedIds = new Set();
const notifiedJobs = new Map();
const notifiedContent = new Map();
const notifyChannel = typeof BroadcastChannel !== 'undefined' ? new BroadcastChannel('relay-notify-dedup') : null;
if (notifyChannel) {
    notifyChannel.onmessage = (ev) => {
        const d = ev?.data;
        if (!d || d.tab === tabInstanceId)
            return;
        if (d.reportId)
            notifiedIds.add(Number(d.reportId));
        if (d.jobKey)
            notifiedJobs.set(String(d.jobKey), Number(d.ts || Date.now()));
        if (d.contentKey)
            notifiedContent.set(String(d.contentKey), Number(d.ts || Date.now()));
    };
}
function loadPersistedNotified() {
    const raw = store.get('notifiedIds', {});
    return (raw && typeof raw === 'object') ? raw : {};
}
function claimNotificationOnce(reportId, jobKey, contentKey, now) {
    if (notifiedIds.has(reportId))
        return false;
    if (contentClaimLive(notifiedContent.get(contentKey) || 0, now, NOTIFY_JOB_COOLDOWN_MS))
        return false;
    const lastJobTs = notifiedJobs.get(jobKey) || 0;
    if (now - lastJobTs < NOTIFY_JOB_COOLDOWN_MS)
        return false;
    const persisted = loadPersistedNotified();
    if (persisted[String(reportId)]) {
        notifiedIds.add(reportId);
        return false;
    }
    // A content claim is a hint with a window: it stops the same body notifying
    // twice, but it must age out (>= 2 cooldowns) so a thread that genuinely
    // repeats a headline later is not suppressed forever.
    if (contentClaimLive(persisted['c:' + contentKey], now, NOTIFY_JOB_COOLDOWN_MS)) {
        notifiedContent.set(contentKey, Number(persisted['c:' + contentKey]));
        return false;
    }
    const persistedJobTs = Number(persisted['job:' + jobKey] || 0);
    if (persistedJobTs > 0 && now - persistedJobTs < NOTIFY_JOB_COOLDOWN_MS) {
        notifiedJobs.set(jobKey, persistedJobTs);
        return false;
    }
    // Mark in-memory, localStorage (expired claims released), and broadcast to
    // sibling tabs immediately.
    notifiedIds.add(reportId);
    notifiedJobs.set(jobKey, now);
    notifiedContent.set(contentKey, now);
    // Bound the in-memory sets: the pruned localStorage map is the durable
    // dedup layer, so dropping the in-memory view only costs one lookup.
    if (notifiedContent.size > 500)
        notifiedContent.clear();
    if (notifiedIds.size > 500)
        notifiedIds.clear();
    persisted[String(reportId)] = now;
    persisted['job:' + jobKey] = now;
    persisted['c:' + contentKey] = now;
    store.set('notifiedIds', prunePersistedClaims(persisted, now, { jobCooldownMs: NOTIFY_JOB_COOLDOWN_MS }));
    if (notifyChannel) {
        try {
            notifyChannel.postMessage({ tab: tabInstanceId, reportId, jobKey, contentKey, ts: now });
        }
        // code-lint: allow(taste.swallowed-failure) - BroadcastChannel sync is optional cross-tab notification
        catch { }
    }
    return true;
}
let notifyQueue = Promise.resolve();
/* One live OS notification per thread: a newer report for the same thread
 * replaces the previous bubble instead of stacking a second one. */
const liveNotifications = new Map();
const savedNotifyDebug = store.get('notifyDebug', []);
const notifyDebugLog = Array.isArray(savedNotifyDebug) ? savedNotifyDebug.slice(-120) : [];
function recordNotifyDebug(entries) {
    if (!entries.length)
        return;
    notifyDebugLog.push(...entries);
    if (notifyDebugLog.length > 120)
        notifyDebugLog.splice(0, notifyDebugLog.length - 120);
    store.set('notifyDebug', notifyDebugLog);
}
function runNotifyCriticalSection(msgs) {
    const savedHigh = Number(store.get('lastNotifiedReportId', -1));
    const effectiveHigh = Math.max(lastNotifiedReportId, Number.isFinite(savedHigh) ? savedHigh : -1);
    const persisted = loadPersistedNotified();
    const now = Date.now();
    // Only a visible AND focused tab counts as presence: a visible window on a
    // second monitor or behind another app is still "away" (#85876).
    const present = operatorPresent(document.hidden, document.hasFocus());
    const plan = planOrderedNotifications(msgs, {
        highWater: effectiveHigh,
        now,
        jobCooldownMs: NOTIFY_JOB_COOLDOWN_MS,
        maxBurst: 12,
        notifiedIds,
        notifiedJobs,
        notifiedContent,
        persisted,
        isVisible: present,
    });
    recordNotifyDebug(plan.suppressed.map(s => ({
        ts: now, id: s.id, from: s.from, targetId: s.targetId,
        action: 'suppressed', reason: s.reason, present,
    })));
    if (plan.nextHighWater > lastNotifiedReportId) {
        lastNotifiedReportId = plan.nextHighWater;
        store.set('lastNotifiedReportId', lastNotifiedReportId);
    }
    if (!plan.toDeliver.length)
        return;
    const blocked = !alertsOn
        ? 'alerts-off'
        : (typeof Notification === 'undefined'
            ? 'notifications-unsupported'
            : (Notification.permission !== 'granted' ? 'permission-' + Notification.permission : ''));
    if (blocked) {
        recordNotifyDebug(plan.toDeliver.map(item => ({
            ts: now, id: item.id, from: item.from, targetId: item.targetId,
            action: 'blocked', reason: blocked, present,
        })));
        return;
    }
    // Claim all planned items atomically inside the lock before staggered OS delivery
    // so sibling tabs immediately see them as claimed and never duplicate.
    const claimed = plan.toDeliver.filter(item => claimNotificationOnce(item.id, item.jobKey, item.contentKey, now));
    if (!claimed.length)
        return;
    recordNotifyDebug(claimed.map(item => ({
        ts: now, id: item.id, from: item.from, targetId: item.targetId,
        action: 'delivered', reason: present ? 'present' : 'away', present,
    })));
    // Deliver strictly in ascending Raft ID order with 120ms spacing so the OS
    // notification center never reorders simultaneous notifications.
    claimed.forEach((item, idx) => {
        const fire = () => {
            try {
                const f = reportParts(item.body);
                const parsed = parseReport(item.body);
                const failed = reportSignal(item.body) === 'failure' || isTimeout(item.body)
                    || (parsed && (parsed.status === 'error' || parsed.status === 'stopped' || parsed.status === 'timeout'));
                const title = `${failed ? '✗' : '✓'} @${item.from} · #${item.targetId}`;
                const summary = plainTitle(f.narrative || f.chip || item.body, 140);
                const body = oneLine(summary, 140) || `Report #${item.id} ready`;
                const prev = liveNotifications.get(item.tag);
                if (prev) {
                    try {
                        prev.close();
                    }
                    // code-lint: allow(taste.swallowed-failure) - closing the previous browser Notification is best-effort
                    catch (e) { }
                }
                const n = new Notification(title, { body, tag: item.tag, renotify: true });
                liveNotifications.set(item.tag, n);
                n.onclose = () => { if (liveNotifications.get(item.tag) === n)
                    liveNotifications.delete(item.tag); };
                n.onclick = () => {
                    window.focus();
                    openTask(item.targetId);
                    n.close();
                };
            }
            // code-lint: allow(taste.swallowed-failure) - a Notification failure is recorded for the support hook
            catch (e) {
                recordNotifyDebug([{
                        ts: Date.now(), id: item.id, from: item.from, targetId: item.targetId,
                        action: 'error', reason: String((e && e.message) || e).slice(0, 120), present,
                    }]);
            }
        };
        if (idx === 0)
            fire();
        else
            setTimeout(fire, idx * 120);
    });
}
/* Web Notification push for newly completed agent reports:
 * - Background only: the planner returns nothing while the tab is visible.
 * - Cross-tab serialized via Web Locks API (`navigator.locks`) + BroadcastChannel + localStorage
 * - Strictly ordered by ascending Raft message ID with 120ms OS-order pacing
 * - Deduplicated by report ID, by content identity, and per-thread cooldown */
function notifyCompletedReports(msgs) {
    const snap = Array.isArray(msgs) ? msgs.slice() : [];
    const locks = (typeof navigator !== 'undefined' && navigator.locks) ? navigator.locks : null;
    if (locks && typeof locks.request === 'function') {
        notifyQueue = notifyQueue.then(() => locks.request('relay-notify-lock', async () => {
            runNotifyCriticalSection(snap);
        }).catch(() => { runNotifyCriticalSection(snap); }));
    }
    else {
        runNotifyCriticalSection(snap);
    }
}
function notifyNewUnread(_unread) {
    notifyCompletedReports(state.messages || []);
}
function markTaskRead(id) {
    const idKey = String(Number(id));
    let clearedRaft = false;
    if (raftUnreadRoots && raftUnreadRoots[idKey]) {
        delete raftUnreadRoots[idKey];
        store.set('raft_unread', raftUnreadRoots);
        clearedRaft = true;
    }
    const th = collectThreads().find(t => t.root.id === Number(id));
    if (!th) {
        if (clearedRaft)
            refreshUnread(collectThreads());
        return;
    }
    if (!readMark)
        readMark = {};
    const last = latestReplyId(th);
    if ((readMark[id] || 0) >= last) {
        if (clearedRaft)
            refreshUnread(collectThreads());
        return;
    }
    readMark[id] = last;
    store.set('read', readMark);
    refreshUnread(collectThreads());
}
function markAllRead() {
    const threads = collectThreads();
    readMark = {};
    threads.forEach(th => { readMark[th.root.id] = latestReplyId(th); });
    store.set('read', readMark);
    if (raftUnreadRoots && Object.keys(raftUnreadRoots).length) {
        raftUnreadRoots = {};
        store.set('raft_unread', raftUnreadRoots);
    }
    if (latestServerEventSeq > 0) {
        if (latestServerEventSeq > clientEventCursor) {
            clientEventCursor = latestServerEventSeq;
            store.set('event_cursor', clientEventCursor);
        }
        api('/events/ack', { method: 'POST', body: JSON.stringify({ seq: latestServerEventSeq }) })
            // code-lint: allow(taste.swallowed-failure) - server ack is best-effort on explicit operator clear
            .catch(() => { });
    }
    refreshUnread(threads);
    lastStructKey = '';
    renderTimeline(false);
}
/* The board answers what the fleet is doing and what is stuck: one column
 * per status, cards are tasks. The feed stays the detail view. */
const BOARD_COLUMNS = [['running', 'Running'], ['review', 'Review'], ['open', 'Open'], ['done', 'Done']];
function boardBuckets(unreadNow) {
    const roomThreads = collectThreads().filter(th => activeRoom === 'all' || matches(th.root, activeRoom) || th.replies.some(r => matches(r, activeRoom)));
    const filtered = filterSignalThreads(roomThreads, signalOnly);
    hiddenSignalThreads = filtered.hiddenCount;
    const threads = filtered.visible;
    const buckets = { running: [], review: [], open: [], done: [] };
    threads.forEach(th => { const st = statusOf(th); buckets[buckets[st] ? st : 'open'].push(th); });
    Object.keys(buckets).forEach(k => buckets[k].sort((a, b) => threadLastActivity(b) - threadLastActivity(a)));
    return buckets;
}
function renderBoard(unreadNow, force) {
    const buckets = boardBuckets(unreadNow);
    paintSignalToggle();
    const key = 'board|' + activeRoom + '|' + signalOnly + '|' + BOARD_COLUMNS.map(([k]) => buckets[k].map(th => `${th.root.id}:${statusOf(th)}:${latestReplyId(th)}:${th.progress.size}:${unreadNow.has(th.root.id) ? 1 : 0}`).join(',')).join('|');
    if (!force && key === lastStructKey)
        return;
    lastStructKey = key;
    const card = th => {
        const r = th.root;
        const status = statusOf(th);
        const agent = [...th.progress.keys()][0] || (th.replies.find(x => x.kind === 'report') || {}).from || r.from || '';
        const last = th.replies.length ? th.replies[th.replies.length - 1] : r;
        const unread = unreadNow.has(r.id);
        const sum = summarizeTaskBoardCard(th, state.live_progress || []);
        const verdictHtml = sum.latestVerdict
            ? `<div class="bc-verdict${sum.hasBlocker ? ' is-blocker' : ''}">${esc(sum.latestVerdict)}</div>`
            : '';
        const subsHtml = sum.totalSubtasks
            ? `<div class="bc-subs">${sum.subtasks.slice(-4).map(s => `<span class="bc-sub-chip st-${esc(s.status)}" data-board-sub="${esc(s.id)}" title="#${esc(s.id)} @${esc(s.agent)}: ${esc(s.title)}"><span class="bc-sub-dot"></span>@${esc(s.agent)} #${esc(s.id)}</span>`).join('')}${sum.totalSubtasks > 4 ? `<span class="bc-sub-more">+${sum.totalSubtasks - 4}</span>` : ''}</div>`
            : '';
        const subProgress = sum.totalSubtasks ? `<span class="bc-ratio">${sum.doneCount}/${sum.totalSubtasks}</span>` : '';
        return `<div class="board-card ${unread ? 'unread' : ''}" role="button" tabindex="0" data-board-open="${esc(r.id)}">
        <div class="bc-top">${idBadge(r.id)}${unread ? '<span class="kind new">new</span>' : ''}${subProgress}<span class="bc-age">${esc(relTime(last.ts))}</span></div>
        <div class="bc-title">${esc(plainTitle(r.body, 200))}</div>
        ${verdictHtml}
        ${subsHtml}
        <div class="bc-foot">${agent ? `<span class="mono">@${esc(agent)}</span>` : ''}${chainBadge(r)}${continuationBadge(r.body)}${statusChip(status)}</div>
      </div>`;
    };
    const agGraph = inferAgentGraph(state.messages || []);
    const graphHtml = agGraph.roles.length ? `
      <section class="agent-graph-panel" aria-label="Emergent agent relationships">
        <div class="agp-head">
          <span>Emergent Agent Network</span>
          <span class="agp-sub">${agGraph.roles.length} agents · ${agGraph.edges.length} inferred edges</span>
        </div>
        <div class="agp-roles">
          ${agGraph.roles.slice(0, 8).map(r => `
            <span class="agp-role-chip" title="in=${r.inDegree} out=${r.outDegree} dialogue=${Math.round(r.dialogueRatio * 100)}% reciprocity=${Math.round(r.reciprocity * 100)}%">
              <span class="mono">@${esc(r.agent)}</span>
              <span class="agp-role-lbl">${esc(r.inferredRole)}</span>
            </span>`).join('')}
        </div>
        ${agGraph.edges.length ? `<div class="agp-edges">
          ${agGraph.edges.slice(0, 8).map(e => `
            <span class="agp-edge-chip">
              <span class="mono">@${esc(e.from)} → @${esc(e.to)}</span>
              <span class="agp-edge-meta">${e.dialogueCount ? `${e.dialogueCount} dlg` : ''}${e.dialogueCount && e.delegationCount ? ' · ' : ''}${e.delegationCount ? `${e.delegationCount} del` : ''}${e.reviewCount ? ` · ${e.reviewCount} rev` : ''}</span>
            </span>`).join('')}
        </div>` : ''}
      </section>` : '';
    $('timeline').innerHTML = `<div class="board">${BOARD_COLUMNS.map(([k, label]) => `
      <section class="board-col" data-col="${k}">
        <h3>${label} <span class="cnt">${buckets[k].length}</span></h3>
        <div class="board-cards">${buckets[k].map(card).join('') || '<div class="board-empty">—</div>'}</div>
      </section>`).join('')}</div>${graphHtml}`;
    $('timeline').querySelectorAll('[data-board-sub]').forEach(el => el.onclick = (ev) => {
        ev.stopPropagation();
        const id = Number(el.getAttribute('data-board-sub'));
        if (id) {
            setView('feed');
            focusTask(id);
        }
    });
    $('timeline').querySelectorAll('[data-board-open]').forEach(b => b.onclick = () => {
        const id = Number(b.getAttribute('data-board-open'));
        setView('feed');
        focusTask(id);
    });
}
function paintView() {
    document.body.dataset.view = view;
    $('viewToggle').querySelectorAll('[data-view]').forEach(b => b.classList.toggle('on', b.getAttribute('data-view') === view));
}
function setView(next) {
    view = (next === 'board' || next === 'dag') ? next : 'feed';
    store.set('view', view);
    paintView();
    if ((view === 'board' || view === 'dag') && focusRoot) {
        // Board and DAG are fleet/mission views, not a single task.
        focusRoot = 0;
        focusId = 0;
        document.body.classList.remove('focused');
        $('focusBar').hidden = true;
        $('focusActions').innerHTML = '';
        if ($('focusGoalPin')) {
            $('focusGoalPin').hidden = true;
            $('focusGoalPin').innerHTML = '';
        }
        if (location.hash.startsWith('#task-'))
            history.replaceState(null, '', location.pathname);
    }
    lastStructKey = '';
    renderTimeline(true);
    const sc = $('feedScroll');
    if (sc)
        sc.scrollTop = 0;
}
function idBadge(id, title = '') {
    const s = String(id ?? '');
    if (!s)
        return '';
    return `<span class="id id-copy" role="button" tabindex="0" data-copy-id="${esc(s)}" title="${esc(title || `Click to copy #${s}`)}">#${esc(s)}</span>`;
}
function renderAttentionBar(todos) {
    const el = $('attentionBar');
    if (!el)
        return;
    const top = selectAttentionItems(todos, 3);
    if (!top.length) {
        el.hidden = true;
        el.innerHTML = '';
        return;
    }
    el.innerHTML = top.map(t => `<button type="button" class="attn-item prio-${esc(t.priority)}" data-attn-open="${esc(t.rootId)}" title="${esc(t.title)}"><span class="attn-label">${esc(t.priority)} · ${esc(t.label)}</span><span class="attn-title">${esc(t.evidence || t.title)}</span></button>`).join('');
    el.hidden = false;
    el.querySelectorAll('[data-attn-open]').forEach(b => b.onclick = () => openTask(Number(b.getAttribute('data-attn-open'))));
}
function renderQueueRail(unreadNow) {
    const listEl = $('qrList');
    if (!listEl)
        return;
    const all = collectThreads()
        .filter(th => activeRoom === 'all' || matches(th.root, activeRoom) || th.replies.some(r => matches(r, activeRoom)))
        .filter(th => showProbes || th.root.kind !== 'probe');
    const active = [];
    const needs = [];
    const recent = [];
    for (const th of all) {
        const r = th.root;
        const st = statusOf(th);
        const isLive = th.progress.size > 0;
        const lastReport = [...th.replies].reverse().find((x) => x.kind === 'report');
        const hasBad = !!(lastReport && (isTimeout(lastReport.body) || (reportFields(lastReport.body).notes || []).some((n) => /^lint:.*\b(fail|error)\b/i.test(n))));
        if (isLive)
            active.push(th);
        else
            recent.push(th);
    }
    active.sort((a, b) => a.root.id - b.root.id);
    recent.sort((a, b) => threadLastActivity(b) - threadLastActivity(a));
    const activeJobs = expandActiveJobs(active);
    const byId = new Map((state.messages || []).map((m) => [m.id, m]));
    // Todo projection must use the same canonical recent window as the server
    // scheduler / completion gate (`window_from`), not the browser's accumulated
    // cache/delta history: out-of-window threads cannot be acted on and used to
    // pile up as never-closing Todos in the UI.
    const todoMessages = selectTodoMessages(state.messages || [], state.live_progress || [], Number(state.window_from || 0), serverWindowIds.size ? serverWindowIds : null);
    if (todoMessages.length) {
        const todoIdSet = new Set(todoMessages.map((m) => Number(m.id)));
        const lpIdSet = new Set((state.live_progress || []).map((lp) => Number(lp?.task_id || 0)));
        const nowMs = Date.now();
        let prunedTracked = false;
        for (const [tid, rec] of Object.entries(trackedTodos)) {
            const taskId = Number(rec?.taskId || 0);
            const ageMs = rec?.ts ? nowMs - Number(rec.ts) : Infinity;
            if (!todoIdSet.has(taskId) && !lpIdSet.has(taskId) && ageMs > 60000) {
                delete trackedTodos[tid];
                prunedTracked = true;
            }
        }
        if (prunedTracked)
            saveTrackedTodos();
    }
    const rawAutoTodos = extractAutoTodos(todoMessages, state.live_progress || [], dismissedTodos);
    const autoTodos = mergeTrackedTodos(rawAutoTodos, trackedTodos, todoMessages, state.live_progress || [], dismissedTodos);
    latestAutoTodos = autoTodos;
    const openTodoCount = autoTodos.filter(t => t.lifecycle !== 'done' && t.lifecycle !== 'waiting').length;
    const pendingApprovals = collectPendingApprovals(state.messages || [], apLocks);
    const asyncWakeups = collectAsyncWakeups(state.messages || [], state.live_progress || []);
    renderAttentionBar(autoTodos);
    const allCount = activeJobs.length + recent.length;
    const allBadge = $('qrAllBadge');
    if (allBadge) {
        allBadge.textContent = String(allCount);
        allBadge.hidden = allCount === 0;
    }
    const activeTotal = activeJobs.length + asyncWakeups.length;
    const actBadge = $('qrActiveBadge');
    if (actBadge) {
        actBadge.textContent = asyncWakeups.length
            ? `${activeJobs.length}+${asyncWakeups.length}`
            : String(activeJobs.length);
        actBadge.title = `${activeJobs.length} running · ${asyncWakeups.length} async wakeups waiting`;
        actBadge.hidden = activeTotal === 0;
    }
    const tBadge = $('qrTodoBadge');
    if (tBadge) {
        tBadge.textContent = String(openTodoCount);
        tBadge.hidden = openTodoCount === 0;
    }
    const aBadge = $('qrApproveBadge');
    if (aBadge) {
        aBadge.textContent = String(pendingApprovals.length);
        aBadge.hidden = pendingApprovals.length === 0;
    }
    const briefEl = $('operatorBrief');
    if (briefEl) {
        const pushOff = typeof Notification !== 'undefined' && (!alertsOn || Notification.permission !== 'granted');
        const liveNames = [...new Set(activeJobs.flatMap(j => j.agents || []))].slice(0, 4);
        const showBrief = activeJobs.length > 0 || asyncWakeups.length > 0 || pendingApprovals.length > 0 || openTodoCount > 0 || pushOff;
        briefEl.hidden = !showBrief;
        if (showBrief) {
            briefEl.innerHTML = `<div class="ob-row">
          <span class="ob-chip ${activeJobs.length ? 'is-live' : ''}">${activeJobs.length ? `● ${activeJobs.length} running` : '○ idle'}${liveNames.length ? ` (${esc(liveNames.map(a => '@' + a).join(', '))})` : ''}</span>
          ${asyncWakeups.length ? `<button type="button" class="ob-chip is-warn" data-ob-tab="active" title="Parked relay-wait / fan-in async wakeups">⏳ ${asyncWakeups.length} async waiting</button>` : ''}
          ${pendingApprovals.length ? `<button type="button" class="ob-chip is-warn" data-ob-tab="approvals">⚠ ${pendingApprovals.length} approval${pendingApprovals.length === 1 ? '' : 's'} waiting</button>` : ''}
          ${openTodoCount ? `<button type="button" class="ob-chip" data-ob-tab="todos">${openTodoCount} open todo${openTodoCount === 1 ? '' : 's'}</button>` : ''}
          ${pushOff ? `<button type="button" class="ob-chip is-info" data-ob-alerts>🔔 Enable push alerts</button>` : ''}
        </div>`;
            briefEl.querySelectorAll('[data-ob-tab]').forEach(btn => btn.onclick = () => {
                const tab = btn.getAttribute('data-ob-tab');
                if (!tab)
                    return;
                queueTab = tab;
                $('qrTabs')?.querySelectorAll('[data-qtab]').forEach(x => x.classList.toggle('on', x.getAttribute('data-qtab') === tab));
                lastQueueKey = '';
                renderQueueRail(refreshUnread(collectThreads()));
            });
            const ab = briefEl.querySelector('[data-ob-alerts]');
            if (ab)
                ab.onclick = () => $('alertsToggle')?.click();
        }
    }
    const qBadge = $('mQueueBadge');
    if (qBadge) {
        const cnt = activeJobs.length + openTodoCount + pendingApprovals.length;
        qBadge.hidden = cnt === 0;
        qBadge.textContent = String(cnt > 99 ? '99+' : cnt);
    }
    const orderedIds = queueTab === 'active'
        ? activeJobs.map(j => j.workId)
        : queueTab === 'todos'
            ? autoTodos.map(t => t.dispatchedTaskId || t.rootId)
            : [...activeJobs.map(j => j.workId), ...recent.slice(0, 30).map(th => th.root.id)];
    queueIds = orderedIds;
    const qKey = queueTab + '|' + activeRoom + '|' + focusRoot + '|' + pendingApprovals.map(a => a.id).join(',') + '|' + autoTodos.map(t => `${t.id}:${t.lifecycle}:${t.dispatchedTaskId || 0}:${t.refMsgId}`).join(',') + '|' +
        activeJobs.map(j => `L:${j.workId}:${j.rootId}:${j.agents.join('+')}`).join(',') + '|' +
        recent.slice(0, 30).map(th => {
            return `${th.root.id}:${statusOf(th)}:${unreadNow.has(th.root.id) ? 1 : 0}:${latestReplyId(th)}`;
        }).join(',');
    if (qKey === lastQueueKey)
        return;
    lastQueueKey = qKey;
    const recencyTone = (ts) => {
        const age = Math.max(0, Date.now() - Number(ts || 0));
        if (age < 5 * 60000)
            return 'tone-fresh';
        if (age < 24 * 3600000)
            return 'tone-today';
        if (age < 7 * 24 * 3600000)
            return 'tone-week';
        return 'tone-old';
    };
    const volumeBand = (count) => {
        if (count > 20)
            return 'vol-l';
        if (count > 8)
            return 'vol-m';
        if (count > 2)
            return 'vol-s';
        return 'vol-xs';
    };
    const nowMs = Date.now();
    const recent1hOf = (th) => {
        const cutoff = nowMs - 3600000;
        let n = Number(th.root.ts) >= cutoff ? 1 : 0;
        for (const m of th.replies)
            if (Number(m.ts) >= cutoff)
                n++;
        return n;
    };
    const heatBandOf = (th) => {
        const rate1h = recent1hOf(th);
        const hv = threadHeat.get(th.root.id);
        const opBoost = hv ? Math.min(4, Math.floor(hv.c * Math.pow(0.5, Math.max(0, nowMs - hv.ts) / (12 * 3600000)))) : 0;
        const score = rate1h + opBoost;
        if (score >= 6)
            return { band: 'heat-3', rate1h };
        if (score >= 3)
            return { band: 'heat-2', rate1h };
        if (score >= 1)
            return { band: 'heat-1', rate1h };
        return { band: 'heat-0', rate1h };
    };
    const item = (th, bucket) => {
        const r = th.root;
        const workId = r.id;
        const firstRep = (th.replies.find((x) => x.kind === 'report') || {}).from || '';
        const { primary: agent, display: agentDisplay } = queueAgentDisplay([...th.progress.keys()], r, firstRep, workId);
        const last = th.replies.length ? th.replies[th.replies.length - 1] : r;
        const msgCount = 1 + th.replies.length;
        const rTone = recencyTone(last.ts);
        const vBand = volumeBand(msgCount);
        const { band: hBand, rate1h } = heatBandOf(th);
        let sub = statusOf(th);
        let stageChip = '';
        if (bucket === 'live') {
            const tr = traces.get(workId + ':' + agent) || traces.get(r.id + ':' + agent);
            const s = tr ? summarizeActivity(parsedEvents(tr)) : null;
            const dur = tr && tr.secs
                ? (tr.secs >= 3600 ? `${Math.floor(tr.secs / 3600)}h${Math.floor((tr.secs % 3600) / 60)}m` : tr.secs >= 60 ? `${Math.floor(tr.secs / 60)}m` : `${tr.secs}s`)
                : '';
            const stg = s ? s.stage : 'Running';
            stageChip = `<span class="qr-stage">${esc(stg)}${dur ? ' · ' + esc(dur) : ''}</span>`;
            const act = s && s.currentAction ? oneLine(s.currentAction, 180) : '';
            sub = act || (dur ? `running ${dur}` : 'running…');
        }
        const isSel = focusRoot === r.id;
        const cls = `qr-item ${rTone} ${vBand} ${hBand} ${bucket === 'live' ? 'live' : bucket === 'needs' ? 'needs' : ''} ${isSel ? 'sel' : ''}`;
        const dismissBtn = bucket === 'needs'
            ? `<span class="qr-dismiss" role="button" tabindex="0" data-qr-dismiss="${esc(r.id)}" data-qr-latest="${esc(latestReplyId(th))}" title="Dismiss from Needs you">×</span>`
            : '';
        const idTip = (bucket === 'live' && workId !== r.id) ? `Working #${workId} (thread #${r.id}) — click to copy` : `Click to copy #${workId}`;
        const freqChip = rate1h > 0
            ? `<span class="qr-chip freq ${hBand}" title="${rate1h} messages in last 1h · ${msgCount} total">${rate1h}/h</span>`
            : `<span class="qr-chip vol ${vBand}" title="${msgCount} messages in thread">${msgCount}</span>`;
        return `<button type="button" class="${cls}" data-qr-open="${esc(r.id)}" aria-current="${isSel ? 'true' : 'false'}">
        <div class="qr-row">
          <span class="dot ${bucket === 'live' ? 'busy' : bucket === 'needs' ? 'on' : ''}"></span>
          <span class="mono qr-agent">${esc(agentDisplay)}</span>
          ${idBadge(workId, idTip)}
          <div class="spacer"></div>
          <span class="qr-chip time ${rTone}">${esc(relTime(last.ts))}</span>
          ${freqChip}
          ${dismissBtn}
        </div>
        <div class="qr-text">${esc(plainTitle(r.body, 220))}</div>
        <div class="qr-sub">${stageChip}${esc(sub)}</div>
      </button>`;
    };
    const activeItem = (job) => {
        const { workId, rootId, agents, th } = job;
        const workMsg = byId.get(workId) || th.root;
        const agent = agents[0] || '';
        const agentDisplay = agents.map(a => '@' + a).join(' · ');
        const tr = traces.get(workId + ':' + agent) || traces.get(rootId + ':' + agent);
        const s = tr ? summarizeActivity(parsedEvents(tr)) : null;
        const dur = tr && tr.secs
            ? (tr.secs >= 3600 ? `${Math.floor(tr.secs / 3600)}h${Math.floor((tr.secs % 3600) / 60)}m` : tr.secs >= 60 ? `${Math.floor(tr.secs / 60)}m` : `${tr.secs}s`)
            : '';
        const stg = s ? s.stage : 'Running';
        const stageChip = `<span class="qr-stage">${esc(stg)}${dur ? ' · ' + esc(dur) : ''}</span>`;
        const act = s && s.currentAction ? oneLine(s.currentAction, 180) : '';
        const sub = act || (dur ? `running ${dur}` : 'running…');
        const isSel = focusRoot === workId;
        const isDerived = workId !== rootId;
        const parentTag = isDerived ? `<span class="qr-parent" title="Derived from parent thread #${esc(rootId)}">← #${esc(rootId)}</span>` : '';
        const idTip = isDerived ? `Sub-job #${workId} (parent #${rootId}) — click to copy` : `Click to copy #${workId}`;
        const cls = `qr-item tone-fresh live ${isSel ? 'sel' : ''}`;
        return `<button type="button" class="${cls}" data-qr-open="${esc(workId)}" aria-current="${isSel ? 'true' : 'false'}">
        <div class="qr-row">
          <span class="dot busy"></span>
          <span class="mono qr-agent">${esc(agentDisplay)}</span>
          ${idBadge(workId, idTip)}
          ${parentTag}
          <div class="spacer"></div>
          <span class="qr-chip time tone-fresh">${esc(relTime(workMsg.ts))}</span>
        </div>
        <div class="qr-text">${esc(parseTaskBrief(workMsg.body).goal || plainTitle(workMsg.body, 220))}</div>
        <div class="qr-sub">${stageChip}${esc(sub)}</div>
      </button>`;
    };
    const todoStatePill = (t) => {
        const lc = t.lifecycle || 'open';
        if (lc === 'open')
            return '';
        const txt = lc === 'running' ? `● running #${t.dispatchedTaskId}`
            : lc === 'queued' ? `◔ queued #${t.dispatchedTaskId}`
                : lc === 'waiting' ? `⏳ waiting #${t.dispatchedTaskId}`
                    : lc === 'done' ? `✓ done #${t.dispatchedTaskId}`
                        : `✗ failed #${t.dispatchedTaskId}`;
        return `<span class="todo-state ${esc(lc)}">${txt}</span>`;
    };
    const todoCardHtml = (t) => {
        const lc = t.lifecycle || 'open';
        const targetId = t.dispatchedTaskId || t.rootId;
        const actBtn = (lc === 'open' || lc === 'failed')
            ? `<button type="button" class="todo-btn primary" data-todo-act="${esc(t.id)}">${lc === 'failed' ? 'Retry' : (t.category === 'context_drift' ? '回归对比' : 'Follow up')}</button>`
            : '';
        return `<div class="todo-card prio-${esc(t.priority)} st-${esc(lc)}" data-todo-id="${esc(t.id)}">
      <div class="todo-top">
        <span class="todo-cat">${esc(t.priority)} · ${esc(t.label)}</span>
        ${todoStatePill(t)}
        <span class="todo-agent">@${esc(t.agent)}</span>
        <span class="qr-dismiss" data-todo-dismiss="${esc(t.id)}" title="Dismiss todo">×</span>
      </div>
      <div class="todo-title" title="${esc(t.title)}">${esc(t.title)}</div>
      <div class="todo-ev" title="${esc(t.evidence)}">${esc(t.evidence)}</div>
      <div class="todo-acts">
        <button type="button" class="todo-btn" data-qr-open="${esc(targetId)}">Open #${esc(targetId)}</button>
        ${actBtn}
      </div>
    </div>`;
    };
    const approvalCardHtml = (a) => `<div class="approve-card" data-approve-id="${esc(a.id)}">
      <div class="todo-top">
        <span class="todo-cat">${a.kind === 'escalation' ? 'P0 · Escalation' : 'P0 · Approval'}</span>
        <span class="todo-agent">@${esc(a.from)}</span>
      </div>
      <div class="todo-title" title="${esc(a.item)}">${esc(a.item)}</div>
      ${a.target || a.scope ? `<div class="todo-ev">${esc([a.target, a.scope].filter(Boolean).join(' · '))}</div>` : ''}
      ${a.risks ? `<div class="todo-ev">${esc(a.risks)}</div>` : ''}
      <div class="todo-acts">
        <button type="button" class="todo-btn" data-qr-open="${esc(a.taskId)}" data-qr-scroll-msg="${esc(a.msgId)}" title="Open task #${esc(a.taskId)} and jump to approval #${esc(a.msgId)}">Open #${esc(a.taskId)}</button>
        <button type="button" class="todo-btn primary" data-approve-act="approve" data-approve-msg="${esc(a.msgId)}" data-approve-root="${esc(a.rootId)}" data-approve-agent="${esc(a.from)}" data-approve-item="${esc(a.item)}">Approve</button>
        <button type="button" class="todo-btn" data-approve-act="reject" data-approve-msg="${esc(a.msgId)}" data-approve-root="${esc(a.rootId)}" data-approve-agent="${esc(a.from)}" data-approve-item="${esc(a.item)}">Reject</button>
      </div>
    </div>`;
    const wakeupItem = (w) => `<button type="button" class="qr-item wakeup${focusRoot === w.taskId ? ' sel' : ''}" data-qr-open="${esc(w.taskId)}" data-qr-scroll-msg="${esc(w.msgId)}">
      <div class="qr-row">
        <span class="qr-wakeup-tag">⏳ ${esc(w.kind)}</span>
        <span class="mono qr-agent">@${esc(w.agent)}</span>
        ${idBadge(w.taskId, `Async wakeup on #${w.taskId}`)}
        <div class="spacer"></div>
        <span class="qr-chip time">${esc(relTime(w.ts))}</span>
      </div>
      <div class="qr-text">${esc(w.condition)}</div>
      ${w.schedule ? `<div class="qr-sub">${esc(w.schedule)}</div>` : ''}
    </button>`;
    let html = '';
    if (queueTab === 'all') {
        if (activeJobs.length)
            html += `<div class="qr-sec"><span>Active</span><span>${activeJobs.length}</span></div>` + activeJobs.map(activeItem).join('');
        if (asyncWakeups.length)
            html += `<div class="qr-sec"><span>⏳ Async Wakeups</span><span>${asyncWakeups.length}</span></div>` + asyncWakeups.map(wakeupItem).join('');
        if (recent.length)
            html += `<div class="qr-sec"><span>Recent</span><span>${recent.length}</span></div>` + recent.slice(0, 30).map(t => item(t, 'recent')).join('');
    }
    else if (queueTab === 'active') {
        if (activeJobs.length)
            html += `<div class="qr-sec"><span>Running</span><span>${activeJobs.length}</span></div>` + activeJobs.map(activeItem).join('');
        if (asyncWakeups.length)
            html += `<div class="qr-sec"><span>⏳ Async Wakeups</span><span>${asyncWakeups.length}</span></div>` + asyncWakeups.map(wakeupItem).join('');
        if (!html)
            html = '<div class="qr-empty">No active slots or async wakeups right now.</div>';
    }
    else if (queueTab === 'todos') {
        html = autoTodos.length ? autoTodos.map(todoCardHtml).join('') : '<div class="qr-empty">No unconfirmed Todo candidates — structured contracts and live status are authoritative.</div>';
    }
    else if (queueTab === 'approvals') {
        html = pendingApprovals.length ? pendingApprovals.map(approvalCardHtml).join('') : '<div class="qr-empty">No pending approvals or SLA escalations.</div>';
    }
    listEl.innerHTML = html || '<div class="qr-empty">No tasks in this channel.</div>';
    listEl.querySelectorAll('[data-approve-act]').forEach(btn => btn.onclick = async (ev) => {
        ev.stopPropagation();
        ev.preventDefault();
        const act = btn.getAttribute('data-approve-act') || 'approve';
        const msgId = Number(btn.getAttribute('data-approve-msg') || 0);
        const rootId = Number(btn.getAttribute('data-approve-root') || msgId || 0);
        const targetReplyId = msgId || rootId;
        const agent = (btn.getAttribute('data-approve-agent') || 'opencode').replace(/^@/, '');
        const itemTxt = btn.getAttribute('data-approve-item') || 'approval';
        const lockKey = `${targetReplyId}:${itemTxt}`;
        const label = act === 'reject' ? '✕ 已拒绝' : '✓ 已批准';
        btn.disabled = true;
        apLocks[lockKey] = { mode: act === 'reject' ? 'reject' : 'approve', act, label, note: '', ts: Date.now() };
        store.set('apLocks', apLocks);
        lastQueueKey = '';
        renderQueueRail(refreshUnread(collectThreads()));
        mountApprovalGates($('timeline'));
        try {
            const res = await api('/messages', {
                method: 'POST',
                body: JSON.stringify({
                    from: 'lead',
                    to: ['#' === agent[0] ? agent : '@' + agent],
                    kind: act === 'approve' ? 'task' : 'msg',
                    body: act === 'approve'
                        ? `@${agent} [APPROVED #${targetReplyId} · ${itemTxt}] 操作员已批准「${itemTxt}」。请严格注意端口隔离、临时目录与生产保护，按批准范围继续执行后续步骤。`
                        : `@${agent} [REJECTED #${targetReplyId} · ${itemTxt}] 操作员暂不批准「${itemTxt}」。保持阻塞状态，勿执行受限操作。`,
                    reply_to: targetReplyId,
                }),
            });
            if (res && res.id && apLocks[lockKey]) {
                apLocks[lockKey].replyId = Number(res.id);
                store.set('apLocks', apLocks);
            }
            toast(act === 'approve' ? `Approved #${targetReplyId}` : `Rejected #${targetReplyId}`);
            lastStructKey = '';
            lastQueueKey = '';
            await load();
        }
        catch (e) {
            delete apLocks[lockKey];
            store.set('apLocks', apLocks);
            btn.disabled = false;
            lastQueueKey = '';
            renderQueueRail(refreshUnread(collectThreads()));
            toast(e?.message || 'Decision failed');
        }
    });
    listEl.querySelectorAll('[data-todo-dismiss]').forEach(x => x.onclick = (ev) => {
        ev.stopPropagation();
        ev.preventDefault();
        const tid = x.getAttribute('data-todo-dismiss') || '';
        if (tid) {
            dismissedTodos.add(tid);
            saveDismissedTodos();
            delete trackedTodos[tid];
            saveTrackedTodos();
        }
        trackUx('todo_dismiss', { id: tid });
        lastQueueKey = '';
        renderQueueRail(refreshUnread(collectThreads()));
        lastStructKey = '';
        renderTimeline(false);
    });
    async function dispatchAutoTodo(todo, btn) {
        if (!todo)
            return;
        const origTxt = btn ? btn.textContent : '';
        if (btn) {
            btn.disabled = true;
            btn.textContent = 'Sending…';
        }
        try {
            const res = await api('/messages', {
                method: 'POST',
                body: JSON.stringify({
                    from: 'lead',
                    to: ['@' + todo.agent],
                    kind: 'task',
                    body: todo.suggestedPrompt,
                    reply_to: todo.rootId,
                }),
            });
            const newId = Number(res && res.id || 0);
            // Keep todo visible in tracked lifecycle (queued -> running -> done strikethrough) instead of vanishing.
            trackedTodos[todo.id] = {
                id: todo.id,
                taskId: newId,
                rootId: todo.rootId,
                agent: todo.agent,
                category: todo.category,
                label: todo.label,
                priority: todo.priority,
                title: todo.title,
                evidence: todo.evidence,
                suggestedPrompt: todo.suggestedPrompt,
                ts: Date.now(),
            };
            saveTrackedTodos();
            trackUx('todo_auto_dispatch', { category: todo.category, rootId: todo.rootId, agent: todo.agent, taskId: newId });
            toast(`Dispatched #${newId} → @${todo.agent}`);
            lastQueueKey = '';
            lastStructKey = '';
            await load();
        }
        catch (e) {
            if (btn) {
                btn.disabled = false;
                btn.textContent = origTxt;
            }
            toast(e && e.message ? e.message : 'Dispatch failed');
        }
    }
    listEl.querySelectorAll('[data-todo-act]').forEach(b => b.onclick = (ev) => {
        ev.stopPropagation();
        ev.preventDefault();
        const tid = b.getAttribute('data-todo-act') || '';
        const todo = latestAutoTodos.find(x => x.id === tid);
        if (todo)
            void dispatchAutoTodo(todo, b);
    });
    listEl.querySelectorAll('[data-qr-dismiss]').forEach(x => x.onclick = (ev) => {
        ev.stopPropagation();
        ev.preventDefault();
        const id = Number(x.getAttribute('data-qr-dismiss'));
        const latest = Number(x.getAttribute('data-qr-latest')) || id;
        dismissedNeeds.set(id, latest);
        saveDismissedNeeds();
        trackUx('dismiss_needs');
        lastQueueKey = '';
        renderQueueRail(refreshUnread(collectThreads()));
        toast(`Dismissed #${id} from Needs you`);
    });
    listEl.querySelectorAll('[data-qr-open]').forEach(b => b.onclick = () => {
        openTask(Number(b.getAttribute('data-qr-open')), Number(b.getAttribute('data-qr-scroll-msg') || 0));
    });
}
if ($('qrTabs')) {
    $('qrTabs').querySelectorAll('[data-qtab]').forEach(b => b.onclick = () => {
        queueTab = b.getAttribute('data-qtab') || 'all';
        $('qrTabs').querySelectorAll('[data-qtab]').forEach(x => x.classList.toggle('on', x === b));
        lastQueueKey = '';
        renderQueueRail(refreshUnread(collectThreads()));
    });
}
function nodeTraceData(n) {
    const tr = traces.get(`${n.id}:${n.agent}`);
    if (tr && tr.lines && tr.lines.length) {
        return { events: parsedEvents(tr), secs: Number(tr.secs) || 0, live: n.status === 'live' || !!tr.live };
    }
    const msgs = state.messages || [];
    let rep = null;
    for (const m of msgs) {
        if (!m || m.kind !== 'report' || Number(m.reply_to) !== Number(n.id))
            continue;
        if (!rep || (m.from === n.agent && rep.from !== n.agent))
            rep = m;
    }
    if (rep) {
        const events = parseEvents(reportParts(rep.body).trace);
        return { events, secs: 0, live: n.status === 'live' };
    }
    return { events: [], secs: 0, live: n.status === 'live' };
}
function nodeTelemetry(n) {
    const td = nodeTraceData(n);
    const summary = summarizeTraceSpan(td.events, { secs: td.secs, live: td.live });
    const tr = traces.get(`${n.id}:${n.agent}`);
    if (n.status === 'live') {
        const sum = td.events.length ? summarizeActivity(td.events) : null;
        const ph = String((sum && sum.stage) || (tr && tr.status ? phaseOf(tr.status) : 'running'));
        return { phase: ph, secs: summary.secs, dur: summary.dur, events: td.events, live: true };
    }
    return {
        phase: n.status === 'done' ? 'done' : n.status === 'failed' ? 'failed' : 'queued',
        secs: summary.secs,
        dur: summary.dur,
        events: td.events,
        live: false,
    };
}
function renderDepGraphHtml(taskId) {
    const g = buildTaskGraph(state.messages || [], state.live_progress || [], taskId);
    if (!g)
        return { html: '', sig: '' };
    const allNodes = [...g.upstream, g.current, ...g.siblings, ...g.downstream];
    const telById = new Map();
    for (const n of allNodes)
        telById.set(Number(n.id), nodeTelemetry(n));
    const lineage = buildLineageTimeline(allNodes.map(n => {
        const tel = telById.get(Number(n.id));
        return { id: Number(n.id), agent: n.agent, status: n.status, ts: Number(n.ts || 0), secs: tel ? tel.secs : 0, live: tel ? tel.live : n.status === 'live', events: tel ? tel.events : [] };
    }));
    let liveN = 0, doneN = 0, failN = 0, openN = 0;
    const sigParts = [];
    for (const n of allNodes) {
        if (n.status === 'live')
            liveN++;
        else if (n.status === 'done')
            doneN++;
        else if (n.status === 'failed')
            failN++;
        else
            openN++;
        const tel = telById.get(Number(n.id)) || nodeTelemetry(n);
        const lsp = lineage.byId.get(Number(n.id));
        sigParts.push(`${n.id}:${n.status}:${tel.phase}:${tel.dur}:${lsp ? `${lsp.startMs}-${lsp.endMs}@${lsp.lane}` : ''}`);
    }
    const card = (n, role) => {
        const tel = telById.get(Number(n.id)) || nodeTelemetry(n);
        const lsp = lineage.byId.get(Number(n.id));
        const spanText = lsp ? `[${formatSpanDuration(lsp.offsetSec)}→${formatSpanDuration(lsp.endOffsetSec)}] · ${formatSpanDuration(lsp.durationSec)}` : '';
        const parTitle = lsp && lsp.parallelWith.length
            ? ` · parallel with ${lsp.parallelWith.map(id => '#' + id).join(', ')}`
            : '';
        const spanHtml = lsp && (lsp.durationSec > 0 || lsp.parallel)
            ? `<div class="dg-card-span" title="Execution span ${esc(spanText)}${esc(parTitle)}">
            <div class="dg-span-track"><i class="st-${esc(n.status)}" style="left:${lsp.leftPct}%;width:${Math.max(1.5, lsp.widthPct)}%"></i></div>
            <span class="dg-span-txt">${esc(spanText)}${lsp.parallel ? ' ∥' : ''}</span>
          </div>`
            : '';
        const badge = n.status === 'live'
            ? `<span class="dg-pill live"><span class="dot busy"></span>${esc(tel.phase)}${tel.dur ? ` · ${esc(tel.dur)}` : ''}</span>`
            : n.status === 'done'
                ? `<span class="dg-pill ok">✓ done${tel.dur ? ` · ${esc(tel.dur)}` : ''}</span>`
                : n.status === 'failed'
                    ? `<span class="dg-pill err">✗ failed${tel.dur ? ` · ${esc(tel.dur)}` : ''}</span>`
                    : `<span class="dg-pill open">○ queued${tel.dur ? ` · ${esc(tel.dur)}` : ''}</span>`;
        const parBadge = lsp && lsp.parallel
            ? `<span class="dg-pill par" title="Overlapping parallel execution${esc(parTitle)}">∥ parallel</span>`
            : '';
        return `<button type="button" class="dg-card role-${role} st-${esc(n.status)}" data-open="${esc(n.id)}" data-dg-node="${esc(n.id)}" data-dg-role="${role}" data-dg-st="${esc(n.status)}" data-dg-start-ms="${lsp ? lsp.startMs : ''}" data-dg-end-ms="${lsp ? lsp.endMs : ''}" data-dg-lane="${lsp ? lsp.lane : ''}" data-dg-parallel="${lsp && lsp.parallel ? '1' : '0'}" title="#${esc(n.id)} · @${esc(n.agent)} · ${esc(n.kind)} (${esc(n.status)}): ${esc(n.summary)}">
        <div class="dg-card-top">
          <span class="dg-sigil" style="background:${hue(n.agent)}">${esc(initials(n.agent))}</span>
          <span class="dg-id">#${esc(n.id)}</span>
          <span class="dg-ag">@${esc(n.agent)}</span>
        </div>
        ${spanHtml}
        <div class="dg-card-foot">${badge}${parBadge}</div>
      </button>`;
    };
    const upTier = g.upstream.length
        ? `<div class="dg-tier dg-tier-up"><span class="dg-tier-lbl">From</span><div class="dg-tier-nodes">${g.upstream.map((n, i) => (i ? '<span class="dg-step-arr" aria-hidden="true">→</span>' : '') + card(n, 'up')).join('')}</div></div>`
        : '';
    const midTier = `<div class="dg-tier dg-tier-mid"><span class="dg-tier-lbl">Here</span><div class="dg-tier-nodes">${card(g.current, 'cur')}${g.siblings.map(n => card(n, 'sib')).join('')}</div></div>`;
    const downTier = g.downstream.length
        ? `<div class="dg-tier dg-tier-down"><span class="dg-tier-lbl">Spawned</span><div class="dg-tier-nodes">${g.downstream.map(n => card(n, 'down')).join('')}</div></div>`
        : '';
    const stats = [
        liveN ? `<span class="dg-stat live"><span class="dot busy"></span>${liveN} live</span>` : '',
        doneN ? `<span class="dg-stat ok">✓ ${doneN} done</span>` : '',
        failN ? `<span class="dg-stat err">✗ ${failN} failed</span>` : '',
        openN ? `<span class="dg-stat open">○ ${openN} queued</span>` : '',
    ].filter(Boolean).join('');
    const flow = allNodes.length > 1 ? lineageFlowHtml(lineage) : '';
    const html = `<nav class="dep-graph" data-dep-graph="${esc(taskId)}" data-dep-sig="${esc(sigParts.join('|'))}" data-lineage-lanes="${lineage.lanes}" data-lineage-span-ms="${lineage.spanMs}" aria-label="Task dependency graph">
      <div class="dg-head">
        <span class="dg-title">Execution Lineage</span>
        <div class="dg-stats">${stats}</div>
      </div>
      ${flow}
      <div class="dg-stage">
        <svg class="dg-svg" aria-hidden="true"></svg>
        <div class="dg-tiers">${upTier}${midTier}${downTier}</div>
      </div>
    </nav>`;
    return { html, sig: sigParts.join('|') };
}
function drawDepGraphEdges(nav) {
    const stage = nav.querySelector('.dg-stage');
    const svg = nav.querySelector('.dg-svg');
    if (!stage || !svg)
        return;
    const sr = stage.getBoundingClientRect();
    const sw = Math.max(Math.round(stage.scrollWidth), Math.round(sr.width));
    const sh = Math.max(Math.round(stage.scrollHeight), Math.round(sr.height));
    if (sw < 20 || sh < 20)
        return;
    svg.setAttribute('viewBox', `0 0 ${sw} ${sh}`);
    svg.setAttribute('width', String(sw));
    svg.setAttribute('height', String(sh));
    const cur = stage.querySelector('.dg-card[data-dg-role="cur"]');
    if (!cur)
        return;
    const ups = [...stage.querySelectorAll('.dg-card[data-dg-role="up"]')];
    const sibs = [...stage.querySelectorAll('.dg-card[data-dg-role="sib"]')];
    const downs = [...stage.querySelectorAll('.dg-card[data-dg-role="down"]')];
    const pt = (el, side) => {
        const r = el.getBoundingClientRect();
        return {
            x: Math.round(r.left - sr.left + stage.scrollLeft + r.width / 2),
            y: Math.round(side === 'top' ? r.top - sr.top + stage.scrollTop : r.bottom - sr.top + stage.scrollTop),
        };
    };
    const paths = [];
    const spanOf = (el) => {
        const rawS = el.getAttribute('data-dg-start-ms') || '';
        const rawE = el.getAttribute('data-dg-end-ms') || '';
        if (!rawS || !rawE)
            return null;
        const startMs = Number(rawS);
        const endMs = Number(rawE);
        return Number.isFinite(startMs) && Number.isFinite(endMs) ? { startMs, endMs } : null;
    };
    const emitEdges = (parentEl, targets) => {
        const parentSpan = spanOf(parentEl);
        const specs = computeBusEdges(pt(parentEl, 'bottom'), targets.map(t => ({ pt: t.pt, cls: t.cls })));
        targets.forEach((t, i) => {
            const spec = specs[i];
            if (!spec)
                return;
            const rel = lineageEdgeRelation(parentSpan, spanOf(t.el));
            const cls = `${t.cls}${rel.parallel ? ' par' : ''}`;
            paths.push(`<path class="dg-edge ${cls}" d="${spec.d}" />`);
            if (rel.text) {
                paths.push(`<text class="dg-edge-lbl${rel.parallel ? ' par' : ''}" x="${t.pt.x}" y="${Math.max(10, spec.busY - 3)}" text-anchor="middle">${esc(rel.text)}</text>`);
            }
        });
    };
    const parentEl = ups.length ? ups[ups.length - 1] : null;
    if (parentEl) {
        const midTargets = [
            { el: cur, pt: pt(cur, 'top'), cls: `st-${cur.getAttribute('data-dg-st') || 'open'} to-cur` },
            ...sibs.map(s => ({ el: s, pt: pt(s, 'top'), cls: `st-${s.getAttribute('data-dg-st') || 'open'} to-sib` })),
        ];
        emitEdges(parentEl, midTargets);
    }
    if (downs.length) {
        const downTargets = downs.map(d => ({ el: d, pt: pt(d, 'top'), cls: `st-${d.getAttribute('data-dg-st') || 'open'} to-down` }));
        emitEdges(cur, downTargets);
    }
    svg.innerHTML = paths.join('');
}
function mountDepGraphs(rootEl) {
    const graphs = [...rootEl.querySelectorAll('.dep-graph')];
    if (!graphs.length)
        return;
    requestAnimationFrame(() => {
        for (const nav of graphs)
            drawDepGraphEdges(nav);
    });
}
function patchDepGraphs() {
    document.querySelectorAll('.dep-graph[data-dep-graph]').forEach(nav => {
        const tid = Number(nav.getAttribute('data-dep-graph') || 0);
        if (!tid)
            return;
        const prevSig = nav.getAttribute('data-dep-sig') || '';
        const next = renderDepGraphHtml(tid);
        if (!next.html || next.sig === prevSig)
            return;
        const tmp = document.createElement('div');
        tmp.innerHTML = next.html;
        const fresh = tmp.firstElementChild;
        if (fresh && nav.parentElement) {
            nav.replaceWith(fresh);
            requestAnimationFrame(() => drawDepGraphEdges(fresh));
        }
    });
}
window.addEventListener('resize', () => {
    document.querySelectorAll('.dep-graph').forEach(drawDepGraphEdges);
}, { passive: true });
let updateCursor = -1;
function updateEntriesFromThread(th) {
    if (!th)
        return [];
    // Updates are task completion events (reports) and messages — not session
    // lifecycle/control/progress entries and not the task assignment itself.
    const all = [th.root, ...(th.replies || [])].filter((m) => m && m.id && (m.kind === 'report' || m.kind === 'msg'));
    const seen = new Set();
    const ups = [];
    for (const m of all.sort((a, b) => Number(a.id) - Number(b.id))) {
        const id = Number(m.id);
        if (seen.has(id))
            continue;
        seen.add(id);
        const raw = String(m.body || '');
        let st = 'msg';
        let semantic = 'message';
        if (m.kind === 'report') {
            const rp = parseReport(raw);
            st = rp && rp.status === 'error' ? 'fail' : rp && rp.status === 'timeout' ? 'warn' : rp && rp.status === 'ok' ? 'ok' : 'info';
            semantic = 'task completion';
        }
        ups.push({ id, kind: m.kind, from: m.from || 'lead', status: st, semantic, len: Math.max(1, raw.length), cut: !!m.body_cut });
    }
    return ups;
}
function renderFocusUpdates(th) {
    const ups = updateEntriesFromThread(th);
    if (ups.length < 2)
        return '';
    const maxLen = Math.max(...ups.map(u => u.len));
    const bars = ups.map((u, i) => {
        const h = Math.max(12, Math.round((Math.log2(u.len + 1) / Math.max(1, Math.log2(maxLen + 1))) * 100));
        const active = i === (updateCursor < 0 ? ups.length - 1 : Math.min(updateCursor, ups.length - 1));
        const tip = `#${u.id} ${u.semantic} · @${u.from} · ${u.len} B${u.cut ? ' (preview)' : ''}`;
        return `<button type="button" class="upd-bar st-${esc(u.status)}${active ? ' on' : ''}" data-upd-id="${u.id}" data-upd-idx="${i}" title="${esc(tip)}" aria-label="Event ${i + 1} of ${ups.length}: ${esc(u.semantic)} #${u.id}"><span style="height:${h}%"></span></button>`;
    }).join('');
    return `<nav class="upd-inline" aria-label="Task completion events and messages">
      <div class="upd-chart" role="group" aria-label="Task events chart">${bars}</div>
      <button type="button" class="upd-btn" data-upd-step="-1" title="Previous event" aria-label="Previous event">‹</button>
      <button type="button" class="upd-btn" data-upd-step="1" title="Next event" aria-label="Next event">›</button>
      <span class="upd-count" id="updCount">${ups.length}</span>
    </nav>`;
}
function jumpToUpdate(id, idx) {
    const el = document.querySelector(`[data-msg-id="${CSS.escape(String(id))}"]`);
    if (!el)
        return;
    const nav = document.getElementById('focusUpdates');
    const bars = nav ? [...nav.querySelectorAll('.upd-bar')] : [];
    let cur = typeof idx === 'number' ? idx : bars.findIndex(b => Number(b.getAttribute('data-upd-id')) === id);
    if (cur >= 0)
        updateCursor = cur;
    bars.forEach((b, i) => b.classList.toggle('on', i === cur));
    const cnt = document.getElementById('updCount');
    if (cnt && cur >= 0) {
        const kind = bars[cur].getAttribute('title') || '';
        cnt.textContent = `${cur + 1}/${bars.length} · #${id}`;
        bars[cur].setAttribute('aria-current', 'true');
        bars.forEach((b, i) => { if (i !== cur)
            b.removeAttribute('aria-current'); });
        bars[cur].title = kind;
    }
    el.scrollIntoView({ block: 'center', behavior: 'auto' });
    el.classList.add('upd-target');
    window.setTimeout(() => el.classList.remove('upd-target'), 1300);
}
function stepUpdate(delta) {
    const nav = document.getElementById('focusUpdates');
    if (!nav)
        return;
    const bars = [...nav.querySelectorAll('.upd-bar')];
    if (!bars.length)
        return;
    const cur = updateCursor >= 0 ? updateCursor : bars.length - 1;
    const next = Math.max(0, Math.min(bars.length - 1, cur + delta));
    jumpToUpdate(Number(bars[next].getAttribute('data-upd-id')), next);
}
let lastDagKey = '';
let deliveryDagsSnapshot = null;
let deliveryDagsFetchedAt = 0;
let deliveryDagsBackoffUntil = 0;
let deliveryDagsFetching = false;
let deliveryDagsPendingForce = false;
function refreshDeliveryDags(force = false) {
    if (deliveryDagsFetching) {
        if (force)
            deliveryDagsPendingForce = true;
        return;
    }
    const now = Date.now();
    if (!force && now < deliveryDagsBackoffUntil)
        return;
    if (!force && deliveryDagsFetchedAt && now - deliveryDagsFetchedAt < 45000)
        return;
    deliveryDagsFetching = true;
    fetch(`${base}/delivery-dags.json`, { cache: 'no-store' })
        .then((r) => (r.ok ? r.json() : null))
        .then((d) => {
        if (d && Array.isArray(d.tracks)) {
            deliveryDagsFetchedAt = Date.now();
            deliveryDagsBackoffUntil = 0;
            deliveryDagsSnapshot = d;
            if (view === 'dag')
                renderMissionDagView(false);
        }
        else {
            deliveryDagsBackoffUntil = Date.now() + 30000;
        }
    })
        .catch(() => { deliveryDagsBackoffUntil = Date.now() + 30000; })
        .finally(() => {
        deliveryDagsFetching = false;
        if (deliveryDagsPendingForce) {
            deliveryDagsPendingForce = false;
            refreshDeliveryDags(true);
        }
    });
}
function renderMissionDagView(force = false) {
    const tl = $('timeline');
    if (!tl)
        return;
    refreshDeliveryDags(force);
    const tracks = buildMissionDags(state.messages || [], state.live_progress || [], deliveryDagsSnapshot);
    const dagKey = missionDagKey(tracks);
    if (!force && dagKey === lastDagKey)
        return;
    lastDagKey = dagKey;
    const statusLabel = {
        running: '● Running',
        waiting: '⏳ Waiting',
        blocked: '⚠ Blocked / Gate Fail',
        converged: '✓ Converged',
        quiet: '○ Quiet',
    };
    const stageIcon = {
        done: '✓',
        active: '●',
        failed: '✗',
        warn: '!',
        pending: '○',
    };
    const cardsHtml = tracks.map((tr) => {
        const isRealLedger = tr.dataSource === 'rl-delivery';
        const rawGrade = String(tr.score?.grade || '').trim().toLowerCase();
        const gradeCls = ['a', 'b', 'c', 'd', 'f'].includes(rawGrade) ? rawGrade : 'x';
        const scoreBadge = (tr.score && typeof tr.score.total === 'number' && typeof tr.score.max === 'number')
            ? `<span class="mdag-score gr-${gradeCls}">Grade ${esc(tr.score.grade || '?')} · ${Number(tr.score.total) || 0}/${Number(tr.score.max) || 100}</span>`
            : '';
        const srcBadge = isRealLedger
            ? `<span class="mdag-src real">RL-DELIVERY LEDGER</span>`
            : `<span class="mdag-src fallback">TASK FALLBACK (NO LEDGER)</span>`;
        const findings = Array.isArray(tr.findings) ? tr.findings : [];
        const findingsHtml = findings.length
            ? `<div class="mdag-findings" role="region" aria-label="Failures and stuck gates">
            <div class="mdag-findings-hd">${findings.some((f) => f.severity === 'error') ? '✗ Stuck / Gate Failures' : '! Warnings / Missing Data'} (${findings.length})</div>
            ${findings.slice(0, 6).map((f) => {
                const sev = f.severity === 'error' ? 'error' : 'warn';
                return `<div class="mdag-finding sev-${sev}">
              <span class="mdag-f-ic">${sev === 'error' ? '✗' : '!'}</span>
              <div class="mdag-f-body"><strong>${esc(f.title || '')}</strong><span>${esc(f.detail || '')}</span></div>
            </div>`;
            }).join('')}
          </div>`
            : '';
        const sotaOk = String(tr.status || '').toLowerCase() === 'converged' && String(tr.outcome || '').toLowerCase() === 'pass';
        const sotaClass = sotaOk ? 'sota-ok' : 'sota-pending';
        const sotaTitle = sotaOk
            ? '✓ SOTA Practice (Converged)'
            : '⚠ No SOTA Converged Yet — Current Decision';
        const sotaHtml = (tr.sotaDecision || tr.nextAction)
            ? `<div class="mdag-sota ${sotaClass}">
            <div class="mdag-sota-hd">${sotaTitle}</div>
            ${tr.sotaDecision ? `<div class="mdag-sota-dec">${esc(tr.sotaDecision)}</div>` : ''}
            ${tr.nextAction ? `<div class="mdag-sota-next"><strong>Next:</strong> ${esc(tr.nextAction)}</div>` : ''}
          </div>`
            : '';
        return `
      <section class="mdag-card st-${esc(tr.status)}" data-track="${esc(tr.id)}">
        <header class="mdag-hd">
          <div class="mdag-hd-main">
            <div class="mdag-title-row">
              <h2 class="mdag-h2">${esc(tr.title)}</h2>
              ${srcBadge}
              ${scoreBadge}
              <span class="mdag-status st-${esc(tr.status)}">${esc(statusLabel[tr.status] || tr.status)}</span>
              ${tr.docUrl ? `<a class="mdag-doc-link" href="${esc(tr.docUrl)}" target="_blank" rel="noopener noreferrer">Doc ↗</a>` : ''}
            </div>
            <div class="mdag-sub">${esc(tr.subtitle)}</div>
          </div>
          <div class="mdag-hd-acts">
            ${tr.latestTaskId ? `<button type="button" class="ghost sm" data-dag-open="${esc(tr.latestTaskId)}" data-dag-msg="${esc(tr.latestMsgId)}">Open #${esc(tr.latestTaskId)}</button>` : ''}
            <button type="button" class="ghost sm btn-primary-soft" data-dag-sync="${esc(tr.id)}" data-dag-title="${esc(tr.title)}">⟳ Check Progress</button>
          </div>
        </header>
        <div class="mdag-diag">
          <span class="mdag-diag-lbl">auto-study</span>
          <span class="mdag-diag-txt">${esc(tr.diagnosis)}</span>
          <span class="mdag-diag-meta">${isRealLedger ? `${Number(tr.recordCount) || 0} records · ${Number(tr.metricCount) || 0} metrics · ` : ''}${tr.truncated ? `window ${tr.nodes.length}/${tr.totalNodes} · ` : ''}${tr.mrCount} MR · ${tr.commitCount} SHA · ${tr.tlaDesignCount} TLA/Design${tr.agents.length ? ' · ' + esc(tr.agents.map(a => '@' + a).join(' ')) : ''}</span>
        </div>
        ${sotaHtml}
        ${findingsHtml}
        <div class="mdag-stages" role="list" aria-label="${esc(tr.title)} delivery stages">
          ${tr.stages.map((st) => `<div class="mdag-stage s-${esc(st.state)}" role="listitem" title="${esc(st.detail)}" aria-label="${esc(`${st.label}: ${st.state} — ${st.detail}`)}">
            <span class="mdag-stage-ic" aria-hidden="true">${stageIcon[st.state] || '○'}</span>
            <span class="mdag-stage-lbl">${esc(st.label)}</span>
          </div>`).join('')}
        </div>
        ${renderMissionDagSvg(tr)}
      </section>`;
    }).join('');
    tl.innerHTML = `<div class="mdag-shell">
      <div class="mdag-top">
        <div>
          <div class="mdag-top-title">Mission Progress &amp; Optimization Flow DAG</div>
          <div class="mdag-top-sub">WYSIWYG live view of <code>skill:rl-feedback-delivery</code> stages · click any DAG node to jump to its Relay thread</div>
        </div>
        <div class="mdag-legend">
          <span class="mdag-leg"><i class="lg feeds"></i>feeds</span>
          <span class="mdag-leg"><i class="lg supersedes"></i>supersedes (flat DAG)</span>
          <span class="mdag-leg"><i class="lg blocks"></i>blocks</span>
        </div>
      </div>
      ${cardsHtml}
    </div>`;
    tl.querySelectorAll('[data-dag-open]').forEach((el) => {
        const go = () => {
            const tid = Number(el.getAttribute('data-dag-open') || 0);
            const mid = Number(el.getAttribute('data-dag-msg') || 0);
            if (tid)
                openTask(tid, mid);
        };
        el.onclick = go;
        if (String(el.tagName || '').toLowerCase() !== 'button') {
            el.onkeydown = (e) => {
                if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    go();
                }
            };
        }
    });
    tl.querySelectorAll('[data-dag-sync]').forEach((btn) => {
        btn.onclick = () => {
            const title = btn.getAttribute('data-dag-title') || '';
            const id = btn.getAttribute('data-dag-sync') || '';
            setView('feed');
            bodyEl.value = `@opencode @flowkit 请按 skill:rl-feedback-delivery 汇报「${title}」(${id}) 当前准确进度、阻塞点、SQLite3 决策演进 DAG（输出 \`\`\`relay-dag JSON 块）以及下一步收敛计划。`;
            expandComposer(true);
            bodyEl.setSelectionRange(bodyEl.value.length, bodyEl.value.length);
            syncInput();
        };
    });
}
function renderTimeline(force) {
    const rt0 = performance.now();
    const unreadNow = refreshUnread(collectThreads());
    // Hidden tabs and an open reader/diff overlay cannot see the feed: defer all
    // timeline/run-output DOM work until the operator is back on it.
    if (timelineSuspended()) {
        occludedPending = true;
        return;
    }
    renderQueueRail(unreadNow);
    if (view === 'board') {
        renderBoard(unreadNow, force);
        return;
    }
    if (view === 'dag') {
        renderMissionDagView(!!force);
        return;
    }
    const fullList = buildThreads();
    paintSignalToggle();
    rebuildTraces();
    const list = (showProbes ? fullList : fullList.filter(th => th.root.kind !== 'probe')).slice(-threadWindow);
    const structKey = activeRoom + '|' + focusRoot + '|' + threadWindow + '|' + signalOnly + '|' + list.map(th => `${th.root.id}:${th.replies.length}:${th.replies.length ? th.replies[th.replies.length - 1].id : 0}:${progressStructKey(th.progressByTarget, traces)}`).join(';');
    const sc = $('feedScroll');
    if (!force && structKey === lastStructKey) {
        patchRuns(list);
        computeRunning(fullList);
        renderAgents();
        return;
    }
    const sel = typeof window !== 'undefined' && window.getSelection ? window.getSelection() : null;
    const hasSelection = !!(sel && sel.toString().trim().length > 0);
    const activeEl = typeof document !== 'undefined' ? document.activeElement : null;
    const editingInline = !!(activeEl && $('timeline') && $('timeline').contains(activeEl) && activeEl.matches('input, textarea'));
    if (!force && (scrolling || hasSelection || editingInline)) {
        pendingRender = true;
        return;
    }
    const atBottom = sc.scrollHeight - sc.scrollTop - sc.clientHeight < 140;
    // Capture exact reading anchor before DOM replacement when user is scrolled up,
    // so background polls never shift or jitter the message currently being read.
    let readingAnchor = null;
    if (!atBottom && !stickBottom && !firstLoad) {
        const msgEls = [...document.querySelectorAll('#timeline [data-msg-id]')];
        for (const el of msgEls) {
            const rect = el.getBoundingClientRect();
            if (rect.bottom > 72) {
                const mid = el.getAttribute('data-msg-id');
                if (mid)
                    readingAnchor = { msgId: mid, top: rect.top };
                break;
            }
        }
    }
    lastStructKey = structKey;
    if (!fullList.length) {
        $('timeline').innerHTML = `<div class="entry"><div class="entry-main">
        <div class="entry-head"><span class="who">${esc(activeRoom)}</span></div>
        <div class="body muted">No signal yet. Send a task below — address an agent with @ and watch it work.</div></div></div>`;
        return;
    }
    const filterBanner = activeRoom.startsWith('@')
        ? `<div class="view-note"><span>Viewing recent messages involving <b>${esc(activeRoom)}</b> (up to 80 threads). New messages send directly to <b>${esc(activeRoom)}</b>.</span><button type="button" class="act" id="clearAgentFilter">Show all</button></div>`
        : '';
    const moreThreads = fullList.length > list.length
        ? `<div class="entry"><div class="entry-main"><button type="button" class="act" id="earlierThreads">Show ${fullList.length - list.length} earlier tasks</button></div></div>`
        : '';
    const feedbackMap = aggregateFeedback(state.messages || [], 'lead');
    const feedbackButtonsHtml = (msgId) => {
        const fb = feedbackMap.get(msgId);
        const up = fb ? fb.up : 0;
        const down = fb ? fb.down : 0;
        const uv = fb ? fb.userVote : '';
        const cnt = fb ? fb.comments.length : 0;
        return `<button type="button" class="act fb-btn${uv === 'up' ? ' active-up' : ''}" data-fb-vote="${esc(msgId)}" data-vote="up" title="Upvote execution result for agent reflection">👍${up ? ' ' + up : ''}</button>`
            + `<button type="button" class="act fb-btn${uv === 'down' ? ' active-down' : ''}" data-fb-vote="${esc(msgId)}" data-vote="down" title="Downvote execution result for agent reflection">👎${down ? ' ' + down : ''}</button>`
            + `<button type="button" class="act fb-btn" data-fb-comment-toggle="${esc(msgId)}" title="Add a non-executing reflection comment">💬${cnt ? ' ' + cnt : ''}</button>`;
    };
    const feedbackPanelHtml = (msgId) => {
        const fb = feedbackMap.get(msgId);
        const list = (fb && fb.comments.length)
            ? `<div class="fb-comments"><div class="fb-comments-hd">Reflection notes · no execution (${fb.comments.length})</div>${fb.comments.map(cm => `<div class="fb-comment-item"><span class="fb-comment-meta">@${esc(cm.from)} · ${esc(relTime(cm.ts))}</span><span class="fb-comment-text">${esc(cm.text)}</span></div>`).join('')}</div>`
            : '';
        const form = `<form class="fb-form" data-fb-form="${esc(msgId)}" hidden><input type="text" class="fb-input" placeholder="Comment on result for future reflection (will NOT execute)…" maxlength="1000" /><button type="submit" class="act foot-primary">Save note</button></form>`;
        return list + form;
    };
    $('timeline').innerHTML = filterBanner + moreThreads + list.map(th => {
        const r = th.root;
        const isCol = collapsed.has(r.id);
        const renderRunsFor = (targetId) => {
            const liveMap = (th.progressByTarget && th.progressByTarget.get(targetId)) || new Map();
            const liveHtml = [...liveMap.entries()].map(([ag, pm]) => {
                const key = targetId + ':' + ag;
                const tr = traces.get(key) || { lines: [], secs: 0, status: '' };
                const runId = (pm && pm.reply_to) ? pm.reply_to : (pm && pm.id);
                return runPanel(key, ag, true, tr.status || parseProgress(pm.body).status, tr.secs, parsedEvents(tr), runOpen.has(key), runId, r.id);
            }).join('');
            const fin = [...new Map(th.replies.filter((x) => {
                    if (x.kind !== 'report')
                        return false;
                    if ((x.reply_to || r.id) !== targetId)
                        return false;
                    if (liveMap.has(x.from))
                        return false;
                    const tr = traces.get(targetId + ':' + x.from);
                    return tr && tr.lines.length && hasExecutionTrace(parsedEvents(tr));
                }).map((x) => [x.from, x])).values()];
            const doneHtml = fin.map(x => {
                const key = targetId + ':' + x.from;
                const tr = traces.get(key);
                return runPanel(key, x.from, false, `finished${tr.secs ? ' · ' + tr.secs + 's' : ''}`, tr.secs, parsedEvents(tr), runOpen.has(key), '', r.id);
            }).join('');
            return liveHtml + doneHtml;
        };
        const rootRuns = renderRunsFor(r.id);
        const long = false;
        const status = statusOf(th);
        const agent = [...th.progress.keys()][0] || cleanTargets(r)[0] || (th.replies.find(x => x.kind === 'report') || {}).from || '';
        const hasReport = th.replies.some(x => x.kind === 'report');
        const seen = new Set();
        const unique = th.replies.filter(c => {
            if (signalOnly && !focusRoot && isInternalNoiseMessage(c))
                return false;
            if (c.kind === 'control' || c.kind === 'status')
                return true;
            const k = c.kind + '\u0000' + c.from + '\u0000' + (c.reply_to || 0) + '\u0000' + String(c.body || '');
            if (seen.has(k))
                return false;
            seen.add(k);
            return true;
        });
        const dupCount = th.replies.length - unique.length;
        const isReplyLive = (cid) => {
            const m = th.progressByTarget && th.progressByTarget.get(cid);
            return !!(m && m.size > 0);
        };
        const expandAll = expandedReplies.has(r.id) || focusRoot === r.id;
        const visible = selectVisibleReplies(unique, isReplyLive, expandAll);
        const replyNodes = buildConversationTree(r, visible);
        const hidden = unique.length - visible.length;
        const replies = th.replies.length ? `<div class="replies ${isCol ? 'collapsed' : ''}">
        ${hidden > 0 ? `<button type="button" class="act" data-show-earlier="${esc(r.id)}">Show ${hidden} earlier ${hidden === 1 ? 'reply' : 'replies'}</button>` : ''}
        ${replyNodes.map(node => {
            const c = node.msg;
            const bad = c.kind === 'report' && isTimeout(c.body);
            const longC = false;
            const replyRuns = renderRunsFor(c.id);
            const replyLive = isReplyLive(c.id);
            const canFocusJob = replyLive || c.kind === 'task' || c.kind === 'review';
            const replyAgent = (c.kind === 'report' && c.from && c.from !== 'lead' && c.from !== 'system') ? c.from : '';
            const parentRefHtml = (node.parentId && node.parentId !== r.id)
                ? `<span class="reply-parent-ref" title="Replying to #${esc(node.parentId)}">↩ ${node.parentFrom ? '@' + esc(node.parentFrom) + ' ' : ''}#${esc(node.parentId)}</span>`
                : '';
            const discussPillHtml = node.meta.isDialogue
                ? `<span class="dlg-move dlg-${esc(node.meta.move)}">${esc(node.meta.move.replace('_', ' '))}${node.meta.turn ? ` ${node.meta.turn}/${node.meta.maxTurns}` : ''}</span>`
                : '';
            return `<div class="reply${replyLive ? ' is-live' : ''}${node.depth > 1 ? ' is-nested' : ''}" data-msg-id="${esc(c.id)}" data-depth="${esc(node.depth)}">
          <div class="entry-head">
            ${headIdentity(c)}
            <span class="kind ${esc(c.kind)} ${bad ? 'bad' : ''}">${esc(c.kind)}${bad ? ' · timeout' : ''}</span>
            ${discussPillHtml}
            ${parentRefHtml}
            ${c.kind === 'task' ? continuationBadge(c.body) : ''}
            ${chainBadge(c)}
            <span class="id">${esc(relTime(c.ts))} · </span>${idBadge(c.id)}
          </div>
          ${replyHtml(c)}
          ${replyRuns}
          <div class="foot reply-foot">
            <div class="foot-actions">
              ${canFocusJob ? `<button type="button" class="act focus-job-btn" data-open="${esc(c.id)}" title="Open #${esc(c.id)} in its own dedicated job view">Focus job</button>` : ''}
              ${focusRoot !== r.id ? `<button type="button" class="act" data-session-input="${esc(r.id)}" title="Compose directly in session #${esc(r.id)}">Session input</button>` : ''}
              ${replyAgent ? `<button type="button" class="act" data-forward="${esc(c.id)}" title="Quote this report to another @agent">Forward</button>` : ''}
              ${c.kind === 'report' ? feedbackButtonsHtml(c.id) : ''}
              <button type="button" class="act" data-reply="${esc(c.id)}" title="Reply to #${esc(c.id)}">Reply</button>
              ${canReadDoc(c) ? `<button type="button" class="act doc-read-btn" data-open-doc="${esc(c.id)}" title="Open interactive Markdown reader">Read</button>` : ''}
              <button type="button" class="act" data-copy="${esc(c.id)}" title="Copy message text">Copy</button>
              ${longC ? `<button type="button" class="act" data-body-toggle="body-${esc(c.id)}" data-expand-label="Full report">Full report</button>` : ''}
            </div>
          </div>
          ${c.kind === 'report' ? feedbackPanelHtml(c.id) : ''}
        </div>`;
        }).join('')}</div>` : '';
        if (r.kind === 'probe' && !probeOpen.has(r.id)) {
            const pr = th.replies.find(x => x.kind === 'report');
            const verdict = pr ? (isTimeout(pr.body) ? 'no answer' : 'answered') : (th.progress.size ? 'running' : 'open');
            return `<article class="entry probe" data-task="${esc(r.id)}" data-status="${esc(status)}">
          <div class="probe-row">
            <span class="kind probe">probe</span>
            <span class="probe-agent">${esc(agent || '—')}</span>
            <span class="probe-verdict ${verdict === 'answered' ? 'ok' : ''}">${esc(verdict)}</span>
            <span class="probe-text">${esc(oneLine(r.body, 360))}</span>
            <div class="spacer"></div>
            <span class="id">${esc(relTime(r.ts))} · </span>${idBadge(r.id)}
            <button type="button" class="act" data-reply="${esc(r.id)}">Reply</button>
            <button type="button" class="act" data-copy="${esc(r.id)}">Copy</button>
            <button type="button" class="act" data-probe-open="${esc(r.id)}">show</button>
          </div>
        </article>`;
        }
        const depGraphHtml = focusRoot === r.id ? renderDepGraphHtml(r.id).html : '';
        const focusTodos = focusRoot === r.id ? latestAutoTodos.filter(t => t.rootId === r.id) : [];
        const focusTodosHtml = focusTodos.length
            ? `<div class="focus-todos" aria-label="Auto-discovered todos">
            <div class="focus-todos-hd"><span>Todo candidates · heuristic / unconfirmed (${focusTodos.filter(t => t.lifecycle !== 'done').length}/${focusTodos.length})</span></div>
            ${focusTodos.map(t => {
                const lc = t.lifecycle || 'open';
                const stPill = lc === 'open' ? ''
                    : `<span class="todo-state ${esc(lc)}">${lc === 'running' ? '● running' : lc === 'queued' ? '◔ queued' : lc === 'waiting' ? '⏳ waiting' : lc === 'done' ? '✓ done' : '✗ failed'} #${t.dispatchedTaskId}</span>`;
                const act = (lc === 'open' || lc === 'failed')
                    ? `<button type="button" class="todo-btn primary" data-ftodo-act="${esc(t.id)}">${lc === 'failed' ? 'Retry' : (t.category === 'context_drift' ? '回归对比' : 'Follow up')}</button>`
                    : (t.dispatchedTaskId ? `<button type="button" class="todo-btn" data-open="${t.dispatchedTaskId}">Open #${t.dispatchedTaskId}</button>` : '');
                return `<div class="focus-todo-row st-${esc(lc)}">
                <span class="todo-cat">${esc(t.priority)} · ${esc(t.label)}</span>
                ${stPill}
                <span class="ft-ev" title="${esc(t.evidence)}">${esc(t.evidence)}</span>
                ${act}
                <button type="button" class="todo-btn" data-ftodo-dismiss="${esc(t.id)}" title="Dismiss">×</button>
              </div>`;
            }).join('')}
          </div>`
            : '';
        const liveSubChips = [];
        if (th.progressByTarget) {
            th.progressByTarget.forEach((agentMap, tid) => {
                if (Number(tid) === r.id)
                    return;
                const ags = [...agentMap.keys()].filter(Boolean);
                if (!ags.length)
                    return;
                const tr = traces.get(`${tid}:${ags[0]}`);
                const dur = tr && tr.secs
                    ? (tr.secs >= 3600 ? `${Math.floor(tr.secs / 3600)}h${Math.floor((tr.secs % 3600) / 60)}m` : tr.secs >= 60 ? `${Math.floor(tr.secs / 60)}m` : `${tr.secs}s`)
                    : '';
                liveSubChips.push(`<button type="button" class="subjob-chip" data-open="${esc(tid)}" title="Open #${esc(tid)} in its own dedicated job page"><span class="dot busy"></span><span>@${esc(ags.join(', @'))}</span><span class="mono">#${esc(tid)}</span>${dur ? `<span class="subjob-dur">${esc(dur)}</span>` : ''}</button>`);
            });
        }
        const subJobsBar = liveSubChips.length
            ? `<div class="subjobs-bar" aria-label="Active derived jobs"><span class="subjobs-lbl">Running jobs</span>${liveSubChips.join('')}</div>`
            : '';
        const isUnread = unreadNow.has(r.id);
        const timedOut = th.replies.some(x => x.kind === 'report' && isTimeout(x.body)) && !th.progress.size;
        const rootSubj = subjectOf(r).name;
        const fwdRoot = r.kind === 'msg' ? renderForwardCallbackStrip(r.body, r) : null;
        const rootBody = r.kind === 'report' ? fmtReport(r.body, r.id) : (fwdRoot || renderKindBody(r, r.body));
        const bodyInner = `${rootBody}${cutNotice(r)}`;
        const bodyHtml = `<div class="body ${long ? 'clamp' : ''}" id="body-${esc(r.id)}">${bodyInner}</div>`;
        return `<article class="entry ${th.progress.size ? 'live' : ''} ${isUnread ? 'unread' : ''}" data-task="${esc(r.id)}" data-msg-id="${esc(r.id)}"
        data-status="${esc(status)}" data-agent="${esc(agent)}" data-has-report="${hasReport ? '1' : '0'}"
        style="--node:${hue(rootSubj)}">
        <div class="entry-main">
          <div class="entry-head">
            ${headIdentity(r)}
            <span class="kind ${esc(r.kind)}">${esc(r.kind)}</span>
            ${continuationBadge(r.body)}
            ${statusChip(status)}
            ${isUnread ? `<span class="kind new">new</span>` : ''}
            ${chainBadge(r)}
            <span class="id">${esc(relTime(r.ts))} · </span>${idBadge(r.id)}
          </div>
          ${depGraphHtml}
          ${focusTodosHtml}
          ${bodyHtml}
          ${subJobsBar}
          ${rootRuns}
          <div class="foot">
            <div class="foot-meta">
              ${unique.length ? `<button type="button" class="act foot-count" data-toggle="${esc(r.id)}">${isCol ? '▸' : '▾'} ${unique.length} ${unique.length === 1 ? 'reply' : 'replies'}${dupCount ? ` · ${dupCount} duplicate` : ''}</button>` : ''}
            </div>
            <div class="foot-actions">
              ${focusRoot !== r.id ? `<button type="button" class="act" data-open="${esc(r.id)}">Open</button>` : ''}
              ${(!focusRoot && hasReport && agent && !th.progress.size) ? `<button type="button" class="act foot-primary ${timedOut ? 'cont-hi' : ''}" data-continue="${esc(r.id)}" data-agent="${esc(agent)}" data-timed-out="${timedOut ? '1' : '0'}" title="${esc(timedOut ? `Resume interrupted task in @${agent}'s bound session` : `Follow up in @${agent}'s bound session`)}">${timedOut ? 'Resume' : 'Continue'}</button>` : ''}
              ${(!focusRoot && hasReport) ? `<button type="button" class="act" data-rerun="${esc(r.id)}" data-agent="${esc(agent)}" title="Start a new task with the previous report and trace tail attached">Rerun</button>` : ''}
              ${feedbackButtonsHtml(r.id)}
              ${focusRoot !== r.id ? `<button type="button" class="act" data-reply="${esc(r.id)}" title="Reply to #${esc(r.id)}">Reply</button>` : ''}
              ${canReadDoc(r) ? `<button type="button" class="act doc-read-btn" data-open-doc="${esc(r.id)}" title="Open interactive Markdown reader">Read</button>` : ''}
              <button type="button" class="act" data-copy="${esc(r.id)}" title="Copy message text">Copy</button>
              ${long ? `<button type="button" class="act" data-body-toggle="body-${esc(r.id)}" data-expand-label="Expand">Expand</button>` : ''}
            </div>
          </div>
          ${feedbackPanelHtml(r.id)}
          ${replies}
        </div>
      </article>`;
    }).join('');
    if (activeRoom.startsWith('@')) {
        const cf = document.getElementById('clearAgentFilter');
        if (cf)
            cf.onclick = () => selectRoom('all');
    }
    if (moreThreads) {
        const el = document.getElementById('earlierThreads');
        if (el)
            el.onclick = () => { threadWindow += THREAD_WINDOW; lastStructKey = ''; renderTimeline(false); };
    }
    bindTimeline();
    mountDepGraphs($('timeline'));
    mountDispatchDuplex($('timeline'));
    mountApprovalGates($('timeline'));
    $('timeline').querySelectorAll('[data-ftodo-act]').forEach((b) => b.onclick = async () => {
        const tid = b.getAttribute('data-ftodo-act') || '';
        const todo = latestAutoTodos.find(x => x.id === tid);
        if (!todo)
            return;
        const origTxt = b.textContent;
        b.disabled = true;
        b.textContent = 'Sending…';
        try {
            const res = await api('/messages', {
                method: 'POST',
                body: JSON.stringify({
                    from: 'lead',
                    to: ['@' + todo.agent],
                    kind: 'task',
                    body: todo.suggestedPrompt,
                    reply_to: todo.rootId,
                }),
            });
            const newId = Number(res && res.id || 0);
            trackedTodos[todo.id] = {
                id: todo.id,
                taskId: newId,
                rootId: todo.rootId,
                agent: todo.agent,
                category: todo.category,
                label: todo.label,
                priority: todo.priority,
                title: todo.title,
                evidence: todo.evidence,
                suggestedPrompt: todo.suggestedPrompt,
                ts: Date.now(),
            };
            saveTrackedTodos();
            trackUx('focus_todo_auto_dispatch', { category: todo.category, rootId: todo.rootId, agent: todo.agent, taskId: newId });
            toast(`Dispatched #${newId} → @${todo.agent}`);
            lastQueueKey = '';
            lastStructKey = '';
            await load();
        }
        catch (e) {
            b.disabled = false;
            b.textContent = origTxt;
            toast(e && e.message ? e.message : 'Dispatch failed');
        }
    });
    $('timeline').querySelectorAll('[data-ftodo-dismiss]').forEach((b) => b.onclick = () => {
        const tid = b.getAttribute('data-ftodo-dismiss') || '';
        if (tid) {
            dismissedTodos.add(tid);
            saveDismissedTodos();
            delete trackedTodos[tid];
            saveTrackedTodos();
        }
        trackUx('focus_todo_dismiss', { id: tid });
        lastQueueKey = '';
        renderQueueRail(refreshUnread(collectThreads()));
        lastStructKey = '';
        renderTimeline(true);
    });
    computeRunning(fullList);
    renderAgents();
    const stick = stickBottom || (follow && atBottom);
    const settling = stick && firstLoad;
    stickBottom = false;
    if (stick) {
        sc.scrollTop = sc.scrollHeight;
    }
    else if (readingAnchor) {
        const again = document.querySelector(`#timeline [data-msg-id="${readingAnchor.msgId}"]`);
        if (again) {
            const drift = again.getBoundingClientRect().top - readingAnchor.top;
            if (Math.abs(drift) >= 1)
                sc.scrollTop += drift;
        }
    }
    // Hydrate run output that ended up in the viewport after scroll positioning,
    // then re-settle the bottom anchor so lazy bodies cannot leave a gap.
    syncVisibleRunPanels(false);
    if (stick) {
        sc.scrollTop = sc.scrollHeight;
    }
    else if (readingAnchor) {
        const again = document.querySelector(`#timeline [data-msg-id="${readingAnchor.msgId}"]`);
        if (again) {
            const drift = again.getBoundingClientRect().top - readingAnchor.top;
            if (Math.abs(drift) >= 1)
                sc.scrollTop += drift;
        }
    }
    // The first paint is measured before fonts and the composer settle, so the
    // feed would stop a hundred pixels short of the newest task.
    if (settling)
        requestAnimationFrame(() => { sc.scrollTop = sc.scrollHeight; });
    updateJump();
    updateFocusBar();
    syncNavButtons();
    perf.push(perf.renderMs, Math.round((performance.now() - rt0) * 10) / 10, 40);
    perf.nodes = document.getElementsByTagName('*').length;
    observeCutNotices();
    if (firstLoad && hashTask())
        setTimeout(() => focusTask(hashTask()), 60);
}
function bindTimeline() {
    const byId = new Map((state.messages || []).map(m => [m.id, m]));
    const tl = $('timeline');
    tl.querySelectorAll('[data-toggle]').forEach(b => b.onclick = () => {
        const id = Number(b.getAttribute('data-toggle'));
        collapsed.has(id) ? collapsed.delete(id) : collapsed.add(id);
        withAnchor(() => { lastStructKey = ''; renderTimeline(true); });
    });
    tl.querySelectorAll('[data-continue]').forEach(b => b.onclick = () => {
        const id = Number(b.getAttribute('data-continue'));
        const ag = b.getAttribute('data-agent') || '';
        const to = b.getAttribute('data-timed-out') === '1';
        openTask(id);
        const msgs = state.messages || [];
        const lastRep = [...msgs].reverse().find(m => m.reply_to === id && m.kind === 'report' && (!ag || m.from === ag));
        const refId = lastRep ? lastRep.id : id;
        bodyEl.value = continuePrompt(ag, refId, to);
        expandComposer(true);
        bodyEl.setSelectionRange(bodyEl.value.length, bodyEl.value.length);
        syncInput();
    });
    tl.querySelectorAll('[data-probe-open]').forEach(b => b.onclick = () => {
        probeOpen.add(Number(b.getAttribute('data-probe-open')));
        withAnchor(() => { lastStructKey = ''; renderTimeline(true); });
    });
    tl.querySelectorAll('[data-rerun]').forEach(b => b.onclick = () => rerunTask(Number(b.getAttribute('data-rerun')), b.getAttribute('data-agent')));
    tl.querySelectorAll('[data-show-earlier]').forEach(b => b.onclick = () => {
        expandedReplies.add(Number(b.getAttribute('data-show-earlier')));
        withAnchor(() => { lastStructKey = ''; renderTimeline(true); });
    });
    tl.querySelectorAll('[data-reply]').forEach(b => b.onclick = () => { const m = byId.get(Number(b.getAttribute('data-reply'))); if (m)
        setReply(m); });
    tl.querySelectorAll('[data-fb-vote]').forEach((b) => b.onclick = () => {
        const targetId = Number(b.getAttribute('data-fb-vote') || 0);
        const v = b.getAttribute('data-vote') === 'down' ? 'down' : 'up';
        const cur = aggregateFeedback(state.messages || [], 'lead').get(targetId)?.userVote || '';
        const next = cur === v ? '' : v;
        postFeedback(targetId, { type: 'vote', vote: next });
    });
    tl.querySelectorAll('[data-fb-comment-toggle]').forEach((b) => b.onclick = () => {
        const targetId = b.getAttribute('data-fb-comment-toggle');
        const form = tl.querySelector(`[data-fb-form="${CSS.escape(String(targetId))}"]`);
        if (!form)
            return;
        form.hidden = !form.hidden;
        if (!form.hidden)
            form.querySelector('.fb-input')?.focus();
    });
    tl.querySelectorAll('[data-fb-form]').forEach((f) => f.onsubmit = async (e) => {
        e.preventDefault();
        const targetId = Number(f.getAttribute('data-fb-form') || 0);
        const inp = f.querySelector('.fb-input');
        const text = String(inp?.value || '').trim();
        if (!text || !targetId)
            return;
        if (inp)
            inp.value = '';
        f.hidden = true;
        await postFeedback(targetId, { type: 'comment', text });
    });
    tl.querySelectorAll('[data-ir-run]').forEach((b) => b.onclick = (e) => {
        e.stopPropagation();
        const stopId = Number(b.getAttribute('data-ir-run') || 0);
        const rootId = Number(b.getAttribute('data-ir-root') || stopId);
        const ag = b.getAttribute('data-ir-agent') || '';
        openInterruptRestartBar(rootId, ag, stopId);
    });
    tl.querySelectorAll('[data-ask-reply]').forEach(b => {
        // Handled with lock + persistence in mountApprovalGates().
        if (b.dataset.askWired === '1')
            return;
    });
    tl.querySelectorAll('[data-forward]').forEach(b => b.onclick = () => {
        const m = byId.get(Number(b.getAttribute('data-forward')));
        if (!m)
            return;
        const f = m.kind === 'report' ? reportFields(m.body) : { narrative: String(m.body || '') };
        const snippet = clip(String(f.narrative || m.body || '').trim(), 2000);
        bodyEl.value = `@ [ref @${m.from} #${m.id}]\n${snippet}\n\n请审阅并给出结论。`;
        expandComposer(true);
        bodyEl.setSelectionRange(1, 1);
        syncInput();
        showMention();
        toast(`Forwarding #${m.id} — pick target @agent`);
    });
    tl.querySelectorAll('[data-copy]').forEach(b => b.onclick = async () => {
        const m = byId.get(Number(b.getAttribute('data-copy')));
        if (m) {
            try {
                await navigator.clipboard.writeText(m.body || '');
                toast('Copied');
            }
            // code-lint: allow(taste.swallowed-failure) - clipboard write failed; no alternate copy path here
            catch (e) { }
        }
    });
    tl.querySelectorAll('[data-at]').forEach(el => el.onclick = () => { const n = el.getAttribute('data-at'); if (n && n !== 'lead' && n !== 'system')
        insertMention(n); });
    tl.querySelectorAll('.mention[data-m]').forEach(el => el.onclick = () => { const m = el.getAttribute('data-m'); if (m && m.startsWith('@'))
        insertMention(m.slice(1)); });
    tl.querySelectorAll('[data-body-toggle]').forEach(b => b.onclick = () => {
        const body = document.getElementById(b.getAttribute('data-body-toggle'));
        if (!body)
            return;
        const expandLabel = b.getAttribute('data-expand-label') || 'Expand';
        b.textContent = body.classList.toggle('clamp') ? expandLabel : 'Collapse';
    });
    tl.querySelectorAll('.copy-code').forEach(b => b.onclick = async () => {
        try {
            await navigator.clipboard.writeText(codeStore.get(b.getAttribute('data-code')) || '');
            const prev = b.textContent;
            b.textContent = 'Copied ✓';
            setTimeout(() => { b.textContent = prev || 'Copy'; }, 1400);
            toast('Code copied');
        }
        // code-lint: allow(taste.swallowed-failure) - code copy fallback failed; button state stays unchanged
        catch (e) { }
    });
    tl.querySelectorAll('[data-code-expand]').forEach(b => b.onclick = () => {
        const fig = b.closest('figure.code');
        if (!fig)
            return;
        const total = b.getAttribute('data-code-expand') || '';
        withAnchor(() => {
            const folded = fig.classList.toggle('code-fold');
            b.textContent = folded ? `Expand ${total} lines` : 'Collapse';
        });
    });
    tl.querySelectorAll('[data-jump-sec]').forEach(b => b.onclick = () => {
        const id = b.getAttribute('data-jump-sec');
        const target = id ? document.getElementById(id) : null;
        if (!target)
            return;
        const clamped = target.closest('.body.clamp, .reply-body.clamp');
        if (clamped)
            clamped.classList.remove('clamp');
        target.scrollIntoView({ block: 'start' });
        target.classList.add('sec-flash');
        setTimeout(() => target.classList.remove('sec-flash'), 900);
    });
    tl.querySelectorAll('[data-run]').forEach(sec => {
        const key = sec.getAttribute('data-run');
        const toggle = sec.querySelector('.run-toggle');
        if (toggle)
            toggle.onclick = () => {
                const opening = !runOpen.has(key);
                if (opening)
                    runOpen.add(key);
                else
                    runOpen.delete(key);
                withAnchor(() => {
                    sec.classList.toggle('open', opening);
                    toggle.textContent = opening ? 'Shrink' : 'Expand';
                    if (opening && sec.getAttribute('data-run-hydrated') !== '1') {
                        const tr = traces.get(key);
                        const live = sec.classList.contains('live');
                        if (tr) {
                            syncRunChrome(sec, key, tr, live);
                            paintRunBody(sec, key, tr, live, true);
                            deferredRuns.delete(key);
                        }
                    }
                    fitRunBodies();
                });
            };
        const open = sec.querySelector('.run-open');
        if (open)
            open.onclick = (e) => {
                e.preventDefault();
                e.stopPropagation();
                const rootAttr = open.getAttribute('data-focus-root');
                focusTask(Number(rootAttr || sec.getAttribute('data-run').split(':')[0]));
            };
        const stopBtn = sec.querySelector('.run-stop');
        if (stopBtn)
            stopBtn.onclick = (e) => {
                e.preventDefault();
                e.stopPropagation();
                // The panel is keyed by the thread root; the runner owns the message
                // that is actually executing, so stop that one.
                const agent = sec.getAttribute('data-run').split(':')[1];
                const id = Number(stopBtn.getAttribute('data-stop-id') || sec.getAttribute('data-run').split(':')[0]);
                stopTask(agent, id);
            };
        const copy = sec.querySelector('.run-copy');
        if (copy)
            copy.onclick = async (e) => {
                e.preventDefault();
                e.stopPropagation();
                const tr = traces.get(key);
                try {
                    await navigator.clipboard.writeText((tr ? tr.lines : []).join('\n'));
                    toast('Trace copied');
                }
                // code-lint: allow(taste.swallowed-failure) - trace clipboard write failed; no alternate copy path here
                catch (err) { }
            };
        sec.querySelectorAll('[data-filter]').forEach(b => b.onclick = () => {
            filter = b.getAttribute('data-filter');
            store.set('filter', filter);
            withAnchor(() => { lastStructKey = ''; renderTimeline(true); });
        });
        sec.querySelectorAll('[data-expand]').forEach(b => b.onclick = () => {
            const tr = traces.get(key);
            if (!tr)
                return;
            const n = parsedEvents(tr).length;
            let any = false;
            for (let i = 0; i < n; i++) {
                if (evOpen.has(key + '#' + i))
                    any = true;
            }
            for (let i = 0; i < n; i++) {
                any ? evOpen.delete(key + '#' + i) : evOpen.add(key + '#' + i);
            }
            b.textContent = any ? 'open all' : 'close all';
            lastStructKey = '';
            renderTimeline(false);
        });
        sec.querySelectorAll('[data-ev]').forEach(row => {
            if (row.getAttribute('data-static'))
                return;
            row.onclick = () => {
                const k = row.getAttribute('data-ev');
                evOpen.has(k) ? evOpen.delete(k) : evOpen.add(k);
                row.classList.toggle('open');
                row.querySelectorAll('.ev-out, .ev-diff').forEach(x => x.classList.toggle('show', evOpen.has(k)));
            };
        });
    });
    observeRunPanels();
    requestAnimationFrame(() => fitRunBodies());
    tl.querySelectorAll('details').forEach(d => {
        if (!d.__fitBound) {
            d.__fitBound = true;
            d.addEventListener('toggle', () => requestAnimationFrame(() => fitRunBodies()));
        }
    });
    // Trace appendices inside reports share the event-row toggle and remember
    // whether they are open per message. Closed details hold no event DOM until
    // the reader opens them.
    tl.querySelectorAll('.report-trace-body').forEach(b => bindRunEventToggles(b));
    tl.querySelectorAll('details.report-trace').forEach(d => {
        const id = Number(d.getAttribute('data-trace-id'));
        if (reportTraceOpen.has(id) !== d.open)
            d.open = reportTraceOpen.has(id);
        hydrateReportTrace(d);
        d.addEventListener('toggle', () => {
            if (d.open) {
                reportTraceOpen.add(id);
                hydrateReportTrace(d);
            }
            else {
                reportTraceOpen.delete(id);
            }
        });
    });
}
function hydrateReportTrace(d) {
    if (!d.open)
        return;
    const id = Number(d.getAttribute('data-trace-id'));
    const bodyEl = d.querySelector('.report-trace-body');
    if (!bodyEl || bodyEl.getAttribute('data-trace-lazy') !== '1')
        return;
    const events = reportTraceEvents.get(id) || [];
    bodyEl.innerHTML = eventsHtml('rt' + id, events, 0);
    bodyEl.removeAttribute('data-trace-lazy');
    bindRunEventToggles(bodyEl);
}
function fitRunBodies() {
    if (timelineSuspended())
        return;
    const sc = $('feedScroll');
    if (!sc)
        return;
    const feedRect = sc.getBoundingClientRect();
    if (!feedRect || feedRect.height < 120)
        return;
    const runs = [...document.querySelectorAll('#timeline section.run[data-run]')];
    if (!runs.length)
        return;
    const focused = !!focusRoot;
    runs.forEach((sec, idx) => {
        const body = sec.querySelector('.run-body');
        if (!body)
            return;
        if (sec.getAttribute('data-run-hydrated') !== '1')
            return;
        const expanded = sec.classList.contains('open');
        const nearBottom = body.scrollHeight - body.scrollTop - body.clientHeight < 36;
        const bodyRect = body.getBoundingClientRect();
        const foot = sec.querySelector('.run-foot');
        const footHeight = foot ? Math.ceil(foot.getBoundingClientRect().height) : 28;
        const h = computeAdaptiveRunBodyHeight({
            feedTop: feedRect.top,
            feedBottom: feedRect.bottom,
            bodyTop: bodyRect.top,
            footHeight,
            focused,
            expanded,
            isLive: sec.classList.contains('live'),
            isLastRun: idx === runs.length - 1,
        });
        const nextMax = h ? `${h}px` : '';
        if (body.style.maxHeight !== nextMax)
            body.style.maxHeight = nextMax;
        if (nearBottom && sec.classList.contains('live'))
            body.scrollTop = body.scrollHeight;
    });
}
function filterEventsForRun(evs) {
    if (filter === 'all')
        return evs;
    return evs.filter(e => filter === 'tools' ? (e.kind === 'tool' || e.kind === 'diff' || e.kind === 'out')
        : filter === 'text' ? e.kind === 'text'
            : (e.kind === 'warn' || (e.kind === 'tool' && /failed/.test(e.result || ''))));
}
function bindRunEventToggles(body) {
    body.querySelectorAll('[data-ev]').forEach((row) => {
        if (row.getAttribute('data-static'))
            return;
        const k = row.getAttribute('data-ev');
        if (evOpen.has(k)) {
            row.classList.add('open');
            row.querySelectorAll('.ev-out, .ev-diff').forEach((x) => x.classList.add('show'));
        }
        row.onclick = () => {
            evOpen.has(k) ? evOpen.delete(k) : evOpen.add(k);
            row.classList.toggle('open');
            row.querySelectorAll('.ev-out, .ev-diff').forEach((x) => x.classList.toggle('show', evOpen.has(k)));
        };
    });
}
function loadMoreRunEvents(sec, key, body) {
    const tr = traces.get(key);
    if (!tr)
        return;
    const shown = filterEventsForRun(parsedEvents(tr));
    const cur = runLoaded.get(key) || RUN_LAZY_INITIAL;
    if (cur >= shown.length)
        return;
    const next = Math.min(shown.length, cur + RUN_LAZY_STEP);
    runLoaded.set(key, next);
    const prevHeight = body.scrollHeight;
    const prevTop = body.scrollTop;
    body.innerHTML = eventsHtml(key, shown, next >= shown.length ? 0 : next, tr.secs, !tr.closed);
    bindRunEventToggles(body);
    const lazyBtn = body.querySelector('.ev-lazy');
    if (lazyBtn)
        lazyBtn.onclick = () => loadMoreRunEvents(sec, key, body);
    const delta = body.scrollHeight - prevHeight;
    body.scrollTop = Math.max(0, prevTop + delta);
}
function bindRunLazy(sec, key, body) {
    const lazyBtn = body.querySelector('.ev-lazy');
    if (lazyBtn)
        lazyBtn.onclick = () => loadMoreRunEvents(sec, key, body);
    if (body.__lazyBound)
        return;
    body.__lazyBound = true;
    let loading = false;
    body.addEventListener('scroll', () => {
        if (loading || body.scrollTop > 72)
            return;
        if (!body.querySelector('.ev-lazy'))
            return;
        loading = true;
        requestAnimationFrame(() => {
            loadMoreRunEvents(sec, key, body);
            loading = false;
        });
    }, { passive: true });
}
function mountDispatchDuplex(rootEl) {
    if (!rootEl)
        return;
    const msgs = state.messages || [];
    const lps = state.live_progress || [];
    rootEl.querySelectorAll('.dispatch-card[data-dispatch-to]').forEach((card) => {
        const target = card.getAttribute('data-dispatch-to') || '';
        const host = card.closest('[data-msg-id]');
        const parentMsgId = Number(host ? host.getAttribute('data-msg-id') : 0);
        if (!parentMsgId || !target)
            return;
        const info = resolveDispatchDuplex(parentMsgId, target, msgs, lps);
        card.classList.remove('st-running', 'st-done', 'st-failed', 'st-queued');
        if (info.status !== 'dispatched')
            card.classList.add('st-' + info.status);
        const badgeEl = card.querySelector('[data-duplex-badge]');
        const footEl = card.querySelector('[data-duplex-foot]');
        if (!info.childId) {
            if (badgeEl)
                badgeEl.innerHTML = '';
            if (footEl)
                footEl.hidden = true;
            return;
        }
        const stLabel = info.status === 'running' ? '● running'
            : info.status === 'done' ? '✓ replied'
                : info.status === 'failed' ? '✗ failed'
                    : info.status === 'queued' ? '◔ queued' : '↗ sent';
        if (badgeEl) {
            badgeEl.innerHTML = `<span class="dispatch-pill ${esc(info.status)}">${stLabel}</span><span class="mono muted">#${info.childId}</span>`;
        }
        if (footEl) {
            const retLabel = info.status === 'running'
                ? `● @${esc(info.target)} executing #${info.childId}`
                : info.callbackId
                    ? `↩ replied #${info.reportId} · woke @${esc(info.callbackTo || 'caller')} (#${info.callbackId})`
                    : info.reportId
                        ? `↩ replied #${info.reportId}`
                        : `↗ queued #${info.childId}`;
            const jumpId = info.childId;
            footEl.innerHTML = `<span class="dd-ret">${retLabel}</span>`
                + (info.reportSummary ? `<span class="dd-sum" title="${esc(info.reportSummary)}">${esc(info.reportSummary)}</span>` : '')
                + `<button type="button" class="dd-jump" data-duplex-open="${jumpId}">Open #${jumpId} →</button>`;
            footEl.hidden = false;
            const btn = footEl.querySelector('[data-duplex-open]');
            if (btn)
                btn.onclick = (e) => {
                    e.preventDefault();
                    e.stopPropagation();
                    trackUx('dispatch_duplex_jump', { childId: jumpId, status: info.status });
                    focusTask(jumpId);
                };
        }
    });
}
function mountApprovalGates(rootEl) {
    if (!rootEl)
        return;
    const msgs = state.messages || [];
    const byId = new Map(msgs.map((m) => [m.id, m]));
    const agentNames = new Set((state.agents || []).map((a) => a.name));
    const lockApproveGate = (gate, act, isOk, label, note, replyId) => {
        gate.classList.add('is-locked');
        gate.querySelectorAll('button').forEach((b) => {
            b.disabled = true;
            b.classList.toggle('is-chosen', b.getAttribute('data-ap-act') === act);
        });
        const formEl = gate.querySelector('.ap-form');
        if (formEl)
            formEl.hidden = true;
        const statusEl = gate.querySelector('.ap-status');
        if (statusEl) {
            statusEl.hidden = false;
            const idTag = replyId ? ` · #${replyId}` : ' · 提交中…';
            const noteHtml = note ? `<span class="ap-note">${esc(note)}</span>` : '';
            const jumpHtml = replyId ? `<button type="button" class="ap-jump" data-ap-jump="${replyId}">查看记录 →</button>` : '';
            statusEl.innerHTML = `<span class="ap-pill ${isOk ? 'ok' : 'no'}">${esc(label)}${idTag}</span>${noteHtml}${jumpHtml}`;
            const jbtn = statusEl.querySelector('[data-ap-jump]');
            if (jbtn && replyId) {
                jbtn.disabled = false;
                jbtn.style.pointerEvents = 'auto';
                jbtn.onclick = (e) => { e.preventDefault(); e.stopPropagation(); focusTask(replyId); };
            }
        }
    };
    rootEl.querySelectorAll('[data-approve-gate]').forEach((gate) => {
        const host = gate.closest('[data-msg-id]');
        const msgId = Number(host ? host.getAttribute('data-msg-id') : 0);
        if (!msgId)
            return;
        const item = gate.getAttribute('data-approve-item') || 'approval';
        const lockKey = `${msgId}:${item}`;
        const explicitAgent = (gate.getAttribute('data-approve-agent') || '').replace(/^@/, '');
        const srcMsg = byId.get(msgId);
        const target = (explicitAgent && agentNames.has(explicitAgent))
            ? explicitAgent
            : (srcMsg && srcMsg.from && agentNames.has(srcMsg.from))
                ? srcMsg.from
                : 'opencode';
        // 1. Authoritative server resolution takes precedence (matches canonical
        // `[APPROVED #msgId · item]`, legacy `Approved (item)`, and direct lead replies).
        const resolved = msgs.find((m) => {
            if (m.from !== 'lead' || m.id <= msgId)
                return false;
            const b = String(m.body || '');
            const tagRe = new RegExp(`\\[(APPROVED|REJECTED)\\s+#${msgId}\\b`, 'i');
            if (tagRe.test(b))
                return b.includes(`· ${item}]`) || !b.includes('· ');
            if (Number(m.reply_to || 0) === msgId && /\b(?:Approved|Rejected)\b/i.test(b)) {
                return !item || b.includes(`(${item})`) || b.includes(`「${item}」`);
            }
            return false;
        });
        if (resolved) {
            const rb = String(resolved.body || '');
            const isOk = /\[APPROVED\b|\bApproved\b/i.test(rb);
            const noteM = /(?:约束条件|原因)：([^。\n]+)/.exec(rb);
            const note = noteM ? noteM[1].trim() : '';
            const act = !isOk ? 'reject' : (note ? 'constrain' : 'approve');
            const label = !isOk ? '✕ 已拒绝' : (note ? '⚙ 已附条件批准' : '✓ 已批准');
            lockApproveGate(gate, act, isOk, label, note, resolved.id);
            return;
        }
        // 2. Local optimistic lock prevents double-click while in-flight or across fast reloads.
        const localLock = apLocks[lockKey];
        if (localLock && Date.now() - localLock.ts < 24 * 3600 * 1000) {
            lockApproveGate(gate, localLock.act, localLock.mode === 'approve', localLock.label, localLock.note, localLock.replyId);
            return;
        }
        if (gate.dataset.apWired === '1')
            return;
        gate.dataset.apWired = '1';
        const formEl = gate.querySelector('.ap-form');
        const inputEl = gate.querySelector('.ap-input');
        const submitBtn = gate.querySelector('[data-ap-submit]');
        const cancelBtn = gate.querySelector('[data-ap-cancel]');
        let pendingMode = 'approve';
        const dispatchDecision = async (mode, act, note) => {
            if (gate.classList.contains('is-locked'))
                return;
            const trimmed = note.trim();
            const label = mode === 'reject' ? '✕ 已拒绝' : (trimmed ? '⚙ 已附条件批准' : '✓ 已批准');
            apLocks[lockKey] = { mode, act, label, note: trimmed, ts: Date.now() };
            store.set('apLocks', apLocks);
            lockApproveGate(gate, act, mode === 'approve', label, trimmed);
            lastQueueKey = '';
            renderQueueRail(refreshUnread(collectThreads()));
            const body = mode === 'approve'
                ? `@${target} [APPROVED #${msgId} · ${item}] 操作员已批准「${item}」${trimmed ? `，约束条件：${trimmed}` : ''}。请严格注意端口隔离、临时目录与生产保护，按批准范围继续执行后续步骤。`
                : `@${target} [REJECTED #${msgId} · ${item}] 操作员暂不批准「${item}」${trimmed ? `，原因：${trimmed}` : ''}。保持阻塞状态，勿执行受限操作。`;
            try {
                const res = await api('/messages', {
                    method: 'POST',
                    body: JSON.stringify({
                        from: 'lead',
                        to: ['@' + target],
                        kind: mode === 'approve' ? 'task' : 'msg',
                        body,
                        reply_to: msgId,
                    }),
                });
                if (res && res.id) {
                    apLocks[lockKey].replyId = Number(res.id);
                    store.set('apLocks', apLocks);
                    lockApproveGate(gate, act, mode === 'approve', label, trimmed, Number(res.id));
                }
                trackUx(mode === 'approve' ? 'approval_gate_approve' : 'approval_gate_reject', { msgId, item, target });
                toast(mode === 'approve' ? `已批准并派发给 @${target}` : `已拒绝并通知 @${target}`);
                lastStructKey = '';
                await load();
            }
            catch (err) {
                delete apLocks[lockKey];
                store.set('apLocks', apLocks);
                gate.classList.remove('is-locked');
                gate.querySelectorAll('button').forEach((b) => { b.disabled = false; b.classList.remove('is-chosen'); });
                const st = gate.querySelector('.ap-status');
                if (st)
                    st.hidden = true;
                toast(`提交失败: ${err?.message || err}`);
            }
        };
        gate.querySelectorAll('[data-ap-act]').forEach((btn) => {
            btn.onclick = (e) => {
                e.preventDefault();
                e.stopPropagation();
                const act = btn.getAttribute('data-ap-act') || 'approve';
                if (act === 'approve') {
                    dispatchDecision('approve', 'approve', '');
                }
                else if (act === 'constrain' || act === 'reject') {
                    pendingMode = act === 'reject' ? 'reject' : 'approve';
                    btn.blur();
                    if (formEl)
                        formEl.hidden = false;
                    if (submitBtn)
                        submitBtn.textContent = pendingMode === 'reject' ? '确认拒绝' : '批准并发送';
                    if (inputEl) {
                        inputEl.placeholder = pendingMode === 'reject'
                            ? '输入拒绝原因或替代方案（点击确认拒绝或 Ctrl/Cmd+Enter 发送）…'
                            : '输入约束条件（点击批准并发送或 Ctrl/Cmd+Enter 发送）…';
                        requestAnimationFrame(() => inputEl.focus());
                    }
                }
            };
        });
        if (cancelBtn) {
            cancelBtn.onclick = (e) => {
                e.preventDefault();
                e.stopPropagation();
                if (formEl)
                    formEl.hidden = true;
            };
        }
        if (submitBtn) {
            submitBtn.onclick = (e) => {
                e.preventDefault();
                e.stopPropagation();
                dispatchDecision(pendingMode, pendingMode === 'reject' ? 'reject' : 'constrain', inputEl ? inputEl.value : '');
            };
        }
        if (inputEl) {
            // Isolate keyboard input inside conditional-approval box: Space and IME
            // composition must never bubble or trigger accidental submission; only
            // explicit button click or Ctrl/Cmd+Enter submits.
            inputEl.onkeyup = (e) => { e.stopPropagation(); };
            inputEl.onkeypress = (e) => { e.stopPropagation(); };
            inputEl.onkeydown = (e) => {
                e.stopPropagation();
                if (e.isComposing || e.keyCode === 229)
                    return;
                if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
                    e.preventDefault();
                    dispatchDecision(pendingMode, pendingMode === 'reject' ? 'reject' : 'constrain', inputEl.value);
                }
                else if (e.key === 'Escape') {
                    e.preventDefault();
                    if (formEl)
                        formEl.hidden = true;
                }
            };
        }
    });
    // Hydrate and lock relay-ask / relay-decision cards too.
    rootEl.querySelectorAll('.ask-card').forEach((card) => {
        const host = card.closest('[data-msg-id]');
        const msgId = Number(host ? host.getAttribute('data-msg-id') : 0);
        if (!msgId)
            return;
        const key = String(msgId);
        const srcMsg = byId.get(msgId);
        const target = (srcMsg && srcMsg.from && agentNames.has(srcMsg.from)) ? srcMsg.from : 'opencode';
        const lockAskCard = (choice, replyId) => {
            card.classList.add('is-locked');
            card.querySelectorAll('.ask-opt').forEach((b) => {
                b.disabled = true;
                const v = b.getAttribute('data-ask-reply') || '';
                const match = v === choice || (choice && choice.includes(v));
                b.classList.toggle('is-chosen', !!match);
            });
            let st = card.querySelector('.ask-status');
            if (!st) {
                st = document.createElement('div');
                st.className = 'ask-status';
                card.appendChild(st);
            }
            const idTag = replyId ? ` · #${replyId}` : ' · 提交中…';
            const jumpHtml = replyId ? `<button type="button" class="ap-jump" data-ask-jump="${replyId}">查看记录 →</button>` : '';
            st.innerHTML = `<span class="ap-pill ok">✓ 已选择：${esc(clip(choice, 80))}${idTag}</span>${jumpHtml}`;
            const jbtn = st.querySelector('[data-ask-jump]');
            if (jbtn && replyId) {
                jbtn.onclick = (e) => { e.preventDefault(); e.stopPropagation(); focusTask(replyId); };
            }
        };
        const resolved = msgs.find((m) => m.from === 'lead' && m.id > msgId && (m.reply_to === msgId || String(m.body || '').includes(`[DECISION #${msgId}]`)));
        if (resolved) {
            const rb = String(resolved.body || '').replace(/^@\S+\s*/, '').replace(/^\[DECISION\s+#\d+\]\s*/, '').trim();
            lockAskCard(rb || '已回复', resolved.id);
            return;
        }
        const localAsk = askLocks[key];
        if (localAsk && Date.now() - localAsk.ts < 24 * 3600 * 1000) {
            lockAskCard(localAsk.choice, localAsk.replyId);
            return;
        }
        card.querySelectorAll('[data-ask-reply]').forEach((b) => {
            if (b.dataset.askWired === '1')
                return;
            b.dataset.askWired = '1';
            b.onclick = async (e) => {
                e.preventDefault();
                e.stopPropagation();
                if (card.classList.contains('is-locked'))
                    return;
                const choice = b.getAttribute('data-ask-reply') || '';
                askLocks[key] = { choice, ts: Date.now() };
                store.set('askLocks', askLocks);
                lockAskCard(choice);
                try {
                    const res = await api('/messages', {
                        method: 'POST',
                        body: JSON.stringify({
                            from: 'lead',
                            to: ['@' + target],
                            kind: 'task',
                            body: `@${target} [DECISION #${msgId}] ${choice}`,
                            reply_to: msgId,
                        }),
                    });
                    if (res && res.id) {
                        askLocks[key].replyId = Number(res.id);
                        store.set('askLocks', askLocks);
                        lockAskCard(choice, Number(res.id));
                    }
                    trackUx('ask_card_choose', { msgId, target });
                    toast(`已选择「${clip(choice, 40)}」并发送给 @${target}`);
                    lastStructKey = '';
                    await load();
                }
                catch (err) {
                    delete askLocks[key];
                    store.set('askLocks', askLocks);
                    card.classList.remove('is-locked');
                    card.querySelectorAll('.ask-opt').forEach((btn) => { btn.disabled = false; btn.classList.remove('is-chosen'); });
                    const st = card.querySelector('.ask-status');
                    if (st)
                        st.remove();
                    toast(`提交失败: ${err?.message || err}`);
                }
            };
        });
    });
}
/* ---------- lazy execution output ---------- */
function timelineOccluded() {
    return document.body.classList.contains('doc-open')
        || !!document.getElementById('docOverlay')
        || !!document.getElementById('diffOverlay');
}
function timelineSuspended() {
    return document.hidden || timelineOccluded();
}
function runPanelVisible(sec) {
    const feed = $('feedScroll');
    if (!feed)
        return false;
    const r = sec.getBoundingClientRect();
    const f = feed.getBoundingClientRect();
    return shouldRenderRunOutput({
        hidden: document.hidden,
        occluded: timelineOccluded(),
        panelTop: r.top,
        panelBottom: r.bottom,
        feedTop: f.top,
        feedBottom: f.bottom,
    });
}
function runBodyFallbackHtml(events) {
    return `<div class="ev ev-meta"><div class="ev-row"><span>${events.length ? `no ${filter === 'warn' ? 'warnings' : filter} events` : 'waiting for the first event…'}</span></div></div>`;
}
function paintRunBody(sec, key, tr, live, stick) {
    const body = sec.querySelector('.run-body');
    if (!body)
        return;
    const evs = parsedEvents(tr);
    const shown = filterEventsForRun(evs);
    const expanded = runOpen.has(key) || sec.classList.contains('open');
    const cap = (expanded || filter === 'text' || filter === 'warn') ? 0 : (runLoaded.get(key) || RUN_LAZY_INITIAL);
    const prevScroll = body.scrollTop;
    body.innerHTML = eventsHtml(key, shown, cap, Number(tr.secs) || 0, live) || runBodyFallbackHtml(evs);
    bindRunEventToggles(body);
    bindRunLazy(sec, key, body);
    body.scrollTop = stick ? body.scrollHeight : Math.min(prevScroll, body.scrollHeight);
    sec.setAttribute('data-run-hydrated', '1');
}
function syncRunChrome(sec, key, tr, live) {
    const evs = parsedEvents(tr);
    const lastTool = [...evs].reverse().find(e => e.kind === 'tool');
    const phase = phaseOf(tr.status || '') === 'working' && lastTool ? lastTool.name : phaseOf(tr.status || '');
    const phaseEl = sec.querySelector('.phase');
    if (phaseEl)
        phaseEl.textContent = phase;
    const chips = sec.querySelectorAll('.chip');
    if (chips[0] && tr.secs)
        chips[0].textContent = tr.secs + 's';
    const toolCount = evs.filter(e => e.kind === 'tool').length;
    if (chips[1])
        chips[1].textContent = `${toolCount} ${toolCount === 1 ? 'tool' : 'tools'}`;
    const laneChip = traceLaneChip(evs, { secs: tr.secs, live });
    const parEl = sec.querySelector('.run-head .chip.par');
    if (parEl) {
        if (parEl.textContent !== laneChip)
            parEl.textContent = laneChip;
    }
    else if (laneChip) {
        const chipsWrap = sec.querySelector('.run-head .chips');
        if (chipsWrap) {
            const span = document.createElement('span');
            span.className = 'chip par';
            span.title = 'Parallel tool spans occupy separate gantt lanes';
            span.textContent = laneChip;
            chipsWrap.appendChild(span);
        }
    }
    const foot = sec.querySelector('.run-foot');
    if (foot) {
        const next = runFootHtml(evs, Number(tr.secs) || 0, live);
        if (foot.outerHTML !== next)
            foot.outerHTML = next;
    }
}
function syncVisibleRunPanels(preserveAnchor = false) {
    if (timelineSuspended())
        return;
    const secs = [...document.querySelectorAll('#timeline section.run[data-run]')];
    const toClear = [];
    const toHydrate = [];
    for (const sec of secs) {
        const key = sec.getAttribute('data-run') || '';
        if (!key || !sec.querySelector('.run-body'))
            continue;
        const visible = runPanelVisible(sec);
        const hydrated = sec.getAttribute('data-run-hydrated') === '1';
        if (hydrated && !visible)
            toClear.push(sec);
        else if (visible && (!hydrated || deferredRuns.has(key)))
            toHydrate.push(sec);
    }
    if (!toClear.length && !toHydrate.length)
        return;
    const apply = () => {
        for (const sec of toClear) {
            const body = sec.querySelector('.run-body');
            if (body)
                body.innerHTML = '';
            sec.removeAttribute('data-run-hydrated');
            const key = sec.getAttribute('data-run') || '';
            if (key)
                deferredRuns.add(key);
        }
        for (const sec of toHydrate) {
            const key = sec.getAttribute('data-run') || '';
            const tr = traces.get(key);
            if (!tr)
                continue;
            const live = sec.classList.contains('live');
            syncRunChrome(sec, key, tr, live);
            paintRunBody(sec, key, tr, live, true);
            deferredRuns.delete(key);
        }
        fitRunBodies();
    };
    if (preserveAnchor)
        withAnchor(apply);
    else
        apply();
}
function observeRunPanels() {
    if (runObserver) {
        runObserver.disconnect();
        runObserver = null;
    }
    const host = $('feedScroll');
    const secs = [...document.querySelectorAll('#timeline section.run[data-run]')];
    if (typeof IntersectionObserver !== 'undefined' && host) {
        runObserver = new IntersectionObserver((entries) => {
            if (entries.length)
                syncVisibleRunPanels(true);
        }, { root: host, rootMargin: '240px 0px' });
        secs.forEach(sec => runObserver.observe(sec));
    }
    syncVisibleRunPanels(false);
}
function flushTimelineAfterUnhide() {
    if (timelineSuspended() || !authenticated)
        return;
    if (!occludedPending) {
        syncVisibleRunPanels(true);
        return;
    }
    occludedPending = false;
    renderRooms();
    updateHint();
    renderAgents();
    renderTimeline(false);
    syncVisibleRunPanels(true);
}
/* live-only patch: update run bodies without rebuilding the feed */
function patchRuns(list) {
    if (timelineSuspended()) {
        occludedPending = true;
        return;
    }
    let needFullRender = false;
    list.forEach(th => {
        if (!th.progressByTarget)
            return;
        th.progressByTarget.forEach((agentMap, targetId) => {
            agentMap.forEach((_pm, agent) => {
                const key = targetId + ':' + agent;
                const tr = traces.get(key);
                if (!tr)
                    return;
                const evs = parsedEvents(tr);
                const sec = document.querySelector(`[data-run="${CSS.escape(key)}"]`);
                const body = sec ? sec.querySelector('.run-body') : null;
                if (!sec || !body) {
                    if (evs.length > 0)
                        needFullRender = true;
                    return;
                }
                if (!runPanelVisible(sec)) {
                    deferredRuns.add(key);
                    return;
                }
                const nearBottom = body.scrollHeight - body.scrollTop - body.clientHeight < 30;
                const sig = tr.lines.length + '|' + (tr.lines[tr.lines.length - 1] || '') + '|' + (tr.secs || '') + '|' + filter;
                const hydrated = sec.getAttribute('data-run-hydrated') === '1';
                if (tr.renderKey === sig && hydrated && !deferredRuns.has(key))
                    return;
                tr.renderKey = sig;
                syncRunChrome(sec, key, tr, true);
                if (!evs.length)
                    return;
                const rebuild = !hydrated || deferredRuns.has(key) || !body.querySelector('[data-ev]') || filter === 'all';
                if (rebuild) {
                    paintRunBody(sec, key, tr, true, nearBottom || follow);
                    deferredRuns.delete(key);
                }
                if (nearBottom || follow)
                    body.scrollTop = body.scrollHeight;
            });
        });
    });
    if (needFullRender) {
        lastStructKey = '';
        renderTimeline(true);
        return;
    }
    patchDepGraphs();
    mountDispatchDuplex($('timeline'));
    mountApprovalGates($('timeline'));
    fitRunBodies();
}
function updateJump() {
    const sc = $('feedScroll');
    const far = sc.scrollHeight - sc.scrollTop - sc.clientHeight > 220;
    $('jumpBtn').classList.toggle('show', far && !follow);
}
$('feedScroll').addEventListener('scroll', () => {
    const sc = $('feedScroll');
    follow = sc.scrollHeight - sc.scrollTop - sc.clientHeight < 60;
    store.set('follow', follow);
    scrolling = true;
    sampleFrames();
    clearTimeout(scrollTimer);
    scrollTimer = setTimeout(() => {
        scrolling = false;
        frameSampling = false;
        perf.lastScrollP50 = perf.p(perf.frames, 0.5);
        perf.lastScrollP95 = perf.p(perf.frames, 0.95);
        if (pendingRender) {
            pendingRender = false;
            renderTimeline(false);
        }
    }, 160);
    updateJump();
}, { passive: true });
$('jumpBtn').onclick = () => {
    follow = true;
    stickBottom = true;
    const sc = $('feedScroll');
    sc.scrollTop = sc.scrollHeight;
    updateJump();
};
/* ---------- agents / metrics ---------- */
function agentCard(a) {
    const jobs = runningByAgent.get(a.name) || [];
    const slots = Math.max(1, a.slots || 1);
    const busy = Math.min(jobs.length, slots);
    const pips = Array.from({ length: slots }, (_, i) => `<span class="slot-pip ${i < busy ? 'on' : ''}" title="slot ${i + 1}: ${i < busy ? 'busy' : 'free'}"></span>`).join('');
    return `
      <div class="card">
        <div class="entry-head">
          <span class="who"><span class="sigil" style="background:${hue(a.name)}">${esc(initials(a.name))}</span>${esc(a.name)}</span>
          <span class="dot ${a.closed ? 'closed' : (busy || a.pending ? 'busy' : (a.online ? 'on' : ''))}"></span>
          <div class="spacer"></div>
          <span class="slot-bar" aria-label="${busy} of ${slots} slots busy">${pips}<span class="id">${busy}/${slots}</span></span>
          <span class="id">${a.closed ? 'closed' : (a.online ? 'online' : 'offline')}</span>
        </div>
        <div class="muted mono" style="font-size:11px">${esc(a.harness || 'agent')}</div>
        ${!jobs.length
        ? `<div class="agent-status">${a.online ? 'idle' : 'no heartbeat'}</div>`
        : jobs.slice(0, slots).map(j => `<div class="agent-status busy">#${esc(j.taskId)} · ${esc(phaseOf(j.status))} ·
               <button type="button" data-focus="${esc(j.taskId)}">open</button> ·
               <button type="button" class="stop-inline" data-slot-stop="${esc(j.stopId)}" data-slot-agent="${esc(a.name)}">stop</button></div>`).join('')}
        <div class="pills">
          ${slots > 1 ? `<span class="pill ${busy ? 'warn' : ''}">${busy}/${slots} slots</span>` : ''}
          ${(a.caps || []).map(c => `<span class="pill cap">${esc(c)}</span>`).join('')}
          ${(a.groups || []).map(g => `<span class="pill">#${esc(g)}</span>`).join('')}
          ${a.pending ? `<span class="pill warn">queued ${esc(a.pending)}</span>` : ''}
        </div>
        <div class="row">
          <button type="button" class="ghost sm" data-at-agent="${esc(a.name)}">@Mention</button>
          <button type="button" class="ghost sm" data-dm="@${esc(a.name)}" title="Filter timeline to @${esc(a.name)} and send directly to them">Filter</button>
          ${a.closed ? '' : `<button type="button" class="danger sm" data-close="${esc(a.name)}">Close</button>`}
        </div>
      </div>`;
}
function otherAgent(a) {
    return `<div class="card other">
        <div class="entry-head">
          <span class="who"><span class="sigil" style="background:${hue(a.name)}">${esc(initials(a.name))}</span>${esc(a.name)}</span>
          <span class="dot ${a.closed ? 'closed' : (a.pending ? 'busy' : (a.online ? 'on' : ''))}"></span>
          <div class="spacer"></div>
          <span class="id">${a.closed ? 'closed' : (a.online ? 'online' : 'offline')}</span>
        </div>
        <div class="row">
          <button type="button" class="ghost sm" data-at-agent="${esc(a.name)}">@Mention</button>
          <button type="button" class="ghost sm" data-dm="@${esc(a.name)}" title="Filter timeline to @${esc(a.name)} and send directly to them">Filter</button>
        </div>
      </div>`;
}
function renderAgents() {
    const { group, members, others } = channelScope();
    const key = JSON.stringify([
        activeRoom,
        group ? group.name : '',
        members.map((a) => [a.name, a.harness, a.online, a.pending, a.closed, a.slots, a.caps, a.groups]),
        others.map((a) => [a.name, a.online, a.pending, a.closed]),
        [...runningByAgent.entries()].map(([ag, jobs]) => [ag, jobs.map(j => [j.taskId, j.stopId, j.status])]),
    ]);
    if (key === lastAgentsRenderKey)
        return;
    lastAgentsRenderKey = key;
    const note = group
        ? `<div class="scope-note">${esc(members.length)} in #${esc(group.name)}</div>` : '';
    const otherBlock = others.length ? `
      <details class="others">
        <summary>Other agents (${esc(others.length)})${group ? ' · not in #' + esc(group.name) : ''}</summary>
        ${others.map(otherAgent).join('')}
      </details>` : '';
    const body = members.length ? members.map(agentCard).join('') + otherBlock : otherBlock;
    $('panelAgents').innerHTML = (note + body) || '<div class="card muted" style="text-align:center">No agents connected.</div>';
    $('panelAgents').querySelectorAll('[data-focus]').forEach(b => b.onclick = () => focusTask(Number(b.getAttribute('data-focus'))));
    $('panelAgents').querySelectorAll('[data-slot-stop]').forEach(b => b.onclick = () => stopTask(b.getAttribute('data-slot-agent'), Number(b.getAttribute('data-slot-stop'))));
    $('panelAgents').querySelectorAll('[data-at-agent]').forEach(b => b.onclick = () => insertMention(b.getAttribute('data-at-agent')));
    $('panelAgents').querySelectorAll('[data-dm]').forEach(b => b.onclick = () => selectRoom(b.getAttribute('data-dm')));
    $('panelAgents').querySelectorAll('[data-close]').forEach(b => b.onclick = async () => {
        const name = b.getAttribute('data-close');
        if (!confirm(`Close agent "${name}"?`))
            return;
        b.disabled = true;
        try {
            await api('/agents/' + encodeURIComponent(name) + '/close', { method: 'POST', body: '{}' });
            toast(`Closed ${name}`);
            load();
        }
        catch (e) {
            toast(e.message);
            b.disabled = false;
        }
    });
}
/* ---------- telemetry snapshot (console / analysis hook) ---------- */
const metricsSnapshot = () => ({
    ux: uxTelemetry.summary(),
    client: { ...metrics, rtts: [...metrics.rtts].slice(-20) },
    render: { p50: perf.p(perf.renderMs, 0.5), p95: perf.p(perf.renderMs, 0.95), samples: perf.renderMs.slice(-20) },
    scroll: { p50: perf.lastScrollP50, p95: perf.lastScrollP95, frames: perf.frames.slice(-30) },
    longTasks: perf.longTasks.slice(-10),
    stateBytes: JSON.stringify(state || {}).length,
    domNodes: perf.nodes,
    viewport: [window.innerWidth, window.innerHeight],
    ua: navigator.userAgent,
});
/* ---------- sheets ---------- */
$('openGroupBtn').onclick = () => {
    $('g-name').value = '';
    $('g-extra').value = '';
    $('g-err').textContent = '';
    $('g-picks').innerHTML = (state.agents || []).filter(a => !a.closed).map(a => `<label class="pill" style="cursor:pointer"><input type="checkbox" value="${esc(a.name)}" style="width:auto;margin-right:4px">${esc(a.name)}</label>`).join('');
    $('groupSheet').classList.add('show');
    setTimeout(() => $('g-name').focus(), 40);
};
$('closeGroup').onclick = () => $('groupSheet').classList.remove('show');
$('groupSheet').addEventListener('click', e => { if (e.target === $('groupSheet'))
    $('groupSheet').classList.remove('show'); });
$('saveGroupBtn').onclick = async () => {
    const name = $('g-name').value.trim().replace(/^#/, '');
    if (!name) {
        $('g-err').textContent = 'Name required.';
        return;
    }
    const members = [...new Set([...[...$('g-picks').querySelectorAll('input:checked')].map(i => i.value), ...$('g-extra').value.split(/[\s,]+/).filter(Boolean)])];
    $('saveGroupBtn').disabled = true;
    try {
        await api('/groups', { method: 'POST', body: JSON.stringify({ name, members }) });
        $('groupSheet').classList.remove('show');
        toast(`#${name} created`);
        await load();
        selectRoom('#' + name);
    }
    catch (e) {
        $('g-err').textContent = e.message;
    }
    finally {
        $('saveGroupBtn').disabled = false;
    }
};
function syncMoreSheet() {
    if ($('moreView'))
        $('moreView').textContent = view === 'feed' ? 'Switch to Board view' : view === 'board' ? 'Switch to DAG view' : 'Switch to Feed view';
    if ($('moreProbes'))
        $('moreProbes').textContent = `Probes: ${showProbes ? 'Visible' : 'Hidden'}`;
    if ($('moreAlerts'))
        $('moreAlerts').textContent = `Desktop alerts: ${alertsOn ? 'On' : 'Off'}`;
}
if ($('searchBtnSm'))
    $('searchBtnSm').onclick = openPalette;
$('moreBtn').onclick = () => { syncMoreSheet(); $('moreSheet').classList.add('show'); };
$('closeMore').onclick = () => $('moreSheet').classList.remove('show');
$('moreSheet').addEventListener('click', e => { if (e.target === $('moreSheet'))
    $('moreSheet').classList.remove('show'); });
if ($('moreSearch'))
    $('moreSearch').onclick = () => { $('moreSheet').classList.remove('show'); openPalette(); };
if ($('moreView'))
    $('moreView').onclick = () => { $('moreSheet').classList.remove('show'); setMobileTab('chat'); setView(view === 'feed' ? 'board' : view === 'board' ? 'dag' : 'feed'); };
$('moreChannel').onclick = () => { $('moreSheet').classList.remove('show'); $('openGroupBtn').click(); };
$('moreSignOut').onclick = () => { $('moreSheet').classList.remove('show'); $('logout').click(); };
$('moreProbes').onclick = () => { $('moreSheet').classList.remove('show'); $('probeToggle').click(); };
$('moreAlerts').onclick = () => { $('moreSheet').classList.remove('show'); $('alertsToggle').click(); };
/* ---------- command palette: find anything, jump there ---------- */
function paletteRows(q) {
    const query = q.trim().toLowerCase();
    const rows = [];
    const threads = collectThreads();
    for (let i = threads.length - 1; i >= 0 && rows.length < 24; i--) {
        const th = threads[i];
        const texts = [th.root.body, ...th.replies.map(r => r.body)].map(t => String(t || ''));
        const idMatch = query && ('#' + th.root.id) === query;
        const bodyMatch = query && texts.some(t => t.toLowerCase().includes(query));
        if (query && !idMatch && !bodyMatch)
            continue;
        const last = th.replies[th.replies.length - 1];
        const agent = [...th.progress.keys()][0] || (last ? last.from : '') || th.root.from || '';
        let snip = oneLine(th.root.body, 240);
        if (bodyMatch) {
            const hit = texts.find(t => t.toLowerCase().includes(query));
            const at = hit.toLowerCase().indexOf(query);
            snip = oneLine(hit.slice(Math.max(0, at - 40), at + 220), 260);
        }
        const status = statusOf(th);
        rows.push({ kind: 'task', label: `#${th.root.id} · ${snip}`, sub: `${agent ? '@' + agent + ' · ' : ''}${status}`,
            run: () => { selectRoom('all'); focusTask(th.root.id); } });
    }
    (state.groups || []).forEach(g => {
        const label = '#' + g.name;
        if (query && !label.toLowerCase().includes(query) && !(g.members || []).join(' ').toLowerCase().includes(query))
            return;
        rows.push({ kind: 'channel', label, sub: `${(g.members || []).length} agents`,
            run: () => { closeFocus(); selectRoom(label); } });
    });
    (state.agents || []).filter(a => !a.closed).forEach(a => {
        const label = '@' + a.name;
        if (query && !label.toLowerCase().includes(query) && !String(a.harness || '').toLowerCase().includes(query))
            return;
        rows.push({ kind: 'agent', label, sub: `${a.online ? 'online' : 'offline'} · ${a.harness || 'agent'}`,
            run: () => { closeFocus(); selectRoom(label); } });
    });
    const cmds = [
        { label: showProbes ? 'Hide probes' : 'Show probes', run: () => $('probeToggle').click() },
        { label: follow ? 'Pause following' : 'Follow live signal', run: () => { follow = !follow; if (follow) {
                const sc = $('feedScroll');
                sc.scrollTop = sc.scrollHeight;
            } updateJump(); toast(follow ? 'Following live signal' : 'Paused'); } },
        { label: 'Mark all read', run: () => { markAllRead(); toast('All tasks marked read'); } },
        { label: 'New channel', run: () => $('openGroupBtn').click() },
    ];
    cmds.forEach(c => {
        if (query && !c.label.toLowerCase().includes(query))
            return;
        rows.push({ kind: 'cmd', label: c.label, sub: '', run: c.run });
    });
    return rows;
}
function renderPalette(q) {
    paletteItems = paletteRows(q);
    if (paletteSel >= paletteItems.length)
        paletteSel = 0;
    const list = $('paletteList');
    if (!paletteItems.length) {
        list.innerHTML = '<div class="palette-empty">Nothing matches.</div>';
        return;
    }
    list.innerHTML = paletteItems.map((it, i) => `<div class="palette-row ${i === paletteSel ? 'sel' : ''}" data-pi="${i}" role="option">
         <span class="pkind">${esc(it.kind)}</span>
         <span class="plabel">${esc(it.label)}</span>
         <span class="psub">${esc(it.sub || '')}</span>
       </div>`).join('');
    list.querySelectorAll('.palette-row').forEach(row => {
        row.onclick = () => { paletteSel = Number(row.getAttribute('data-pi')); runPalette(); };
    });
    const sel = list.querySelector('.palette-row.sel');
    if (sel)
        sel.scrollIntoView({ block: 'nearest' });
}
function openPalette() {
    $('palette').classList.add('show');
    const input = $('paletteInput');
    input.value = '';
    paletteSel = 0;
    renderPalette('');
    setTimeout(() => input.focus(), 0);
}
function closePalette() { $('palette').classList.remove('show'); }
function runPalette() {
    const item = paletteItems[paletteSel];
    if (!item)
        return;
    closePalette();
    item.run();
}
document.addEventListener('click', async (e) => {
    const target = e.target;
    const chip = target && target.closest ? target.closest('code.path, code.md-directive-chip, [data-copy-text]') : null;
    if (!chip)
        return;
    const text = chip.getAttribute('data-copy-path') || chip.getAttribute('data-copy-text') || chip.textContent;
    try {
        await navigator.clipboard.writeText(text);
        toast((chip.classList.contains('md-directive-chip') ? 'Copied directive: ' : 'Path copied: ') + text);
    }
    catch (err) {
        toast('Copy failed');
    }
});
$('paletteBtn').onclick = openPalette;
$('palette').addEventListener('click', e => { if (e.target === $('palette'))
    closePalette(); });
$('paletteInput').addEventListener('input', e => { paletteSel = 0; renderPalette(e.target.value); });
$('paletteInput').addEventListener('keydown', e => {
    if (e.key === 'ArrowDown') {
        e.preventDefault();
        paletteSel = Math.min(paletteItems.length - 1, paletteSel + 1);
        renderPalette(e.target.value);
    }
    else if (e.key === 'ArrowUp') {
        e.preventDefault();
        paletteSel = Math.max(0, paletteSel - 1);
        renderPalette(e.target.value);
    }
    else if (e.key === 'Enter') {
        e.preventDefault();
        runPalette();
    }
    else if (e.key === 'Escape') {
        e.preventDefault();
        closePalette();
    }
});
function paintAlerts() {
    const btn = $('alertsToggle');
    if (!btn)
        return;
    const granted = typeof Notification !== 'undefined' && Notification.permission === 'granted';
    btn.classList.toggle('off', !(alertsOn && granted));
    btn.title = alertsOn && granted ? 'Desktop alerts on' : 'Desktop alerts off';
}
$('alertsToggle').onclick = async () => {
    if (typeof Notification === 'undefined') {
        toast('This browser has no notifications');
        return;
    }
    if (!alertsOn || Notification.permission !== 'granted') {
        let perm = Notification.permission;
        if (perm !== 'granted') {
            try {
                perm = await Notification.requestPermission();
            }
            catch (e) {
                perm = 'denied';
            }
        }
        alertsOn = perm === 'granted';
        if (!alertsOn)
            toast('Notifications are blocked in the browser');
    }
    else {
        alertsOn = false;
    }
    store.set('alerts', alertsOn);
    paintAlerts();
    toast(alertsOn ? 'Desktop alerts on' : 'Desktop alerts off');
};
paintAlerts();
$('unreadPill').onclick = () => {
    const best = newestUnreadEntry();
    if (!best)
        return;
    markTaskRead(best.rootId);
    openTask(best.targetJobId || best.rootId);
};
if ($('navPrevBtn'))
    $('navPrevBtn').onclick = () => navBack();
if ($('navNextBtn'))
    $('navNextBtn').onclick = () => navForwardOrUnread();
syncNavButtons();
/* ---------- keyboard ---------- */
document.addEventListener('keydown', e => {
    if ((e.metaKey || e.ctrlKey) && (e.key === 'k' || e.key === 'K')) {
        e.preventDefault();
        openPalette();
        return;
    }
    if (e.altKey && e.key === '[') {
        e.preventDefault();
        navBack();
        return;
    }
    if (e.altKey && e.key === ']') {
        e.preventDefault();
        navForwardOrUnread();
        return;
    }
    if (e.target.matches('input, textarea, select'))
        return;
    if (e.key === 'e') {
        const keys = [...document.querySelectorAll('[data-run]')].map(x => x.getAttribute('data-run'));
        const allOpen = keys.every(k => runOpen.has(k));
        keys.forEach(k => allOpen ? runOpen.delete(k) : runOpen.add(k));
        lastStructKey = '';
        renderTimeline(false);
    }
    if (e.key === 'f') {
        follow = !follow;
        if (follow) {
            const sc = $('feedScroll');
            sc.scrollTop = sc.scrollHeight;
        }
        updateJump();
        toast(follow ? 'Following live signal' : 'Paused');
    }
    if (e.key === 'j' || e.key === 'k') {
        if (!queueIds.length)
            return;
        e.preventDefault();
        const idx = focusRoot ? queueIds.indexOf(focusRoot) : -1;
        const next = e.key === 'j'
            ? (idx < 0 ? 0 : Math.min(queueIds.length - 1, idx + 1))
            : (idx <= 0 ? 0 : idx - 1);
        if (view === 'board' || view === 'dag')
            setView('feed');
        focusTask(queueIds[next]);
    }
    if (e.key === 'r' || e.key === '/') {
        e.preventDefault();
        expandComposer(true);
    }
    if (e.key === 'Escape') {
        if ($('palette').classList.contains('show')) {
            closePalette();
            return;
        }
        if (focusId) {
            closeFocus();
            return;
        }
        hideMention();
        $('groupSheet').classList.remove('show');
        $('moreSheet').classList.remove('show');
        $('focusMoreSheet')?.classList.remove('show');
    }
});
/* ---------- loop ---------- */
/* The header count follows the channel scope and the current room, so it is
 * refreshed both when state arrives and when the room changes. */
function updateClusterText() {
    const c = state.cluster || {};
    const scope = channelScope();
    const online = scope.members.filter((a) => a.online && !a.closed).length;
    const scopeLabel = scope.group ? `in #${esc(scope.group.name)}` : 'online';
    $('clusterTxt').innerHTML = `<b>${online}</b>/${esc(scope.members.length)}<span class="hide-sm"> ${scopeLabel} · ${esc(c.role || '–')}</span>`;
}
const serverWindowIds = new Set();
function renderState(s) {
    const rawServerMsgs = Array.isArray(s && s.messages) ? s.messages : [];
    const isDelta = !!(s && s.delta);
    if (!isDelta) {
        serverWindowIds.clear();
        for (const m of rawServerMsgs)
            if (m && m.id)
                serverWindowIds.add(Number(m.id));
    }
    else {
        for (const m of rawServerMsgs)
            if (m && m.id)
                serverWindowIds.add(Number(m.id));
        if (serverWindowIds.size > 300) {
            const trimmed = [...serverWindowIds].sort((a, b) => a - b).slice(-300);
            serverWindowIds.clear();
            for (const id of trimmed)
                serverWindowIds.add(id);
        }
    }
    if (isDelta)
        s = mergeStateDelta(state, s);
    browserCache.putMessages(s.messages || []);
    const mergedMap = new Map(browserCache.msgMem);
    for (const [id, pm] of pinned.entries())
        mergedMap.set(id, pm);
    s.messages = mergeMessagesWithCache(s.messages || [], mergedMap);
    browserCache.putMessages(s.messages);
    state = s;
    hydrateCutMessages();
    hydrateEvidenceReceipts();
    const c = s.cluster || {};
    updateClusterText();
    $('clusterPill').classList.toggle('down', !c.role);
    $('clusterDot').className = 'dot ' + (c.role ? 'on' : 'closed');
    if (firstLoad && s.groups && s.groups.length && (!activeRoom || (activeRoom.startsWith('#') && !s.groups.some(g => '#' + g.name === activeRoom)))) {
        const onlineSet = new Set((s.agents || []).filter((a) => a.online && !a.closed).map((a) => a.name));
        const msgs = s.messages || [];
        const best = [...s.groups].sort((a, b) => {
            const hasA = msgs.some((m) => (m.to || []).includes('#' + a.name)) ? 1 : 0;
            const hasB = msgs.some((m) => (m.to || []).includes('#' + b.name)) ? 1 : 0;
            const onA = (a.members || []).filter((n) => onlineSet.has(n)).length;
            const onB = (b.members || []).filter((n) => onlineSet.has(n)).length;
            return (hasB - hasA) || (onB - onA);
        })[0];
        activeRoom = '#' + best.name;
    }
    const stripKey = JSON.stringify([s.groups, (s.agents || []).map(a => [a.name, a.online, a.pending, a.closed]), activeRoom]);
    if (stripKey !== lastStripKey) {
        lastStripKey = stripKey;
        if (timelineSuspended())
            occludedPending = true;
        else
            renderRooms();
        updateHint();
    }
    const agKey = JSON.stringify([activeRoom, s.agents || []]);
    if (agKey !== lastAgentsKey) {
        lastAgentsKey = agKey;
        if (timelineSuspended())
            occludedPending = true;
        else
            renderAgents();
    }
    renderTimeline(false);
    firstLoad = false;
}
let clientEventCursor = Number(store.get('event_cursor', 0)) || 0;
raftUnreadRoots = store.get('raft_unread', {}) || {};
let latestServerEventSeq = 0;
let raftEventSyncInFlight = false;
async function syncRaftCompletionEvents(s) {
    const latestSeq = Number(s && s.event_latest_seq) || 0;
    if (latestSeq > latestServerEventSeq)
        latestServerEventSeq = latestSeq;
    // Cold start on a fresh browser: anchor per-client cursor to server ack_seq
    // (or latestSeq if server ack_seq is 0) so we don't replay ancient history,
    // without touching the cluster-wide Raft event_ack_seq for other devices.
    if (clientEventCursor === 0 && latestSeq > 0) {
        // A fresh browser must not burst historical completion events. Anchor to
        // the latest server event seq, not the cluster-wide ack_seq (which can
        // lag behind by dozens of events because only explicit operator clear
        // advances it).
        clientEventCursor = latestSeq;
        store.set('event_cursor', clientEventCursor);
        return;
    }
    if (latestSeq <= clientEventCursor || raftEventSyncInFlight)
        return;
    raftEventSyncInFlight = true;
    try {
        let unreadAdded = false;
        for (let page = 0; page < 8 && latestSeq > clientEventCursor; page++) {
            const data = await api(`/events?after=${clientEventCursor}&limit=64`);
            const events = Array.isArray(data && data.events) ? data.events : [];
            if (!events.length)
                break;
            const present = operatorPresent(document.hidden, document.hasFocus());
            const permGranted = typeof Notification !== 'undefined' && Notification.permission === 'granted';
            const now = Date.now();
            const plan = planRaftEventSync(events, {
                clientCursor: clientEventCursor,
                present,
                alertsOn,
                permissionGranted: permGranted,
                notifiedIds,
                now,
                maxAgeMs: UNREAD_MAX_AGE_MS,
                readMarks: readMark || {},
            });
            // Surface every unnotified/blocked/visible completion root in-app so
            // advancing clientEventCursor never silently drops an event.
            if (plan.unreadRootIds.length) {
                const seqByRoot = new Map();
                for (const ev of events) {
                    const rid = Number(ev && (ev.root_id || ev.reply_to || ev.msg_id)) || 0;
                    const sq = Number(ev && ev.seq) || 0;
                    if (rid > 0 && sq > (seqByRoot.get(rid) || 0))
                        seqByRoot.set(rid, sq);
                }
                for (const rid of plan.unreadRootIds) {
                    const sq = seqByRoot.get(rid) || plan.nextClientCursor || latestSeq;
                    const k = String(rid);
                    if ((raftUnreadRoots[k] || 0) < sq) {
                        raftUnreadRoots[k] = sq;
                        unreadAdded = true;
                    }
                }
            }
            const inAppToastEvents = [];
            for (const sup of plan.suppressed) {
                const { taskId, rootId } = raftEventNotificationTarget(sup.ev);
                if (shouldToastInAppCompletion(sup.reason, taskId, rootId, focusRoot)) {
                    inAppToastEvents.push(sup.ev);
                }
                recordNotifyDebug([{
                        ts: now,
                        id: sup.ev.msg_id,
                        from: sup.ev.from,
                        targetId: taskId,
                        action: sup.reason === 'blocked' ? 'blocked' : 'suppressed',
                        reason: sup.reason,
                        present,
                    }]);
            }
            if (inAppToastEvents.length) {
                const lastEv = inAppToastEvents[inAppToastEvents.length - 1];
                const { taskId } = raftEventNotificationTarget(lastEv);
                const extra = inAppToastEvents.length > 1 ? ` (+${inAppToastEvents.length - 1} more)` : '';
                toast(`✓ @${lastEv.from} · #${taskId} finished${extra}`);
            }
            const failedSeqs = new Set();
            const claimAll = () => {
                const out = [];
                for (const ev of plan.toNotify) {
                    const { taskId, rootId, tag, jobKey } = raftEventNotificationTarget(ev);
                    const contentKey = notificationContentKey(String(ev.from), taskId, String(ev.summary || ''));
                    if (!claimNotificationOnce(ev.msg_id, jobKey, contentKey, now)) {
                        recordNotifyDebug([{ ts: now, id: ev.msg_id, from: ev.from, targetId: taskId, action: 'suppressed', reason: 'duplicate', present }]);
                        continue;
                    }
                    out.push({ ev, taskId, rootId, tag });
                }
                return out;
            };
            const locks = (typeof navigator !== 'undefined' && navigator.locks) ? navigator.locks : null;
            const toDeliver = (locks && typeof locks.request === 'function')
                ? await locks.request('relay-notify-lock', async () => claimAll()).catch(() => claimAll())
                : claimAll();
            let deliveredIdx = 0;
            for (const { ev, taskId, rootId, tag } of toDeliver) {
                if (deliveredIdx > 0)
                    await new Promise(r => setTimeout(r, 120));
                deliveredIdx++;
                try {
                    const failed = ev.kind === 'review_escalation'
                        || ev.status === 'error' || ev.status === 'timeout' || ev.status === 'stopped' || ev.status === 'decision';
                    const title = `${failed ? '✗' : '✓'} @${ev.from} · #${taskId}`;
                    const body = oneLine(String(ev.summary || `Report #${ev.msg_id} ready`), 140);
                    const prev = liveNotifications.get(tag);
                    if (prev) {
                        try {
                            prev.close();
                        }
                        // code-lint: allow(taste.swallowed-failure) - closing previous Notification is best-effort
                        catch (_) { }
                    }
                    const n = new Notification(title, { body, tag, renotify: true });
                    liveNotifications.set(tag, n);
                    n.onclose = () => { if (liveNotifications.get(tag) === n)
                        liveNotifications.delete(tag); };
                    n.onclick = () => { window.focus(); openTask(taskId || rootId); n.close(); };
                    recordNotifyDebug([{ ts: Date.now(), id: ev.msg_id, from: ev.from, targetId: taskId, action: 'delivered', reason: 'raft-event', present }]);
                }
                // code-lint: allow(taste.swallowed-failure) - browser Notification errors are logged to notifyDebug and hold the cursor
                catch (e) {
                    failedSeqs.add(Number(ev.seq));
                    const k = String(rootId || taskId);
                    const sq = Number(ev.seq) || latestSeq;
                    if ((raftUnreadRoots[k] || 0) < sq) {
                        raftUnreadRoots[k] = sq;
                        unreadAdded = true;
                    }
                    recordNotifyDebug([{ ts: Date.now(), id: ev.msg_id, from: ev.from, targetId: taskId, action: 'error', reason: String((e && e.message) || e).slice(0, 120), present }]);
                }
            }
            const committedCursor = computeCommittedEventCursor(events, clientEventCursor, failedSeqs);
            if (committedCursor > clientEventCursor) {
                clientEventCursor = committedCursor;
                store.set('event_cursor', clientEventCursor);
            }
            if (failedSeqs.size > 0 || events.length < 64)
                break;
        }
        if (unreadAdded) {
            store.set('raft_unread', raftUnreadRoots);
            refreshUnread(collectThreads());
        }
    }
    // code-lint: allow(taste.swallowed-failure) - retry on next poll if Raft leader is transitioning
    catch (_) { }
    finally {
        raftEventSyncInFlight = false;
    }
}
let lastFeMetricsPush = 0;
function maybePushFeMetrics() {
    const now = Date.now();
    if (!authenticated || now - lastFeMetricsPush < 60000)
        return;
    lastFeMetricsPush = now;
    let delivered = 0, suppressed = 0, blocked = 0, errors = 0;
    for (const e of notifyDebugLog) {
        if (e.action === 'delivered')
            delivered++;
        else if (e.action === 'suppressed')
            suppressed++;
        else if (e.action === 'blocked')
            blocked++;
        else if (e.action === 'error')
            errors++;
    }
    let approxStateBytes = 0;
    for (const m of (state && state.messages) || []) {
        approxStateBytes += String((m && m.body) || '').length + 220;
    }
    const payload = {
        render_p95_ms: Math.round(perf.p(perf.renderMs, 0.95) || 0),
        poll_p95_ms: Math.round(perf.p(metrics.rtts, 0.95) || 0),
        notify_delivered: delivered,
        notify_suppressed: suppressed,
        notify_blocked: blocked,
        notify_errors: errors,
        long_tasks: perf.longTasks.length,
        state_bytes: approxStateBytes,
    };
    api('/fe-metrics', { method: 'POST', body: JSON.stringify(payload) })
        // code-lint: allow(taste.swallowed-failure) - telemetry push is best-effort
        .catch(() => { });
}
let pendingReload = false;
async function load() {
    if (!authenticated)
        return;
    if (busy) {
        pendingReload = true;
        return;
    }
    busy = true;
    try {
        const s = await api(stateSince > 0 ? `/state?since=${stateSince}` : '/state');
        metrics.pollsOk++;
        metrics.pollsErr = 0;
        renderState(s);
        void syncRaftCompletionEvents(s);
        maybePushFeMetrics();
        const maxId = Math.max(0, ...((state.messages || []).map((m) => Number(m.id) || 0)));
        if (maxId > stateSince)
            stateSince = maxId;
    }
    catch (e) {
        metrics.pollsErr++;
    }
    finally {
        busy = false;
        if (pendingReload && authenticated) {
            pendingReload = false;
            void load();
        }
    }
}
async function openDeepLink() {
    const id = hashTask();
    if (!id)
        return;
    if ((state.messages || []).some(m => m.id === id)) {
        focusTask(id);
        return;
    }
    try {
        const d = await api('/messages/' + id);
        // Ownership check: ignore stale response if user navigated elsewhere while fetching.
        if (hashTask() !== id)
            return;
        const known = new Set((state.messages || []).map(m => m.id));
        const extra = (d.messages || []).filter(m => !known.has(m.id));
        extra.forEach(m => pinned.set(m.id, m));
        browserCache.putMessages(d.messages || []);
        if (extra.length)
            state.messages = [...(state.messages || []), ...extra].sort((a, b) => a.id - b.id);
        if (d.root)
            threadMore.set(d.root, !!d.has_more);
        lastStructKey = '';
        renderTimeline(true);
        focusTask(id);
    }
    catch (e) {
        toast('Could not open that task');
    }
}
// support hook: inspect state from the console without writing to the log
// support hook: inspect state from the console without writing to the log
window.__relay = {
    state: () => state,
    threads: () => { try {
        return buildThreads().map(t => t.root.id);
    }
    catch (e) {
        return String(e);
    } },
    render: () => { const t0 = performance.now(); renderTimeline(true); return performance.now() - t0; },
    unread: () => ({ count: unreadByTask.size, ids: [...unreadByTask.keys()], title: document.title }),
    notifyDebug: () => notifyDebugLog.slice(-60),
    markAllRead,
    openPalette, closePalette, paletteRows,
    telemetry: () => metricsSnapshot(),
};
activeRoom = store.get('room', 'all');
showProbes = store.get('probes', true);
signalOnly = store.get('signal_only', true);
if ($('signalToggle')) {
    $('signalToggle').classList.toggle('off', !signalOnly);
    $('signalToggle').classList.toggle('on', signalOnly);
}
filter = store.get('filter', 'all');
follow = store.get('follow', true);
// A deep link or a restored focus is a destination: do not scroll past it.
stickBottom = !hashTask();
// Deterministic content-hash update detector: compares the loaded app.js?v=<hash>
// against the server's index.html on tab focus and every 60s, so already-open
// mobile/desktop tabs show a one-tap Reload pill instead of staying stale.
const loadedScript = document.querySelector('script[type="module"][src*="app.js"]');
const loadedStyle = document.querySelector('link[rel="stylesheet"][href*="style.css"]');
const loadedJsHash = loadedScript ? ((loadedScript.getAttribute('src') || '').match(/v=([a-f0-9]+)/) || [])[1] || '' : '';
const loadedCssHash = loadedStyle ? ((loadedStyle.getAttribute('href') || '').match(/v=([a-f0-9]+)/) || [])[1] || '' : '';
const loadedHash = `${loadedCssHash}:${loadedJsHash}`;
let updateNotified = false;
async function checkUiUpdate() {
    if ((!loadedJsHash && !loadedCssHash) || updateNotified)
        return;
    try {
        const r = await fetch((base || '') + '/', { cache: 'no-store', credentials: 'same-origin' });
        if (!r.ok)
            return;
        const html = await r.text();
        const nextJs = (html.match(/app\.js\?v=([a-f0-9]+)/) || [])[1] || '';
        const nextCss = (html.match(/style\.css\?v=([a-f0-9]+)/) || [])[1] || '';
        const next = `${nextCss}:${nextJs}`;
        if ((nextJs || nextCss) && next !== loadedHash) {
            updateNotified = true;
            const bar = document.querySelector('.top-row');
            if (bar && !document.getElementById('reloadUiBtn')) {
                const btn = document.createElement('button');
                btn.id = 'reloadUiBtn';
                btn.type = 'button';
                btn.className = 'status-pill unread-pill';
                btn.textContent = 'Update · Reload';
                btn.onclick = () => location.reload();
                bar.insertBefore(btn, bar.querySelector('.spacer'));
            }
            toast('New Relay UI available — tap Update · Reload');
        }
    }
    // code-lint: allow(taste.swallowed-failure) - service worker update check is best-effort
    catch (e) { }
}
document.addEventListener('visibilitychange', () => {
    if (document.hidden) {
        browserCache.flushNow();
        uxTelemetry.flush();
        return;
    }
    checkUiUpdate();
    // Foreground again: a hidden tab polls every 20s, so a pending background
    // timer must be cancelled (not inherited) before the immediate refresh —
    // keeping it would run one stale 20s tick and race the refresh with a second
    // concurrent load of /state.
    const resume = foregroundResume(authenticated, !!timer);
    if (resume.cancelPending) {
        clearTimeout(timer);
        timer = null;
    }
    pollDelay = resume.delayMs;
    if (!resume.reschedule)
        return;
    scheduleNext();
    if (resume.immediateLoad)
        void load().then(() => flushTimelineAfterUnhide());
});
window.addEventListener('pagehide', () => { browserCache.flushNow(); uxTelemetry.flush(); });
setInterval(checkUiUpdate, 60000);
fetch(base + '/api/auth/status', { credentials: 'same-origin' })
    .then(r => r.json())
    .then(st => {
    if (st.authenticated) {
        showApp();
        browserCache.hydrate().then(({ messages, traces: cachedTraces }) => {
            for (const ct of (cachedTraces || [])) {
                if (!traces.has(ct.key)) {
                    traces.set(ct.key, {
                        lines: [...ct.lines],
                        agent: ct.agent,
                        taskId: ct.taskId,
                        rootId: ct.rootId,
                        status: ct.status,
                        secs: ct.secs,
                        lastId: ct.lastId,
                        closed: ct.closed,
                        live: !ct.closed,
                    });
                }
            }
            if (messages.length && !(state.messages || []).length) {
                state = { ...state, messages };
                renderTimeline(true);
            }
            load().then(() => openDeepLink());
        });
    }
    else
        showLogin(st.otp_configured ? '' : 'OTP not configured.');
})
    .catch(() => showLogin('Control plane unreachable.'));
