import { esc } from './text.js?v=6600c36b';
import { unwrapNestedReportJson } from './report.js?v=35713a1c';
import { renderChartCard, autoChartButtonForTable, lintChartSvg } from './charts.js?v=33e4afd1';
import { renderPhaseTimeline, isPhaseTimelinePayload } from './phase-timeline.js?v=c45f9eec';
import { splitDirectiveLine, renderDirectivePill } from './directives.js?v=14df72cb';
import { classifyAutoUiBlock, classifyCodeLanguage, sanitizeAutoUiText } from './auto-ui/auto-ui-core.js?v=25ef601a';
import { classifyTone, gradientHex, sparklineCells, parseInlineSeries, stripNegatedFailurePhrases, stripSubstepCompletionPhrases, IN_PROGRESS_OR_PARTIAL_RE } from './auto-ui-visual.js?v=7873c34b';
import { classifyLangByCode } from './code-policies.js?v=33d76d1e';
// @ts-ignore — vendored single-file ESM GFM AST lexer copied by scripts/copy-static.mjs
import { marked } from '../vendor/marked.esm.js?v=a11b69ef';
let renderLintObserver = null;
export function setRenderLintObserver(fn) {
    renderLintObserver = fn;
}
/* ---------- structured markdown renderer for human readers ---------- */
export const codeStore = new Map();
let codeSeq = 0;
let secSeq = 0;
const MD_REPO_BASE = 'https://code.byted.org/';
const CALLOUT_LABELS = {
    NOTE: 'ℹ Note',
    TIP: '✓ Tip',
    IMPORTANT: '◆ Important',
    WARNING: '▲ Warning',
    CAUTION: '✕ Caution',
};
const LINT_OK_RE = /^(?:PASS|PASSED|OK|VERIFIED)$/i;
const LINT_ERR_RE = /^(?:FAIL|FAILED|ERROR|ERR|BLOCKED|CRITICAL|P0)$/i;
const LINT_WARN_RE = /^(?:WARN|WARNING|SKIP|SKIPPED|FLAKY|TODO|FIXME|P1)$/i;
function lintClassFor(token) {
    if (LINT_OK_RE.test(token))
        return 'lint-ok';
    if (LINT_ERR_RE.test(token))
        return 'lint-err';
    if (LINT_WARN_RE.test(token))
        return 'lint-warn';
    return 'lint-info';
}
const NEGATED_ERR_PREFIX_RE = /(?:(?:0|zero|no|without|not|never|old|prior|previous|stale|fixed|resolved)\s+(?:remaining\s+|open\s+|new\s+)?|(?:0|零|无|没有|没|无任何|不再有|未发现|非|并非|不是|旧|历史|之前|先前|此前)\s*(?:的)?\s*(?:剩余|残留|新增|遗留|未闭环|任何|旧|历史|个|项)?\s*)$/i;
function applyLintBadges(html) {
    // Only transform plain text segments outside HTML tags and placeholders.
    return html.split(/(<[^>]+>|\u0000\d+\u0000|\u0001\d+\u0001)/g).map((part, idx) => {
        if (idx % 2 === 1 || !part)
            return part;
        // 1. Bracketed badges: [PASS], [FAIL], [WARN], [ERROR], [LINT], [P0], etc.
        let s = part.replace(/\[(PASS|PASSED|OK|VERIFIED|FAIL|FAILED|ERROR|ERR|BLOCKED|CRITICAL|WARN|WARNING|SKIP|SKIPPED|FLAKY|TODO|FIXME|INFO|LINT|WIP|P0|P1|P2)\]/gi, (_m, tok) => `<span class="md-lint ${lintClassFor(tok)}">${tok.toUpperCase()}</span>`);
        // 2. Standalone ALL-CAPS engineering verdict/severity tokens at safe boundaries.
        //    Never paint negated or historical error mentions ("无剩余 FAIL", "没有 FAIL", "旧 FAIL", "no FAIL") red.
        s = s.replace(/(^|[\s(,:;|/—–-])(PASS|PASSED|VERIFIED|FAIL|FAILED|ERROR|BLOCKED|CRITICAL|WARN|WARNING|SKIPPED|FLAKY|TODO|FIXME|LINT|P0|P1|P2)(?=$|[\s),.:;!?|/—–-])/g, (full, pre, tok, offset, whole) => {
            const cls = lintClassFor(tok);
            if (cls === 'lint-err') {
                const before = String(whole).slice(Math.max(0, offset - 28), offset + pre.length);
                if (NEGATED_ERR_PREFIX_RE.test(before))
                    return full;
            }
            return `${pre}<span class="md-lint ${cls}">${tok}</span>`;
        });
        return s;
    }).join('');
}
export const mdInline = (seg) => {
    // 1. Protect inline code first so URLs, links, and formatting inside it stay literal.
    const codes = [];
    let out = String(seg ?? '').replace(/`([^`\n]+)`/g, (_m, c) => {
        codes.push(c);
        return '\u0000' + (codes.length - 1) + '\u0000';
    });
    // 2. Protect safe images ![alt](https?://...) and composer-attached data
    // images ![alt](data:image/<raster>;base64,...), then explicit markdown links.
    const links = [];
    const imageFigure = (alt, url, inlineData = false) => {
        // Inline data URLs already carry the bytes; the click handler reads the
        // image src directly instead of duplicating them into a lightbox attribute.
        const lightbox = inlineData ? '' : ` data-lightbox="${esc(url)}" data-lightbox-alt="${alt}"`;
        return `<figure class="md-img-wrap"><img class="md-img" src="${esc(url)}" alt="${alt}" loading="lazy"${lightbox}/>${alt ? `<figcaption class="md-img-cap">${alt}</figcaption>` : ''}</figure>`;
    };
    out = out.replace(/!\[([^\]]*)\]\((https?:\/\/[^\s)]+)\)/g, (_m, alt, url) => {
        const cleanUrl = url.replace(/&amp;/g, '&');
        links.push(imageFigure(alt, cleanUrl));
        return '\u0001' + (links.length - 1) + '\u0001';
    });
    out = out.replace(/!\[([^\]]*)\]\((data:image\/(?:png|jpeg|webp|gif);base64,[A-Za-z0-9+/]+={0,2})\)/g, (_m, alt, url) => {
        links.push(imageFigure(alt, url, true));
        return '\u0001' + (links.length - 1) + '\u0001';
    });
    // `/v1/state` cuts long bodies at 4 KiB (`body_cut`): a cut data image URL
    // must not leak raw base64 as text while the full body hydrates.
    out = out.replace(/!\[[^\]]*\]\(data:image\/[^\s)]*$/, '<span class="md-img-pending" title="Image loads with the full message">image · loading…</span>');
    out = out.replace(/\[([^\]]+)\]\(((?:https?:\/\/|mailto:)[^\s)]+)\)/g, (_m, label, url) => {
        const cleanUrl = url.replace(/&amp;/g, '&');
        links.push(`<a class="md-link" href="${esc(cleanUrl)}" target="_blank" rel="noopener noreferrer">${label}</a>`);
        return '\u0001' + (links.length - 1) + '\u0001';
    });
    // 2b. Safe allowlist for inline <kbd>...</kbd> keycaps.
    out = out.replace(/&lt;kbd&gt;([^<&\n]{1,24})&lt;\/kbd&gt;/gi, '<kbd class="md-kbd">$1</kbd>');
    // 3. Emphasis: bold+italic, bold, italic, strikethrough.
    out = out.replace(/\*\*\*([^*\n]+)\*\*\*/g, '<strong><em>$1</em></strong>');
    out = out.replace(/\*\*([^*\n]+)\*\*/g, '<strong>$1</strong>');
    out = out.replace(/(^|[^*\w])\*([^*\n]+)\*(?!\*)/g, '$1<em>$2</em>');
    out = out.replace(/~~([^~\n]+)~~/g, '<del>$1</del>');
    // 4. Bare URLs, MR shorthand (group/repo!iid), and @mentions / #channels.
    out = out.replace(/\bhttps?:\/\/[^\s<>"')]+/g, url => `<a class="md-link" href="${url}" target="_blank" rel="noopener noreferrer">${url}</a>`);
    out = out.replace(/(^|[\s(])([\w.-]+\/[\w./-]+)!(\d+)\b/g, (_m, pre, proj, iid) => `${pre}<a class="md-link" href="${MD_REPO_BASE}${proj}/-/merge_requests/${iid}" target="_blank" rel="noopener noreferrer">${proj}!${iid}</a>`);
    out = out.replace(/(^|[\s(])(@[A-Za-z0-9._-]+|#[A-Za-z0-9._-]+)/g, (_m, pre, token) => {
        const name = String(token).slice(1);
        // lead/system are human/system identities, not runnable agents: keep them plain text.
        if (token.startsWith('@') && (name === 'lead' || name === 'system'))
            return pre + token;
        if (token.startsWith('#') && /^\d+$/.test(name)) {
            return `${pre}<span class="mention task-ref" data-m="${token}" role="button" tabindex="0" title="Open task #${name}">${token}</span>`;
        }
        return `${pre}<span class="mention" data-m="${token}">${token}</span>`;
    });
    // 4b. Semantic lint/status color badges on plain text outside tags/links/code.
    out = applyLintBadges(out);
    // 5. Restore protected links and inline code chips.
    out = out.replace(/\u0001(\d+)\u0001/g, (_m, i) => links[Number(i)] || '');
    out = out.replace(/\u0000(\d+)\u0000/g, (_m, i) => {
        const c = codes[Number(i)];
        const ct = c.trim();
        if (/^relay-[a-z][a-z0-9-]*$/.test(ct)) {
            return `<code class="md-directive-chip" data-directive="${ct}" title="Click to copy directive">${c}</code>`;
        }
        const isMdDoc = /^(?:[A-Za-z0-9_.-]+\/)*[A-Za-z0-9_.-]+\.md$/.test(c) && !c.includes('..');
        if (isMdDoc) {
            return `<button type="button" class="md-doc-chip" data-open-md-path="${c}" title="Open rendered Markdown: ${c}">${c}</button>`;
        }
        const isPath = /^[\w.~/-]+$/.test(c) && (c.includes('/') || /\.[A-Za-z0-9]{1,6}$/.test(c));
        return isPath
            ? `<code class="path" data-copy-path="${c}" title="Click to copy path">${c}</code>`
            : `<code>${c}</code>`;
    });
    return out;
};
export function mdTableRow(line) {
    let t = line.trim();
    if (!t.includes('|'))
        return null;
    t = t.replace(/^\|/, '').replace(/\|$/, '');
    return t.split('|').map(c => c.trim());
}
export function mdTableSep(line) {
    const cells = mdTableRow(line);
    return !!cells && cells.length > 0 && cells.every(c => /^:?-{2,}:?$/.test(c));
}
function mdTableAligns(line) {
    const cells = mdTableRow(line) || [];
    return cells.map(c => {
        const left = c.startsWith(':');
        const right = c.endsWith(':');
        if (left && right)
            return 'center';
        if (right)
            return 'right';
        return '';
    });
}
function tableCellClass(cell) {
    const plain = cell.replace(/[*~`]/g, '').trim();
    if (/^(?:PASS|PASSED|OK|VERIFIED|✓|✔|通过)$/.test(plain))
        return 'td-ok';
    if (/^(?:FAIL|FAILED|ERROR|BLOCKED|CRITICAL|P0|✗|✘|失败|阻断)$/.test(plain))
        return 'td-err';
    if (/^(?:WARN|WARNING|SKIP|SKIPPED|FLAKY|P1|警告)$/.test(plain))
        return 'td-warn';
    return '';
}
export function mdTableHtml(header, rows, aligns = []) {
    const attr = (i, cls = '') => {
        const c = cls ? ` class="${cls}"` : '';
        const s = aligns[i] ? ` style="text-align:${aligns[i]}"` : '';
        return c + s;
    };
    const th = header.map((c, i) => `<th${attr(i)}>${mdInline(c)}</th>`).join('');
    const tb = rows.map(r => `<tr>${header.map((_, i) => {
        const cell = r[i] || '';
        const cls = tableCellClass(cell);
        return `<td${attr(i, cls)}>${mdInline(cell)}</td>`;
    }).join('')}</tr>`).join('');
    const chartBtn = autoChartButtonForTable(header, rows);
    const meta = `<span class="md-table-meta">${rows.length} ${rows.length === 1 ? 'row' : 'rows'}</span>`;
    const bar = chartBtn ? `<div class="rc-auto-bar">${meta}${chartBtn}</div>` : '';
    return `<div class="md-table">${bar}<div class="md-table-scroll"><table><thead><tr>${th}</tr></thead><tbody>${tb}</tbody></table></div><button type="button" class="tbl-copy" data-copy-table title="Copy table as Markdown">Copy table</button></div>`;
}
/**
 * Render one line of prose, turning a structured `dispatched`/`escalating`
 * directive into the same meta-pill the report notes use (#35562 alignment).
 */
function mdTextLine(line) {
    const d = splitDirectiveLine(line);
    if (!d)
        return mdInline(esc(line));
    const pre = d.prefix ? mdInline(esc(d.prefix)) + ' ' : '';
    const post = d.rest ? ' ' + mdInline(esc(d.rest)) : '';
    return pre + renderDirectivePill(d.note) + post;
}
function mdTextLines(text) {
    return String(text ?? '').split('\n').map(l => mdTextLine(l)).join('<br>');
}
function renderListItem(text) {
    const task = text.match(/^\[([ xX])\]\s+(.*)$/);
    if (task) {
        const done = task[1].toLowerCase() === 'x';
        return `<li class="task-item ${done ? 'done' : 'todo'}"><span class="task-box" aria-hidden="true">${done ? '✓' : ''}</span><span>${mdInline(task[2])}</span></li>`;
    }
    return `<li>${mdTextLine(text)}</li>`;
}
export function mdBlock(raw, headings) {
    const src = repairMalformedInlineFences(sanitizeAutoUiText(raw).replace(/\r\n/g, '\n'));
    if (!src.trim())
        return '';
    // Pre-extract safe <details><summary>...</summary>...</details> blocks before AST lexing
    // so nested markdown inside <details> is tokenized cleanly while hostile HTML stays escaped.
    const detailsPlaceholders = [];
    const preprocessed = src.replace(/^<details(\s+open)?>\s*\n([\s\S]*?)^<\/details>\s*$/gim, (_m, openAttr, inner) => {
        const isOpen = !!openAttr;
        let summary = 'Details';
        const bodyStr = String(inner || '').replace(/^\s*<summary>([\s\S]*?)<\/summary>\s*\n?/i, (_sm, sText) => {
            summary = String(sText || '').trim() || 'Details';
            return '';
        });
        const html = `<details class="md-details"${isOpen ? ' open' : ''}><summary>${mdInline(esc(summary))}</summary><div class="md-details-body">${mdBlock(bodyStr)}</div></details>`;
        const idx = detailsPlaceholders.push(html) - 1;
        return `\n\n@@RELAY_DETAILS_${idx}@@\n\n`;
    });
    const renderTokens = (tokens) => {
        const out = [];
        for (const tok of tokens) {
            if (!tok || tok.type === 'space')
                continue;
            if (tok.type === 'paragraph') {
                const rawText = String(tok.text || '');
                const ph = rawText.trim().match(/^@@RELAY_DETAILS_(\d+)@@$/);
                if (ph) {
                    out.push(detailsPlaceholders[Number(ph[1])] || '');
                    continue;
                }
                const bold = rawText.trim().match(/^\*\*([^*]+)\*\*:?\s*$/);
                if (bold && bold[1].trim().length <= 80 && !rawText.includes('\n')) {
                    out.push(`<h4>${mdInline(esc(bold[1]))}</h4>`);
                }
                else {
                    out.push('<p>' + mdTextLines(rawText) + '</p>');
                }
            }
            else if (tok.type === 'heading') {
                const level = Math.min(6, Math.max(1, Number(tok.depth || 1)));
                const text = String(tok.text || '').trim();
                const isFlattenedHeading = text.length > 140 || /\s+#{2,6}\s+|\|\s*---/.test(text);
                if (isFlattenedHeading) {
                    const cleaned = text.replace(/\s+#{1,6}\s+/g, ' · ').replace(/\s*\|\s*---(?:\s*\|\s*---)*\s*\|\s*/g, ' ');
                    out.push(`<p>${mdInline(esc(cleaned))}</p>`);
                }
                else if (headings && level <= 3) {
                    const id = 'sec-' + (++secSeq);
                    headings.push({ id, level, text: text.replace(/[*`~]/g, '') });
                    out.push(`<h${level} id="${id}" class="md-h">${mdInline(esc(text))}<button type="button" class="md-h-anchor" data-jump-sec="${id}" title="Jump to section" aria-label="Jump to section">#</button></h${level}>`);
                }
                else {
                    out.push(`<h${level}>${mdInline(esc(text))}</h${level}>`);
                }
            }
            else if (tok.type === 'table') {
                const header = (tok.header || []).map((c) => esc(String(c?.text ?? '')));
                const rows = (tok.rows || []).map((r) => r.map((c) => esc(String(c?.text ?? ''))));
                const aligns = (tok.align || []).map((a) => (a === 'left' || a === 'center' || a === 'right') ? a : '');
                out.push(mdTableHtml(header, rows, aligns));
            }
            else if (tok.type === 'blockquote') {
                const rawInner = String(tok.text || '').trim();
                const firstNl = rawInner.indexOf('\n');
                const firstLine = (firstNl >= 0 ? rawInner.slice(0, firstNl) : rawInner).trim();
                const alert = firstLine.match(/^\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\]\s*(.*)$/i);
                if (alert) {
                    const kind = alert[1].toUpperCase();
                    const restMd = [alert[2], firstNl >= 0 ? rawInner.slice(firstNl + 1) : ''].filter(Boolean).join('\n');
                    const restHtml = restMd.trim() ? restMd.split('\n').map(l => mdTextLine(l)).join('<br>') : '';
                    out.push(`<div class="md-callout callout-${kind.toLowerCase()}"><div class="callout-title">${CALLOUT_LABELS[kind] || kind}</div>${restHtml ? `<div class="callout-body">${restHtml}</div>` : ''}</div>`);
                }
                else {
                    const qHtml = rawInner.split('\n').map(l => mdTextLine(l)).join('<br>');
                    out.push(`<blockquote>${qHtml}</blockquote>`);
                }
            }
            else if (tok.type === 'list') {
                const tag = tok.ordered ? 'ol' : 'ul';
                const listClass = tok.ordered && Array.isArray(tok.items) && tok.items.length >= 2 ? ' class="md-steps"' : '';
                const itemsHtml = (tok.items || []).map((item) => {
                    const innerTokens = Array.isArray(item.tokens) ? item.tokens : [];
                    let bodyHtml = '';
                    if (innerTokens.length) {
                        bodyHtml = innerTokens.map((sub) => {
                            if (sub.type === 'text') {
                                return mdTextLines(String(sub.text || ''));
                            }
                            return renderTokens([sub]);
                        }).join('');
                    }
                    else {
                        bodyHtml = mdInline(esc(String(item.text || '')));
                    }
                    if (item.task) {
                        const done = !!item.checked;
                        return `<li class="task-item ${done ? 'done' : 'todo'}"><span class="task-box" aria-hidden="true">${done ? '✓' : ''}</span><span>${bodyHtml}</span></li>`;
                    }
                    return `<li>${bodyHtml}</li>`;
                }).join('');
                out.push(`<${tag}${listClass}>${itemsHtml}</${tag}>`);
            }
            else if (tok.type === 'hr') {
                out.push('<hr>');
            }
            else if (tok.type === 'code') {
                const id = 'c' + (++codeSeq);
                const lang = String(tok.lang || '').trim();
                const body = String(tok.text || '');
                codeStore.set(id, body);
                out.push(`<div class="codebox"><div class="codebar"><span class="code-lang">${esc(lang || 'code')}</span><button type="button" class="copy-btn" data-copy-id="${id}">Copy</button><button type="button" class="code-wrap-btn" data-code-wrap title="Toggle line wrap" aria-pressed="false">Wrap</button></div><pre><code>${highlightCode(body, lang)}</code></pre></div>`);
            }
            else if (tok.type === 'html') {
                const rawHtml = String(tok.raw || '');
                const ph = rawHtml.trim().match(/^@@RELAY_DETAILS_(\d+)@@$/);
                if (ph) {
                    out.push(detailsPlaceholders[Number(ph[1])] || '');
                }
                else if (rawHtml.trim()) {
                    out.push(`<p>${mdInline(esc(rawHtml.trim()))}</p>`);
                }
            }
            else if (tok.text) {
                out.push(`<p>${mdTextLines(String(tok.text))}</p>`);
            }
        }
        return out.join('');
    };
    const tokens = marked.lexer(preprocessed, { gfm: true, breaks: false });
    return renderTokens(tokens);
}
/* ---------- auto-ui: model-routed lossless block renderers ---------- */
let autoUiObserver = null;
export function setAutoUiMetricsObserver(fn) {
    autoUiObserver = fn;
}
function reportAutoUiBlock(pred, rejected = false) {
    if (autoUiObserver) {
        try {
            autoUiObserver({ kind: 'block', pred, rejected });
        }
        catch { }
    }
}
function reportAutoUiLang(pred) {
    if (autoUiObserver) {
        try {
            autoUiObserver({ kind: 'lang', pred });
        }
        catch { }
    }
}
const AUTO_UI_STRUCTURAL = new Set(['diff', 'log', 'diagram', 'kv', 'checklist', 'json', 'chart-data', 'code', 'callout', 'trace-noise']);
const AUTO_UI_FENCE_MIN = {
    diff: 0.55, log: 0.55, diagram: 0.55, kv: 0.55, checklist: 0.5, table: 0.55,
    'chart-data': 0.55, json: 0.58, code: 0.58, callout: 0.55, 'trace-noise': 0.5,
};
const AUTO_UI_PROSE_MIN = {
    diff: 0.62, log: 0.62, diagram: 0.62, kv: 0.62, checklist: 0.5, json: 0.65, callout: 0.55,
    'chart-data': 0.66, code: 0.72, 'trace-noise': 0.58,
};
function nonBlankLines(text) {
    return String(text ?? '').split('\n').filter((l) => l.trim().length > 0);
}
function looksLikeDiffBlock(code) {
    const lines = nonBlankLines(code);
    if (lines.length < 2)
        return false;
    let head = 0, hunk = 0, plus = 0, minus = 0;
    for (const raw of lines) {
        const t = raw.trim();
        if (/^(?:diff --git |index [0-9a-f]{4,}\.\.|--- (?:\S|\/dev\/null)|\+\+\+ \S|\*\*\* (?:Begin Patch|End Patch|Update File:|Add File:|Delete File:))/.test(t))
            head++;
        else if (/^@@ -\d+(?:,\d+)? \+\d+(?:,\d+)? @@/.test(t))
            hunk++;
        else if (/^\+(?!\+)/.test(t))
            plus++;
        else if (/^-(?!--|-\s*[-|+])/.test(t))
            minus++;
    }
    if (head >= 1 && (plus + minus > 0 || hunk > 0))
        return true;
    if (hunk >= 1 && plus + minus > 0)
        return true;
    return false;
}
function looksLikeLogBlock(code) {
    const lines = nonBlankLines(code);
    if (!lines.length)
        return false;
    let logLines = 0, proseLines = 0, levelStarts = 0;
    for (const raw of lines) {
        const t = raw.trim();
        const timestamped = /^(?:\+\d+(?:\.\d+)?s\b|\[?\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}|\[?\d{1,2}:\d{2}:\d{2})/.test(t);
        const leveled = /^\[?(?:INFO|DEBUG|TRACE|NOTICE|WARN(?:ING)?|ERROR|FATAL)\]?[:\]\s]|^(?:error|warning|fatal|panic|traceback|assertionerror)\b|^(?:PASS|PASSED|FAIL|FAILED|ERROR|ERR|OK|SUCCESS|SKIPPED|BLOCKED)[:\s]/.test(t);
        const severity = /\b(?:ERROR|FATAL|PANIC|FAIL(?:ED|URE)?|BLOCKED|WARNING|WARN|SKIP(?:PED)?|FLAKY|PASS(?:ED)?|OK|SUCCESS)\b|^\s*[✓✔✗✘✖]\s|Traceback|AssertionError/.test(t);
        if (timestamped || leveled) {
            logLines++;
            if (leveled || /\b(?:INFO|DEBUG|TRACE|NOTICE|WARN(?:ING)?|ERROR|FATAL)\b/.test(t))
                levelStarts++;
        }
        else if (/[.!?。！？]\s*$/.test(t) || /^(?:[-*+]\s+|#{1,6}\s+|>)/.test(t)) {
            proseLines++;
        }
        else if (severity && t.length <= 180) {
            logLines += 0.5;
        }
    }
    // A technical prompt citing paths or severity words inside sentences is prose,
    // not log output. Require log-shaped line starts to dominate.
    if (proseLines > lines.length * 0.35)
        return false;
    return logLines >= Math.max(2, Math.ceil(lines.length * 0.5)) && (levelStarts >= 1 || logLines >= 4);
}
function looksLikeDiagramBlock(code) {
    const lines = nonBlankLines(code);
    if (lines.length < 2)
        return false;
    let box = 0, tree = 0, arrow = 0;
    for (const raw of lines) {
        const t = raw.trim();
        if (/[┌┐└┘├┤┬┴┼╔╗╚╝╭╮╰╯]/.test(t) && (/[─│]/.test(t) || /[┌┐└┘└┘]/.test(t)))
            box++;
        else if (/\+[-=]{2,}\+/.test(t) || (/\|/.test(t) && /[-+]{3,}/.test(t)))
            box++;
        if (/^\s*[├└│]/.test(raw))
            tree++;
        if (/-->|->|=>|──|==>|⇒|→/.test(t))
            arrow++;
    }
    if (box >= 1)
        return true;
    if (tree >= 2)
        return true;
    return arrow >= 2 && lines.every((l) => !/[.!?。！？]\s*$/.test(l.trim()));
}
function looksLikeCodeBlock(code) {
    const lines = nonBlankLines(code);
    if (lines.length < 2)
        return false;
    const text = lines.join('\n');
    let cues = 0;
    if (/^\s*(?:fn |pub fn |def |class |function |const |let |var |import |#include|package |func |SELECT |FROM |WHERE |#!\/)/m.test(text))
        cues += 2;
    if (/[{};]\s*$|=>|[=!<>]=|::|&&|\|\|/m.test(text))
        cues += 1;
    if (/^\s*(?:\/\/|#(?:\s|!)|\/\*|\*)/m.test(text))
        cues += 1;
    const proseLines = lines.filter((l) => /[.!?。！？]\s*$/.test(l.trim()) && !/[{}();=]/.test(l)).length;
    if (proseLines >= lines.length * 0.7)
        return false;
    return cues >= 2;
}
function looksLikeNoiseBlock(code) {
    const lines = nonBlankLines(code);
    if (lines.length < 2)
        return false;
    if (lines.every((l) => /^\s*[-*+]\s+/.test(l)))
        return false;
    let hits = 0;
    for (const raw of lines) {
        const t = raw.trim();
        if (/^(?:\+\d+(?:\.\d+)?s\b|\[\d{1,2}:\d{2}(?::\d{2})?(?:\.\d+)?\]|\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}|\d{2}:\d{2}:\d{2}\b)/.test(t))
            hits++;
        else if (/\b\d+(?:\.\d+)?(?:s|ms|µs|us)\b|\b\d+%|=\d+\b/.test(t))
            hits++;
        else if (/^\s*(?:[•●○◐◑◒◓]|\.{2,}|…|[\u2800-\u28ff])/.test(raw))
            hits++;
    }
    if (hits >= Math.ceil(lines.length * 0.5))
        return true;
    const set = new Set(lines.map((l) => l.trim()));
    return lines.length >= 3 && set.size <= Math.ceil(lines.length / 3);
}
function guessCodeLang(code) {
    // Heuristic-Learning pure-code 11-class language detector (100% on unseen
    // holdouts vs 93.32% for the 330-tree GBDT, 5x faster, 13x smaller).
    const pred = classifyLangByCode(code);
    if (pred.confidence >= 0.65)
        return pred.label;
    const fallback = classifyCodeLanguage(code);
    reportAutoUiLang(fallback);
    return fallback.confidence >= 0.3 ? fallback.lang : '';
}
function autoStoreCode(code, id) {
    const cid = id || ('c' + (++codeSeq));
    codeStore.set(cid, code);
    return cid;
}
function autoCodeFigure(code, lang, id, labelOverride) {
    const cid = autoStoreCode(code, id);
    const lines = code.split('\n');
    const label = labelOverride || lang || 'code';
    const langKind = normLang(lang) || 'plain';
    const lineBadge = lines.length > 1 ? `<span class="code-lines">${lines.length}L</span>` : '';
    return `<figure class="code" data-lang="${esc(langKind)}"><figcaption><span>${esc(label)}</span>${lineBadge}<div class="spacer"></div><button type="button" class="copy-code" data-code="${cid}">Copy</button><button type="button" class="code-wrap-btn" data-code-wrap title="Toggle line wrap" aria-pressed="false">Wrap</button></figcaption><pre><code>${highlightCode(code, lang)}</code></pre></figure>`;
}
function autoDiagramFigure(code, id) {
    const cid = autoStoreCode(code, id);
    const lines = code.split('\n');
    const lineBadge = lines.length > 1 ? `<span class="code-lines">${lines.length}L</span>` : '';
    return `<figure class="code diagram" data-lang="diagram"><figcaption><span>diagram</span>${lineBadge}<div class="spacer"></div><button type="button" class="copy-code" data-code="${cid}">Copy</button><button type="button" class="code-wrap-btn" data-code-wrap title="Toggle line wrap" aria-pressed="false">Wrap</button></figcaption><pre><code>${esc(code)}</code></pre></figure>`;
}
function autoDiffFigure(code, id, label = 'diff') {
    const cid = autoStoreCode(code, id);
    const { html: diffHtml, adds, dels } = renderDiff(code);
    const stats = `<span class="code-stats"><span class="diff-stat-add">+${adds}</span> <span class="diff-stat-del">−${dels}</span></span>`;
    return `<figure class="code diff" data-lang="diff"><figcaption><span>${esc(label)}</span>${stats}<span class="code-lines">${code.split('\n').length}L</span><div class="spacer"></div><button type="button" class="copy-code" data-code="${cid}">Copy</button><button type="button" class="code-wrap-btn" data-code-wrap title="Toggle line wrap" aria-pressed="false">Wrap</button></figcaption><div class="diff-scroll">${diffHtml}</div></figure>`;
}
function autoLogFigure(code, id, label) {
    const cid = autoStoreCode(code, id);
    const { html: logHtml, errs, warns, oks } = renderLogBlock(code);
    const pills = [];
    if (errs)
        pills.push(`<span class="md-lint lint-err">${errs} err</span>`);
    if (warns)
        pills.push(`<span class="md-lint lint-warn">${warns} warn</span>`);
    if (oks)
        pills.push(`<span class="md-lint lint-ok">${oks} ok</span>`);
    const stats = pills.length ? `<span class="code-stats">${pills.join('')}</span>` : '';
    const term = detectTerminalOutcome(code);
    const termCls = term ? ` aui-terminal-${term.kind}` : '';
    const termAttr = term ? ` data-terminal="${term.kind}" data-terminal-token="${esc(term.token)}"` : '';
    return `<figure class="code log${termCls}" data-lang="log"${termAttr}><figcaption><span>${esc(label || 'log')}</span>${stats}<span class="code-lines">${code.split('\n').length}L</span><div class="spacer"></div><button type="button" class="copy-code" data-code="${cid}">Copy</button><button type="button" class="code-wrap-btn" data-code-wrap title="Toggle line wrap" aria-pressed="false">Wrap</button></figcaption><div class="log-scroll">${logHtml}</div></figure>`;
}
function autoNoiseFigure(code) {
    const lines = nonBlankLines(code);
    const n = lines.length;
    const stamps = lines.filter(l => /^\s*(?:\+\d+(?:\.\d+)?s\b|\[?\d{1,2}:\d{2}(?::\d{2})?|\d{4}-\d{2}-\d{2}T)/.test(l)).length;
    return `<details class="md-details aui-noise"><summary><span class="aui-noise-badge">trace</span><span>${n} progress line${n === 1 ? '' : 's'} folded</span><span class="aui-noise-meta">${stamps ? `${stamps} timestamped · ` : ''}click to inspect raw</span></summary><div class="md-details-body"><pre class="aui-noise-raw">${esc(code)}</pre></div></details>`;
}
const KV_TONE_KEY_RE = /^(?:status|state|verdict|result|health|severity|outcome|gate|ci|check|conclusion|结论|状态|结果)$/i;
function renderInlineSparkline(nums) {
    const cells = sparklineCells(nums, Math.min(16, Math.max(6, nums.length)));
    if (!cells.length)
        return '';
    const spans = cells
        .map(c => `<span style="color:${gradientHex('timeseries', c.t)}">${c.glyph}</span>`)
        .join('');
    return ` <span class="aui-spark" aria-hidden="true">${spans}</span>`;
}
function renderKvBlock(code) {
    const rows = [];
    let kvCount = 0, rawCount = 0;
    for (const line of code.split('\n')) {
        const t = line.trim();
        if (!t)
            continue;
        const sec = t.match(/^\[([^\]\n]+)\]$/);
        if (sec) {
            rows.push(`<div class="aui-kv-sec">${mdInline(esc(t))}</div>`);
            continue;
        }
        if (/^[#;]/.test(t)) {
            rows.push(`<div class="aui-kv-com">${esc(t)}</div>`);
            continue;
        }
        const kv = t.match(/^(?:[-*]\s+)?([A-Za-z_\u4e00-\u9fff][A-Za-z0-9_.\-\u4e00-\u9fff]{0,40})\s*([:=：])\s*(.*)$/);
        if (kv && kv[3].length) {
            kvCount++;
            const key = kv[1];
            const val = kv[3];
            const renderedVal = mdInline(esc(val));
            const series = parseInlineSeries(val);
            let ddHtml = renderedVal;
            if (series) {
                ddHtml = `${renderedVal}${renderInlineSparkline(series)}`;
            }
            else if (KV_TONE_KEY_RE.test(key)) {
                const tone = classifyTone(val);
                if (tone !== 'neutral') {
                    ddHtml = `<span class="aui-kv-pill aui-tone-${tone}" data-tone="${tone}">${renderedVal}</span>`;
                }
            }
            rows.push(`<div class="aui-kv-row"><dt>${esc(key)}</dt><dd>${ddHtml}</dd></div>`);
        }
        else {
            rawCount++;
            rows.push(`<div class="aui-kv-row aui-kv-raw"><dt>·</dt><dd>${mdInline(esc(t))}</dd></div>`);
        }
    }
    if (kvCount < 2 || rawCount > kvCount)
        return null;
    return `<dl class="aui-kv" aria-label="Key-value block">${rows.join('')}</dl>`;
}
function renderChecklistBlock(code) {
    const items = [];
    let matched = 0, doneCount = 0, raw = 0;
    for (const line of code.split('\n')) {
        const t = line.trim();
        if (!t)
            continue;
        let done = false, text = '', ok = false, m;
        if ((m = t.match(/^(?:[-*+]\s+)?\[([ xX])\]\s+(.*)$/))) {
            done = m[1].toLowerCase() === 'x';
            text = m[2];
            ok = true;
        }
        else if ((m = t.match(/^([✓✔✗✘×○◐☐◻◼])\s+(.*)$/))) {
            done = /[✓✔◼]/.test(m[1]);
            text = m[2];
            ok = true;
        }
        if (ok) {
            matched++;
            if (done)
                doneCount++;
            items.push(`<li class="task-item ${done ? 'done' : 'todo'}"><span class="task-box" aria-hidden="true">${done ? '✓' : ''}</span><span>${mdInline(esc(text))}</span></li>`);
        }
        else {
            raw++;
            items.push(`<li class="aui-check-raw">${mdInline(esc(t))}</li>`);
        }
    }
    if (matched < 2 || raw > matched)
        return null;
    const pct = matched ? Math.round((doneCount / matched) * 100) : 0;
    const allDone = matched > 0 && doneCount === matched;
    const barTone = allDone ? 'positive' : 'info';
    const hd = `<div class="aui-checklist-hd"><span class="aui-tag">checklist</span><span class="md-lint ${allDone ? 'lint-ok' : 'lint-warn'}">${doneCount}/${matched} done</span><div class="aui-check-bar aui-tone-${barTone}" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${pct}"><span style="width:${pct}%"></span></div><button type="button" class="aui-check-toggle" data-aui-check-toggle aria-pressed="false">Hide done</button></div>`;
    return `<section class="aui-checklist-wrap" data-tone="${barTone}" aria-label="Checklist">${hd}<ul class="aui-checklist">${items.join('')}</ul></section>`;
}
function renderPipeTableBlock(code) {
    const lines = nonBlankLines(code).map((l) => l.trim());
    if (lines.length < 3)
        return null;
    const sepIdx = lines.findIndex((l) => mdTableSep(l));
    if (sepIdx < 1)
        return null;
    if (sepIdx > 1)
        return null;
    const header = mdTableRow(lines[0]) || [];
    const aligns = mdTableAligns(lines[sepIdx]);
    if (!header.length)
        return null;
    const rows = [];
    for (let i = sepIdx + 1; i < lines.length; i++) {
        if (!lines[i].includes('|'))
            return null;
        const cells = mdTableRow(lines[i]) || [];
        if (cells.length > header.length)
            return null;
        rows.push(cells);
    }
    if (!rows.length)
        return null;
    return mdTableHtml(header, rows, aligns);
}
function renderCsvTableBlock(code) {
    const rows = nonBlankLines(code).map((l) => l.split(',').map((c) => c.trim()));
    if (rows.length < 2 || rows[0].length < 2)
        return null;
    const width = rows[0].length;
    if (rows.some((r) => r.length !== width))
        return null;
    if (!rows.slice(1).some((r) => r.slice(1).some((c) => /^-?\d+(?:\.\d+)?%?$/.test(c))))
        return null;
    return mdTableHtml(rows[0], rows.slice(1));
}
const AUTO_CALLOUTS = {
    note: { label: 'Note', icon: 'i' },
    tip: { label: 'Tip', icon: '✓' },
    important: { label: 'Important', icon: '!' },
    warning: { label: 'Warning', icon: '!' },
    caution: { label: 'Caution', icon: '✕' },
};
const CALLOUT_TONE_MAP = {
    note: 'info',
    tip: 'positive',
    important: 'info',
    warning: 'warning',
    caution: 'critical',
};
const TONE_TO_CALLOUT = {
    neutral: 'note',
    info: 'note',
    positive: 'tip',
    warning: 'warning',
    critical: 'caution',
};
/** Dedicated callout card for blockquotes/alerts (never raw quote prose). */
function renderCalloutCard(code) {
    const rawLines = nonBlankLines(code);
    if (!rawLines.length || !rawLines.every(l => /^\s*>/.test(l)))
        return null;
    const lines = rawLines.map(l => l.replace(/^\s*>\s?/, ''));
    let kind = 'note';
    let explicitKind = false;
    let rest = lines.slice();
    const first = lines[0] || '';
    const alert = first.match(/^\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\]\s*(.*)$/i)
        || first.match(/^(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\s*[:：—-]\s*(.*)$/i)
        || first.match(/^(Note|Tip|Important|Warning|Caution)\s*[:：]\s*(.*)$/);
    if (alert) {
        kind = alert[1].toLowerCase();
        explicitKind = true;
        rest = [alert[2], ...lines.slice(1)].filter((l, i) => i === 0 ? l.trim().length > 0 : true);
        if (!alert[2].trim())
            rest = lines.slice(1);
    }
    const body = rest.join('\n').trim();
    if (!body)
        return null;
    const tone = explicitKind ? (CALLOUT_TONE_MAP[kind] || 'info') : classifyTone(body);
    if (!explicitKind)
        kind = TONE_TO_CALLOUT[tone] || 'note';
    const meta = AUTO_CALLOUTS[kind] || AUTO_CALLOUTS.note;
    return `<aside class="aui-callout aui-callout-${kind}" data-tone="${tone}" role="note">
    <div class="aui-callout-hd"><span class="aui-callout-icon" aria-hidden="true">${meta.icon}</span><span class="aui-callout-title">${meta.label}</span></div>
    <div class="aui-callout-body">${mdBlock(body)}</div>
  </aside>`;
}
function jsonNodeCount(v, budget = 420) {
    if (budget <= 0)
        return 0;
    if (v === null || typeof v !== 'object')
        return 1;
    let n = 1;
    const items = Array.isArray(v) ? v : Object.values(v);
    for (const item of items) {
        n += jsonNodeCount(item, budget - n);
        if (n >= budget)
            return n;
    }
    return n;
}
function renderJsonValue(v) {
    if (v === null)
        return '<span class="jv-val jv-null">null</span>';
    if (typeof v === 'string')
        return `<span class="jv-val jv-str">"${esc(v)}"</span>`;
    if (typeof v === 'number' || typeof v === 'bigint')
        return `<span class="jv-val jv-num">${esc(String(v))}</span>`;
    if (typeof v === 'boolean')
        return `<span class="jv-val jv-bool">${String(v)}</span>`;
    return `<span class="jv-val">${esc(String(v))}</span>`;
}
function renderJsonTree(v, key, depth, isArray) {
    const keyHtml = key ? `<span class="jv-key">${esc(key)}</span><span class="jv-punct">:</span> ` : '';
    if (v === null || typeof v !== 'object') {
        return `<div class="jv-row">${keyHtml}${renderJsonValue(v)}</div>`;
    }
    const entries = isArray
        ? v.map((item, i) => [String(i), item])
        : Object.keys(v).map(k => [k, v[k]]);
    if (!entries.length)
        return `<div class="jv-row">${keyHtml}<span class="jv-punct">${isArray ? '[]' : '{}'}</span></div>`;
    const openAttr = depth <= 1 ? ' open' : '';
    const children = entries.map(([k, val]) => renderJsonTree(val, k, depth + 1, Array.isArray(val))).join('');
    return `<details class="jv-node"${openAttr}><summary>${keyHtml}<span class="jv-brace">${isArray ? '[' : '{'}</span><span class="jv-count">${entries.length} ${isArray ? (entries.length === 1 ? 'item' : 'items') : (entries.length === 1 ? 'key' : 'keys')}</span><span class="jv-brace">${isArray ? ']' : '}'}</span></summary><div class="jv-children">${children}</div></details>`;
}
/** Dedicated interactive JSON viewer: collapsible tree + copy raw; lossless pretty fallback. */
function renderJsonBlock(code, id) {
    let value;
    try {
        value = JSON.parse(String(code).trim());
    }
    catch {
        return null;
    }
    if (jsonNodeCount(value) >= 420)
        return autoCodeFigure(code, 'json', id, 'json');
    const cid = id || ('c' + (++codeSeq));
    codeStore.set(cid, code);
    const isArr = Array.isArray(value);
    const count = isArr ? value.length : (value && typeof value === 'object' ? Object.keys(value).length : 0);
    const meta = value === null || typeof value !== 'object' ? typeof value : `${isArr ? 'array' : 'object'} · ${count} ${isArr ? (count === 1 ? 'item' : 'items') : (count === 1 ? 'key' : 'keys')}`;
    return `<section class="aui-json" aria-label="JSON viewer">
    <div class="aui-json-hd"><span class="aui-json-tag">JSON</span><span class="aui-json-meta">${esc(meta)}</span><div class="spacer"></div><button type="button" class="aui-json-toggle" data-json-toggle aria-pressed="false" title="Expand or collapse all JSON nodes">Collapse</button><button type="button" class="copy-code" data-code="${cid}">Copy</button></div>
    <div class="aui-json-tree">${renderJsonTree(value, '', 0, isArr)}</div>
  </section>`;
}
/**
 * Route a model-predicted label to a lossless renderer. Returns null whenever
 * the structural validator cannot guarantee the source survives intact, so
 * callers always have a safe fallback (markdown or escaped code figure).
 */
function renderAutoUiStructured(code, label, id) {
    switch (label) {
        case 'diff':
            return looksLikeDiffBlock(code) ? autoDiffFigure(code, id, 'diff') : null;
        case 'log':
            return looksLikeLogBlock(code) ? autoLogFigure(code, id, 'log') : null;
        case 'diagram':
            return looksLikeDiagramBlock(code) ? autoDiagramFigure(code, id) : null;
        case 'kv':
            return renderKvBlock(code);
        case 'checklist':
            return renderChecklistBlock(code);
        case 'table':
            return renderPipeTableBlock(code);
        case 'chart-data': {
            const chartHtml = renderChartCard(code);
            if (chartHtml)
                return chartHtml;
            return renderCsvTableBlock(code);
        }
        case 'json':
            return renderJsonBlock(code, id);
        case 'callout':
            return renderCalloutCard(code);
        case 'code':
            return looksLikeCodeBlock(code) ? autoCodeFigure(code, guessCodeLang(code), id) : null;
        case 'trace-noise':
            return looksLikeNoiseBlock(code) ? autoNoiseFigure(code) : null;
        default:
            return null;
    }
}
const TERMINAL_OK_RE = /\b(?:ALL[_-]?PASSED|SUCCEEDED|SUCCESS(?:FUL)?|VERIFIED|HEALTHY|MERGED|LGTM|PASS(?:ED)?|GREEN|DONE|OK)\b|(?:已完成|已合并|已闭环|已修复|已解决|全部通过|完成验收|通过|成功|完成|正常|健康|就绪|无问题)/gi;
const TERMINAL_ERR_RE = /\b(?:ROLLED[_-]?BACK|ROLLBACK|UNHEALTHY|BLOCKED|REJECTED|TIMEOUT|ABORTED|BROKEN|FAIL(?:ED|URE)?|ERROR|RED|NOT\s+(?:OK|PASS(?:ED)?|GREEN|READY|MERGED|DONE))\b|(?:未通过|不通过|未完成|不合格|失败|阻塞|回滚|错误|异常|超时|拒绝|阻断|掉线)/gi;
const TERMINAL_ERR_UPPER_RE = /\bREVIEW\b/g;
/**
 * Sense the terminal state near the end of a block/output: the last few
 * non-empty lines are scanned for a verdict/result token. Green (`ok`) and red
 * (`err`) return only when the terminal actually appears near the end, so
 * mid-body prose about past failures does not colour the ending.
 */
function terminalHitOnLine(line) {
    const clean = line.replace(/^[-*+>]\s*/, '').replace(/\*\*|__|~~/g, '').trim();
    if (!clean)
        return null;
    const inProg = IN_PROGRESS_OR_PARTIAL_RE.exec(clean);
    const scrubbed = stripSubstepCompletionPhrases(stripNegatedFailurePhrases(clean));
    const hits = [];
    for (const m of scrubbed.matchAll(TERMINAL_OK_RE)) {
        if (m.index !== undefined)
            hits.push({ start: m.index, end: m.index + m[0].length, kind: 'ok', token: m[0] });
    }
    for (const m of scrubbed.matchAll(TERMINAL_ERR_RE)) {
        if (m.index !== undefined)
            hits.push({ start: m.index, end: m.index + m[0].length, kind: 'err', token: m[0] });
    }
    for (const m of scrubbed.matchAll(TERMINAL_ERR_UPPER_RE)) {
        if (m.index !== undefined)
            hits.push({ start: m.index, end: m.index + m[0].length, kind: 'err', token: m[0] });
    }
    if (!hits.length) {
        return inProg ? { kind: 'warn', token: inProg[0], line: clean.slice(0, 180) } : null;
    }
    hits.sort((a, b) => a.start - b.start || (b.end - b.start) - (a.end - a.start) || (a.kind === 'err' ? -1 : 1));
    const chosen = [];
    for (const hit of hits) {
        if (chosen.some(c => hit.start < c.end && hit.end > c.start))
            continue;
        chosen.push(hit);
    }
    if (!chosen.length)
        return null;
    const last = chosen[chosen.length - 1];
    // Never paint an explicitly in-progress/partial line green (`ok`).
    if (last.kind === 'ok' && inProg) {
        return { kind: 'warn', token: inProg[0], line: clean.slice(0, 180) };
    }
    return { kind: last.kind, token: last.token, line: clean.slice(0, 180) };
}
/**
 * Sense the semantic terminal state of a block/output. Checks both the closing
 * line AND the block's opening head so an unclosed / in-progress section
 * (e.g. "3. stream-engine-tests — 未闭环，外部执行中 ... 完成干净 configure 并开始编译")
 * can NEVER be falsely painted green (`ok`) by a sub-step phrase.
 */
export function detectTerminalOutcome(raw) {
    const text = sanitizeAutoUiText(raw);
    if (!text.trim())
        return null;
    const lines = text.split('\n').map(l => l.trim())
        .filter(l => l && !/^`{3,}|^~{3,}/.test(l) && !/^\|?[\s:|-]+\|?$/.test(l));
    if (!lines.length)
        return null;
    const first = lines[0];
    const last = lines[lines.length - 1];
    const headInProg = IN_PROGRESS_OR_PARTIAL_RE.exec(first);
    let res = terminalHitOnLine(last);
    if (!res) {
        const closingMeta = /^(?:successor_id|session|notes?|todo_gate|followup|contract|diff|tools?)\b|^[-—]{3,}$|^\*\*?(?:report|generated|报告|生成时间)/i.test(last);
        if (closingMeta && lines.length >= 2)
            res = terminalHitOnLine(lines[lines.length - 2]);
    }
    // Whole-block semantic guard: if the block head declares 未闭环 / 外部执行中 /
    // 仍在执行中, veto any misleading `ok` from a sub-step and surface calm `warn`.
    if (res && res.kind === 'ok' && headInProg) {
        return { kind: 'warn', token: headInProg[0], line: first.slice(0, 180) };
    }
    return res;
}
function wrapTerminalBlock(html, terminal) {
    const ariaState = terminal.kind === 'ok' ? 'success' : terminal.kind === 'warn' ? 'in progress' : 'failure';
    return `<div class="aui-terminal-block" data-terminal="${terminal.kind}" data-terminal-token="${esc(terminal.token)}" tabindex="0" role="group" aria-label="Terminal outcome ${ariaState}: ${esc(terminal.token)}" title="Terminal outcome · ${esc(terminal.token)}">${html}</div>`;
}
function splitLongSentenceGroups(line, maxChars = 260, maxSentences = 3) {
    const trimmed = line.trim();
    if (trimmed.length <= maxChars)
        return [line];
    if (/^(?:#{1,6}\s|[-*+]\s|\d+[.)]\s|>|\||```|~~~|<\/?[a-z])/i.test(trimmed))
        return [line];
    const sentences = [];
    let start = 0;
    const re = /[。！？!?]+|\.(?=\s|$)/g;
    let m;
    while ((m = re.exec(trimmed)) !== null) {
        const end = m.index + m[0].length;
        sentences.push(trimmed.slice(start, end).trim());
        start = end;
    }
    if (start < trimmed.length)
        sentences.push(trimmed.slice(start).trim());
    if (sentences.length <= 1)
        return [line];
    const groups = [];
    let cur = [];
    let curLen = 0;
    for (const sent of sentences) {
        if (cur.length && (cur.length >= maxSentences || curLen + sent.length > maxChars)) {
            groups.push(cur.join(''));
            cur = [];
            curLen = 0;
        }
        cur.push(sent);
        curLen += sent.length;
    }
    if (cur.length)
        groups.push(cur.join(''));
    return groups.map(g => g.trim()).filter(Boolean);
}
/**
 * Long prose gets layered expression instead of one flat wall of text:
 * a lead layer for the first idea, section layers for following paragraphs,
 * and sentence-group paragraphs for very long single lines. All source text is
 * preserved (no clamping or hidden detail).
 */
function renderLayeredProse(text, headings) {
    const chunks = text.split(/\n{2,}/).map(c => c.trim()).filter(Boolean);
    const layers = [];
    let leadUsed = false;
    const pushChunk = (chunk) => {
        const isHeading = /^\s*#{1,6}\s+\S/.test(chunk);
        const cls = !leadUsed && !isHeading ? 'aui-layer aui-layer-lead' : 'aui-layer aui-layer-section';
        if (!leadUsed && !isHeading)
            leadUsed = true;
        layers.push(`<div class="${cls}">${mdBlock(chunk, headings)}</div>`);
    };
    for (const rawChunk of chunks) {
        const lines = rawChunk.split('\n');
        if (lines.length === 1) {
            const groups = splitLongSentenceGroups(lines[0]);
            if (groups.length > 2) {
                const leadCls = !leadUsed ? 'aui-layer aui-layer-lead' : 'aui-layer aui-layer-section';
                if (!leadUsed)
                    leadUsed = true;
                layers.push(`<div class="${leadCls}">${mdBlock(groups[0], headings)}</div>`);
                for (const group of groups.slice(1)) {
                    layers.push(`<div class="aui-layer aui-layer-point">${mdBlock(group, headings)}</div>`);
                }
                continue;
            }
        }
        pushChunk(rawChunk);
    }
    if (layers.length < 2)
        return '';
    const terminal = detectTerminalOutcome(text);
    if (terminal) {
        const li = layers.length - 1;
        layers[li] = layers[li].replace(/^<div class="([^"]*)"/, (_m, cls) => `<div class="${cls} aui-layer-terminal aui-terminal-${terminal.kind}" data-terminal="${terminal.kind}" data-terminal-token="${esc(terminal.token)}"`);
    }
    return `<section class="aui-prose-layered" data-aui-layers="${layers.length}" aria-label="Layered prose">${layers.join('')}</section>`;
}
/** Find a standalone relay-phases JSON object in prose (brace at a line start,
 * closing brace at a line end) and return the surrounding text. */
function extractBarePhasePayload(text) {
    const lineStartRe = /(^|\n)[ \t]*\{/g;
    let m;
    while ((m = lineStartRe.exec(text))) {
        const braceIdx = m.index + m[0].length - 1;
        const beforeLine = text.slice(0, m.index + m[1].length).trimEnd();
        const prevNl = beforeLine.lastIndexOf('\n');
        const prevLine = (prevNl >= 0 ? beforeLine.slice(prevNl + 1) : beforeLine).trim();
        if (prevLine && /(?:[\[{,]$|^\{?\s*"[^"]+"\s*:\s*$)/.test(prevLine))
            continue;
        let depth = 0;
        let inStr = false;
        let escaped = false;
        let end = -1;
        for (let i = braceIdx; i < text.length; i++) {
            const ch = text[i];
            if (inStr) {
                if (escaped) {
                    escaped = false;
                    continue;
                }
                if (ch === '\\') {
                    escaped = true;
                    continue;
                }
                if (ch === '"')
                    inStr = false;
                continue;
            }
            if (ch === '"') {
                inStr = true;
                continue;
            }
            if (ch === '{')
                depth++;
            else if (ch === '}') {
                depth--;
                if (depth === 0) {
                    end = i;
                    break;
                }
            }
        }
        if (end < 0)
            continue;
        const nl = text.indexOf('\n', end + 1);
        const lineEnd = nl < 0 ? text.length : nl;
        if (text.slice(end + 1, lineEnd).trim() !== '')
            continue;
        const json = text.slice(braceIdx, end + 1);
        if (isPhaseTimelinePayload(json)) {
            return { before: text.slice(0, braceIdx), json, after: text.slice(end + 1) };
        }
    }
    return null;
}
function renderProseSegment(seg, headings) {
    const text = String(seg ?? '').trim();
    if (!text)
        return '';
    // Auto-UI enhancement: a bare relay-phases JSON payload (no fence) routes to
    // the phase timeline instead of the generic JSON tree, splitting surrounding
    // prose recursively so multiple payloads and long prose both render.
    const embedded = extractBarePhasePayload(text);
    if (embedded) {
        const phaseHtml = renderPhaseTimeline(embedded.json);
        if (phaseHtml) {
            reportAutoUiBlock(classifyAutoUiBlock(embedded.json), false);
            const before = embedded.before.trim();
            const after = embedded.after.trim();
            return (before ? renderProseSegment(before, headings) : '') + phaseHtml +
                (after ? renderProseSegment(after, headings) : '');
        }
    }
    const lineCount = nonBlankLines(text).length;
    const chunks = text.split(/\n{2,}/).map((c) => c.trim()).filter(Boolean);
    const whole = classifyAutoUiBlock(text);
    const wholeMin = AUTO_UI_PROSE_MIN[whole.label];
    const longestChunk = chunks.reduce((m, c) => Math.max(m, c.length), 0);
    const terminal = detectTerminalOutcome(text);
    const sentenceCount = (text.match(/[。！？!?]+|\.\s/g) || []).length;
    const longProse = text.length >= 300 || chunks.length >= 4 || longestChunk >= 240 ||
        (sentenceCount >= 5 && text.length >= 160) || lineCount >= 10;
    if (longProse && !AUTO_UI_STRUCTURAL.has(whole.label)) {
        const layered = renderLayeredProse(text, headings);
        if (layered)
            return layered;
    }
    let wholeAllowed = true;
    if (chunks.length > 1) {
        // Mixed blocks: only take the whole-segment shortcut when every chunk is
        // the same structural type (e.g. loose checklist/table blocks). A callout
        // next to a checklist must render as its own surface, never swallow siblings.
        const wholeMinCheck = AUTO_UI_PROSE_MIN[whole.label];
        wholeAllowed = AUTO_UI_STRUCTURAL.has(whole.label) && wholeMinCheck !== undefined &&
            chunks.every(chunk => {
                const p = classifyAutoUiBlock(chunk);
                return p.label === whole.label && p.confidence >= wholeMinCheck;
            });
    }
    if (wholeAllowed && AUTO_UI_STRUCTURAL.has(whole.label) && wholeMin !== undefined && whole.confidence >= wholeMin) {
        const auto = renderAutoUiStructured(text, whole.label);
        reportAutoUiBlock(whole, !auto);
        if (auto)
            return terminal ? wrapTerminalBlock(auto, terminal) : auto;
    }
    else {
        reportAutoUiBlock(whole, false);
    }
    if (chunks.length === 1) {
        const base = mdBlock(text, headings);
        return terminal ? wrapTerminalBlock(base, terminal) : base;
    }
    let out = '';
    let buf = [];
    const flush = () => {
        if (buf.length) {
            out += mdBlock(buf.join('\n\n'), headings);
            buf = [];
        }
    };
    for (let ci = 0; ci < chunks.length; ci++) {
        const rawChunk = chunks[ci];
        const chunk = rawChunk.trim();
        if (!chunk)
            continue;
        const isLast = ci === chunks.length - 1;
        const pred = classifyAutoUiBlock(chunk);
        const minConf = AUTO_UI_PROSE_MIN[pred.label];
        if (AUTO_UI_STRUCTURAL.has(pred.label) && minConf !== undefined && pred.confidence >= minConf) {
            const auto = renderAutoUiStructured(chunk, pred.label);
            reportAutoUiBlock(pred, !auto);
            if (auto) {
                flush();
                out += (isLast && terminal) ? wrapTerminalBlock(auto, terminal) : auto;
                continue;
            }
        }
        else {
            reportAutoUiBlock(pred, false);
        }
        if (isLast && terminal) {
            flush();
            out += wrapTerminalBlock(mdBlock(chunk, headings), terminal);
            continue;
        }
        buf.push(chunk);
    }
    flush();
    return out;
}
function isAsciiDiagram(lang, code) {
    if (lang && !/^(text|ascii|diagram|txt)$/i.test(lang))
        return false;
    return /\+---+\+/.test(code) || (/[|┌┐└┘├┤]/.test(code) && /[-─]{3,}/.test(code));
}
const RECEIPT_KEYS = new Set([
    'docs_read',
    'anchor_results',
    'ambiguities',
    'changed_artifacts',
    'verification_evidence',
    'successor_id',
    'residual',
    'risks',
    'next_steps',
]);
function renderReceiptCard(code, codeId) {
    const rows = [];
    for (const raw of code.split('\n')) {
        const t = raw.trim();
        if (!t)
            continue;
        const m = t.match(/^([a-z][a-z0-9_]+):\s*(.*)$/);
        if (!m || !RECEIPT_KEYS.has(m[1]))
            return null;
        rows.push({ key: m[1], val: m[2].trim() });
    }
    if (rows.length < 3)
        return null;
    const body = rows.map(({ key, val }) => {
        const label = key.replace(/_/g, ' ');
        let valHtml;
        if (key === 'successor_id') {
            const isNone = /^(none|null|-|n\/a)$/i.test(val);
            valHtml = `<span class="receipt-badge ${isNone ? 'ok' : 'warn'}">${esc(val || 'none')}</span>`;
        }
        else if (key === 'changed_artifacts' || key === 'docs_read') {
            const parts = val.split(/[;,]\s*/).filter(Boolean);
            valHtml = parts.map(p => {
                const clean = p.trim();
                const isMdDoc = /^(?:[A-Za-z0-9_.-]+\/)*[A-Za-z0-9_.-]+\.md$/.test(clean) && !clean.includes('..');
                if (isMdDoc) {
                    return `<button type="button" class="md-doc-chip" data-open-md-path="${esc(clean)}" title="Open rendered Markdown: ${esc(clean)}">${esc(clean)}</button>`;
                }
                const isPath = /^[\w.~/*-]+$/.test(clean) && (clean.includes('/') || /\.[A-Za-z0-9]{1,6}$/.test(clean));
                return isPath
                    ? `<code class="path" data-copy-path="${esc(clean)}" title="Click to copy path">${esc(clean)}</code>`
                    : mdInline(esc(clean));
            }).join(' ');
        }
        else {
            valHtml = mdInline(esc(val));
        }
        return `<div class="receipt-row"><dt>${esc(label)}</dt><dd>${valHtml}</dd></div>`;
    }).join('');
    return `<section class="md-receipt" aria-label="Report receipt"><div class="receipt-hd"><span class="receipt-tag">receipt</span><span class="receipt-count">${rows.length} fields</span><div class="spacer"></div><button type="button" class="copy-code" data-code="${codeId}">Copy</button></div><dl class="receipt-dl">${body}</dl></section>`;
}
export function extractMdPaths(raw) {
    const seen = new Set();
    const out = [];
    const text = String(raw ?? '');
    const re = /(?:^|[\s`'"(,;])((?:[A-Za-z0-9_.-]+\/)+[A-Za-z0-9_.-]+\.md)\b/g;
    let m;
    while ((m = re.exec(text)) !== null) {
        const p = m[1];
        if (seen.has(p))
            continue;
        seen.add(p);
        out.push(p);
    }
    return out;
}
function renderDispatchCard(code) {
    let to = '', kind = 'task';
    const bodyLines = [];
    for (const line of code.split('\n')) {
        const t = line.trim();
        if (t.startsWith('to:'))
            to = t.slice(3).trim();
        else if (t.startsWith('kind:'))
            kind = t.slice(5).trim();
        else if (t.startsWith('body:'))
            bodyLines.push(t.slice(5).trim());
        else if (bodyLines.length || t)
            bodyLines.push(line);
    }
    const body = bodyLines.join('\n').trim();
    const targetClean = to.replace(/^@/, '');
    return `<blockquote class="dispatch-card" data-dispatch-to="${esc(targetClean)}" data-dispatch-kind="${esc(kind)}">`
        + `<div class="dispatch-head"><span class="dispatch-dir">↗</span><span class="dispatch-tag">delegate</span>`
        + `${to ? `<span class="mention" data-m="${esc(to)}">${esc(to)}</span>` : ''}`
        + `<span class="kind">${esc(kind)}</span><span class="dispatch-state" data-duplex-badge></span></div>`
        + `${body ? `<div class="dispatch-body">${mdBlock(body)}</div>` : ''}`
        + `<div class="dispatch-duplex" data-duplex-foot hidden></div></blockquote>`;
}
function renderAskCard(code) {
    let question = '';
    const options = [];
    for (const raw of code.split('\n')) {
        const t = raw.trim();
        if (!t)
            continue;
        if (/^(question|ask|prompt):/i.test(t)) {
            question = t.replace(/^(question|ask|prompt):/i, '').trim();
        }
        else if (/^[-*]\s+/.test(t)) {
            options.push(t.replace(/^[-*]\s+/, '').trim());
        }
        else if (!question) {
            question = t;
        }
    }
    const btns = options.map(opt => `<button type="button" class="ask-opt" data-ask-reply="${esc(opt)}">${esc(opt)}</button>`).join('');
    return `<div class="ask-card"><div class="ask-head"><span class="ask-tag">decision needed</span></div>` +
        (question ? `<div class="ask-q">${mdInline(question)}</div>` : '') +
        (btns ? `<div class="ask-opts">${btns}</div>` : '') +
        `</div>`;
}
function intralineDiff(oldLine, newLine) {
    if (oldLine.length > 400 || newLine.length > 400)
        return [esc(oldLine), esc(newLine)];
    const a = oldLine.slice(1), b = newLine.slice(1);
    let p = 0;
    while (p < a.length && p < b.length && a[p] === b[p])
        p++;
    let s = 0;
    while (s < a.length - p && s < b.length - p && a[a.length - 1 - s] === b[b.length - 1 - s])
        s++;
    const aMid = a.slice(p, a.length - s);
    const bMid = b.slice(p, b.length - s);
    if (!aMid && !bMid)
        return [esc(oldLine), esc(newLine)];
    if (p === 0 && s === 0)
        return [esc(oldLine), esc(newLine)];
    const aHtml = esc(oldLine[0]) + esc(a.slice(0, p)) + (aMid ? `<mark class="diff-word del">${esc(aMid)}</mark>` : '') + esc(a.slice(a.length - s));
    const bHtml = esc(newLine[0]) + esc(b.slice(0, p)) + (bMid ? `<mark class="diff-word add">${esc(bMid)}</mark>` : '') + esc(b.slice(b.length - s));
    return [aHtml, bHtml];
}
export function renderDiff(code) {
    const lines = code.split('\n');
    let adds = 0, dels = 0;
    let oldLn = null, newLn = null;
    const rows = [];
    for (let i = 0; i < lines.length; i++) {
        const line = lines[i];
        if (/^(diff --git |index |new file mode |deleted file mode |similarity index |rename from |rename to )/.test(line)
            || /^\+{3}/.test(line) || /^-{3}/.test(line)) {
            rows.push(`<div class="diff-row diff-file"><span class="diff-ln"></span><span class="diff-ln"></span><span class="diff-code">${esc(line)}</span></div>`);
            continue;
        }
        const hm = line.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/);
        if (hm) {
            oldLn = Number(hm[1]);
            newLn = Number(hm[2]);
            rows.push(`<div class="diff-row diff-hunk"><span class="diff-ln">…</span><span class="diff-ln">…</span><span class="diff-code">${esc(line)}</span></div>`);
            continue;
        }
        if (line.startsWith('-') && i + 1 < lines.length && lines[i + 1].startsWith('+')
            && !lines[i + 1].startsWith('+++') && !line.startsWith('---')) {
            const [delHtml, addHtml] = intralineDiff(line, lines[i + 1]);
            dels++;
            adds++;
            const o = oldLn !== null ? String(oldLn++) : '';
            const n = newLn !== null ? String(newLn++) : '';
            rows.push(`<div class="diff-row diff-del"><span class="diff-ln">${o}</span><span class="diff-ln"></span><span class="diff-code">${delHtml}</span></div>`);
            rows.push(`<div class="diff-row diff-add"><span class="diff-ln"></span><span class="diff-ln">${n}</span><span class="diff-code">${addHtml}</span></div>`);
            i++;
            continue;
        }
        if (line.startsWith('+')) {
            adds++;
            const n = newLn !== null ? String(newLn++) : '';
            rows.push(`<div class="diff-row diff-add"><span class="diff-ln"></span><span class="diff-ln">${n}</span><span class="diff-code">${esc(line)}</span></div>`);
        }
        else if (line.startsWith('-')) {
            dels++;
            const o = oldLn !== null ? String(oldLn++) : '';
            rows.push(`<div class="diff-row diff-del"><span class="diff-ln">${o}</span><span class="diff-ln"></span><span class="diff-code">${esc(line)}</span></div>`);
        }
        else {
            const o = oldLn !== null ? String(oldLn++) : '';
            const n = newLn !== null ? String(newLn++) : '';
            rows.push(`<div class="diff-row diff-ctx"><span class="diff-ln">${o}</span><span class="diff-ln">${n}</span><span class="diff-code">${esc(line)}</span></div>`);
        }
    }
    return { html: `<div class="diff-table">${rows.join('')}</div>`, adds, dels };
}
const LANG_KEYWORDS = {
    c: new Set(['if', 'else', 'for', 'while', 'do', 'switch', 'case', 'default', 'break', 'continue', 'return', 'struct', 'union', 'enum', 'typedef', 'static', 'const', 'constexpr', 'consteval', 'extern', 'inline', 'sizeof', 'void', 'int', 'long', 'short', 'char', 'unsigned', 'signed', 'float', 'double', 'bool', 'true', 'false', 'NULL', 'nullptr', 'auto', 'class', 'namespace', 'template', 'typename', 'public', 'private', 'protected', 'virtual', 'override', 'final', 'noexcept', 'using', 'new', 'delete', 'concept', 'requires', 'co_await', 'co_yield', 'co_return', 'include', 'define']),
    rust: new Set(['fn', 'let', 'mut', 'const', 'static', 'pub', 'use', 'mod', 'struct', 'enum', 'trait', 'impl', 'where', 'for', 'in', 'while', 'loop', 'if', 'else', 'match', 'return', 'break', 'continue', 'async', 'await', 'move', 'ref', 'type', 'as', 'unsafe', 'extern', 'crate', 'super', 'self', 'Self', 'true', 'false', 'Some', 'None', 'Ok', 'Err']),
    js: new Set(['const', 'let', 'var', 'function', 'return', 'if', 'else', 'for', 'while', 'do', 'switch', 'case', 'default', 'break', 'continue', 'new', 'class', 'extends', 'import', 'export', 'from', 'as', 'try', 'catch', 'finally', 'throw', 'async', 'await', 'typeof', 'instanceof', 'in', 'of', 'true', 'false', 'null', 'undefined', 'interface', 'type', 'enum', 'implements', 'public', 'private', 'readonly']),
    py: new Set(['def', 'class', 'return', 'if', 'elif', 'else', 'for', 'while', 'break', 'continue', 'pass', 'import', 'from', 'as', 'try', 'except', 'finally', 'raise', 'with', 'yield', 'lambda', 'and', 'or', 'not', 'in', 'is', 'True', 'False', 'None', 'async', 'await', 'global', 'nonlocal']),
    sh: new Set(['if', 'then', 'elif', 'else', 'fi', 'for', 'in', 'do', 'done', 'while', 'until', 'case', 'esac', 'function', 'return', 'exit', 'export', 'local', 'set', 'unset', 'echo', 'printf', 'cd', 'ls', 'grep', 'rg', 'sed', 'awk', 'curl', 'ssh', 'scp', 'git', 'make', 'cargo', 'npm', 'systemctl', 'timeout', 'true', 'false']),
    sql: new Set(['SELECT', 'FROM', 'WHERE', 'INSERT', 'INTO', 'VALUES', 'UPDATE', 'SET', 'DELETE', 'CREATE', 'TABLE', 'DROP', 'ALTER', 'INDEX', 'JOIN', 'LEFT', 'RIGHT', 'INNER', 'OUTER', 'ON', 'GROUP', 'BY', 'ORDER', 'HAVING', 'LIMIT', 'OFFSET', 'AS', 'AND', 'OR', 'NOT', 'NULL', 'IS', 'IN', 'EXISTS', 'DISTINCT', 'COUNT', 'SUM', 'AVG', 'MIN', 'MAX', 'UNION', 'ALL', 'CASE', 'WHEN', 'THEN', 'ELSE', 'END']),
    go: new Set(['package', 'import', 'func', 'var', 'const', 'type', 'struct', 'interface', 'map', 'chan', 'go', 'defer', 'return', 'if', 'else', 'for', 'range', 'switch', 'case', 'default', 'select', 'break', 'continue', 'fallthrough', 'true', 'false', 'nil', 'make', 'new', 'len', 'cap', 'append']),
    tla: new Set(['MODULE', 'EXTENDS', 'VARIABLES', 'VARIABLE', 'CONSTANTS', 'CONSTANT', 'ASSUME', 'THEOREM', 'LEMMA', 'PROPOSITION', 'COROLLARY', 'PROOF', 'QED', 'BY', 'DEF', 'DEFS', 'LET', 'IN', 'IF', 'THEN', 'ELSE', 'CASE', 'OTHER', 'CHOOSE', 'EXCEPT', 'UNCHANGED', 'ENABLED', 'DOMAIN', 'SUBSET', 'UNION', 'TRUE', 'FALSE', 'Init', 'Next', 'Spec', 'Invariant', 'Liveness', 'Fairness', 'WF', 'SF']),
};
function normLang(lang) {
    const l = lang.toLowerCase();
    if (/^(ts|tsx|js|jsx|mjs|cjs|typescript|javascript)$/.test(l))
        return 'js';
    if (/^(rs|rust)$/.test(l))
        return 'rust';
    if (/^(c|h|cc|cpp|cxx|hpp|c\+\+|zig)$/.test(l))
        return 'c';
    if (/^(py|python)$/.test(l))
        return 'py';
    if (/^(sh|bash|zsh|shell|console)$/.test(l))
        return 'sh';
    if (/^(sql|postgres|sqlite)$/.test(l))
        return 'sql';
    if (/^(go|golang)$/.test(l))
        return 'go';
    if (/^(tla|tla\+|tlaplus)$/.test(l))
        return 'tla';
    if (/^(json|jsonc)$/.test(l))
        return 'json';
    if (/^(yaml|yml|toml|ini|conf)$/.test(l))
        return 'kv';
    if (/^(log|lint|ci|output|diag|diagnostics)$/.test(l))
        return 'log';
    return '';
}
function classifyLogLine(line) {
    if (/(?:^|\b)(?:error(?:\[[A-Z0-9]+\])?:|ERROR\b|FATAL\b|PANIC\b|FAIL(?:ED)?\b|exit=[1-9]\d*|exit code [1-9]\d*|assertion failed)|^\s*[✗✘✖]\s/i.test(line))
        return 'err';
    if (/(?:^|\b)(?:warning(?:\[[^\]]+\])?:|WARN(?:ING)?\b|SKIP(?:PED)?\b|FLAKY\b|DEPRECATED\b|TODO\b|FIXME\b)/i.test(line))
        return 'warn';
    if (/(?:^|\b)(?:PASS(?:ED)?\b|OK\b|0 errors\b|exit=0\b|exit code 0\b|test result: ok)|^\s*[✓✔]\s/i.test(line))
        return 'ok';
    if (/^\s*(?:-->|info:|INFO\b|NOTE\b|note:|help:|hint:)/i.test(line))
        return 'info';
    return '';
}
function isLintOrLogBlock(lang, code) {
    if (/^(log|lint|ci|output|diag|diagnostics)$/i.test(lang))
        return true;
    if (lang && !/^(text|txt)$/i.test(lang))
        return false;
    let hits = 0;
    for (const line of code.split('\n').slice(0, 80)) {
        const cls = classifyLogLine(line);
        if (cls === 'err' || cls === 'warn' || cls === 'ok')
            hits++;
        if (hits >= 2)
            return true;
    }
    return false;
}
function renderLogBlock(code) {
    let errs = 0, warns = 0, oks = 0;
    const rows = code.split('\n').map(line => {
        const cls = classifyLogLine(line);
        if (cls === 'err')
            errs++;
        else if (cls === 'warn')
            warns++;
        else if (cls === 'ok')
            oks++;
        let inner = esc(line);
        // Highlight file:line(:col) references inside diagnostic lines.
        inner = inner.replace(/(\b[\w./-]+\.(?:rs|ts|tsx|js|mjs|py|c|cc|cpp|h|hpp|go|sql|tla|md|json|toml|ya?ml):(\d+)(?::\d+)?)/g, '<span class="tok-key">$1</span>');
        // Highlight key lint severity keywords.
        inner = inner.replace(/\b(ERROR|FATAL|FAIL|FAILED|PANIC|error(?:\[[A-Z0-9]+\])?)\b/g, '<span class="log-tok-err">$1</span>');
        inner = inner.replace(/\b(WARN|WARNING|SKIP|SKIPPED|FLAKY|warning)\b/g, '<span class="log-tok-warn">$1</span>');
        inner = inner.replace(/\b(PASS|PASSED|OK|ok)\b/g, '<span class="log-tok-ok">$1</span>');
        return `<div class="log-line${cls ? ' log-' + cls : ''}">${inner || ' '}</div>`;
    });
    return { html: `<div class="log-lines">${rows.join('')}</div>`, errs, warns, oks };
}
function highlightCode(code, lang) {
    const kind = normLang(lang);
    if (!kind || code.length > 24000)
        return esc(code);
    if (kind === 'json') {
        return esc(code).replace(/(&quot;(?:\\.|[^&]|&(?!quot;))*?&quot;)(\s*:)?|\b(true|false|null)\b|(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)/g, (m, str, colon, lit, num) => {
            if (str)
                return colon ? `<span class="tok-key">${str}</span>${colon}` : `<span class="tok-str">${str}</span>`;
            if (lit)
                return `<span class="tok-kw">${lit}</span>`;
            if (num)
                return `<span class="tok-num">${num}</span>`;
            return m;
        });
    }
    if (kind === 'kv') {
        return code.split('\n').map(line => {
            const sec = line.match(/^(\s*)(\[[^\]\n]+\])(.*)$/);
            if (sec)
                return `${esc(sec[1])}<span class="tok-ty">${esc(sec[2])}</span>${esc(sec[3])}`;
            const kv = line.match(/^(\s*-?\s*)([A-Za-z0-9_.-]+)(\s*[:=]\s*)(.*)$/);
            if (kv) {
                const val = kv[4];
                let vHtml = esc(val);
                if (/^#/.test(val.trim()))
                    vHtml = `<span class="tok-com">${esc(val)}</span>`;
                else if (/^(true|false|null|yes|no)$/i.test(val.trim()))
                    vHtml = `<span class="tok-kw">${esc(val)}</span>`;
                else if (/^-?\d+(?:\.\d+)?$/.test(val.trim()))
                    vHtml = `<span class="tok-num">${esc(val)}</span>`;
                else if (/^["'].*["']$/.test(val.trim()))
                    vHtml = `<span class="tok-str">${esc(val)}</span>`;
                return `${esc(kv[1])}<span class="tok-key">${esc(kv[2])}</span>${esc(kv[3])}${vHtml}`;
            }
            if (/^\s*#/.test(line))
                return `<span class="tok-com">${esc(line)}</span>`;
            return esc(line);
        }).join('\n');
    }
    const kw = LANG_KEYWORDS[kind];
    const tokenRe = kind === 'sh' || kind === 'py'
        ? /(#[^\n]*|\$\{[A-Za-z0-9_:-]+\}|\$[A-Za-z_][A-Za-z0-9_]*|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|\b\d+(?:\.\d+)?\b|\b[A-Za-z_][A-Za-z0-9_-]*\b)/g
        : kind === 'tla'
            ? /(\\\*[^\n]*|\(\*[\s\S]*?\*\)|"(?:\\.|[^"\\])*"|\\(?:in|notin|subseteq|union|cap|cup|forall|exists|A|E)\b|\/\\|\\\/|=>|~>|\[\]|<>|==|:=|\b\d+\b|\b[A-Za-z_][A-Za-z0-9_]*\b)/g
            : /(\/\/[^\n]*|\/\*[\s\S]*?\*\/|--[^\n]*|^\s*#[a-z]+|#\[[^\]]+\]|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`|\b0x[0-9a-fA-F]+\b|\b\d+(?:\.\d+)?\b|\b[A-Za-z_][A-Za-z0-9_]*!?)/gm;
    let out = '';
    let last = 0;
    let m;
    while ((m = tokenRe.exec(code)) !== null) {
        out += esc(code.slice(last, m.index));
        const tok = m[0];
        if (tok.startsWith('//') || tok.startsWith('/*') || tok.startsWith('\\*') || tok.startsWith('(*') || (tok.startsWith('#') && (kind === 'sh' || kind === 'py')) || (tok.startsWith('--') && kind === 'sql')) {
            out += `<span class="tok-com">${esc(tok)}</span>`;
        }
        else if (kind === 'sh' && tok.startsWith('$')) {
            out += `<span class="tok-var">${esc(tok)}</span>`;
        }
        else if (kind === 'c' && /^\s*#[a-z]+/.test(tok)) {
            out += `<span class="tok-kw">${esc(tok)}</span>`;
        }
        else if (kind === 'rust' && (tok.startsWith('#[') || tok.endsWith('!'))) {
            out += `<span class="tok-mac">${esc(tok)}</span>`;
        }
        else if (kind === 'tla' && (/^(\\|\/\\|\\\/|=>|~>|\[\]|<>|==|:=)/.test(tok))) {
            out += `<span class="tok-op">${esc(tok)}</span>`;
        }
        else if (tok[0] === '"' || tok[0] === '\'' || tok[0] === '`') {
            out += `<span class="tok-str">${esc(tok)}</span>`;
        }
        else if (/^\d|^0x/i.test(tok)) {
            out += `<span class="tok-num">${esc(tok)}</span>`;
        }
        else if (kw && (kw.has(tok) || (kind === 'sql' && kw.has(tok.toUpperCase())))) {
            out += `<span class="tok-kw">${esc(tok)}</span>`;
        }
        else if (/^[A-Z][A-Za-z0-9_]+$/.test(tok) && kind !== 'sql') {
            out += `<span class="tok-ty">${esc(tok)}</span>`;
        }
        else {
            out += esc(tok);
        }
        last = m.index + tok.length;
    }
    out += esc(code.slice(last));
    return out;
}
function splitFrontmatter(raw) {
    const m = raw.match(/^---\r?\n([\s\S]{1,4000}?)\r?\n---\r?\n/);
    if (!m)
        return { fmHtml: '', rest: raw };
    const rows = [];
    for (const line of m[1].split(/\r?\n/)) {
        const kv = line.match(/^([A-Za-z0-9_-]+):\s*(.*)$/);
        if (kv && kv[2].trim())
            rows.push({ k: kv[1], v: kv[2].trim() });
    }
    if (!rows.length)
        return { fmHtml: '', rest: raw };
    const pills = rows.slice(0, 10).map(({ k, v }) => `<span class="fm-pill"><span class="fm-k">${esc(k)}</span><span class="fm-v">${esc(v)}</span></span>`).join('');
    return { fmHtml: `<div class="md-frontmatter" aria-label="Document metadata">${pills}</div>`, rest: raw.slice(m[0].length) };
}
/**
 * Collapse excessive intermediate `---`-separated progress commentary turns
 * (e.g. legacy multi-turn transcripts with 10-30 status blurbs before the final
 * report) into a single collapsed `<details>` while keeping the substantive
 * final conclusion intact and uncluttered.
 */
function collapseIntermediateTurns(raw) {
    // Split only on standalone `---` lines outside fenced code blocks.
    const segments = [];
    let cur = [];
    let inFence = false;
    for (const line of raw.split('\n')) {
        if (/^\s*```/.test(line))
            inFence = !inFence;
        if (!inFence && /^\s*---\s*$/.test(line)) {
            segments.push(cur.join('\n').trim());
            cur = [];
        }
        else {
            cur.push(line);
        }
    }
    segments.push(cur.join('\n').trim());
    const nonEmpty = segments.filter(Boolean);
    if (nonEmpty.length < 5)
        return { preludeHtml: '', mainMd: raw };
    // Find the last substantive segment (structured report / >= 350 chars / contains chart or list).
    let mainIdx = nonEmpty.length - 1;
    for (let i = nonEmpty.length - 1; i >= 0; i--) {
        const s = nonEmpty[i];
        if (s.length >= 350 || /```(?:relay-chart|relay-phases)|\*\*已完成\*\*|^#{1,3}\s+/m.test(s)) {
            mainIdx = i;
            break;
        }
    }
    if (mainIdx < 3)
        return { preludeHtml: '', mainMd: raw };
    const earlier = nonEmpty.slice(0, mainIdx);
    // Only collapse when earlier turns are short progress blurbs (median < 320 chars), never structured doc sections.
    const hasDocHeading = earlier.some(s => /^#{1,3}\s+/m.test(s));
    if (hasDocHeading)
        return { preludeHtml: '', mainMd: raw };
    const avgLen = earlier.reduce((n, s) => n + s.length, 0) / earlier.length;
    if (avgLen > 360)
        return { preludeHtml: '', mainMd: raw };
    const kept = nonEmpty.slice(mainIdx).join('\n\n---\n\n');
    const preludeHtml = `<details class="md-details"><summary>${earlier.length} earlier turn notes</summary><div class="md-details-body">${earlier.map(s => `<p>${mdInline(esc(s))}</p>`).join('')}</div></details>`;
    return { preludeHtml, mainMd: kept };
}
/**
 * Undo the escaping the renderer applies to prose so the lint sees the text a
 * reader sees (`-&gt;` back to `->`).
 */
function decodeLintEntities(s) {
    return s.replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/&amp;/g, '&');
}
/**
 * Automated Markdown + embedded interactive chart HTML lint gate.
 * Returns a list of rendering violations (empty array = pass).
 */
export function lintRenderedMarkdown(html) {
    const errs = [];
    if (/<script\b/i.test(html))
        errs.push('unescaped <script> tag');
    if (/<[^>]*<[^>]*>/.test(html))
        errs.push('malformed nested HTML tag');
    for (const tag of ['code', 'strong', 'em', 'figure', 'table']) {
        const opens = (html.match(new RegExp(`<${tag}(?:\\s|>)`, 'g')) || []).length;
        const closes = (html.match(new RegExp(`</${tag}>`, 'g')) || []).length;
        if (opens !== closes)
            errs.push(`unbalanced <${tag}> tags (${opens} open vs ${closes} close)`);
    }
    const svgs = html.match(/<svg\b[^>]*class="rc-svg"[\s\S]*?<\/svg>/g) || [];
    for (const svg of svgs) {
        for (const e of lintChartSvg(svg))
            errs.push('chart: ' + e);
    }
    const headingMatches = html.matchAll(/<h([1-6])[^>]*>([\s\S]*?)<\/h\1>/g);
    for (const hm of headingMatches) {
        const plain = hm[2].replace(/<button[\s\S]*?<\/button>/g, '').replace(/<[^>]+>/g, '').trim();
        if (plain.length > 140)
            errs.push(`oversized heading <h${hm[1]}> (${plain.length} chars)`);
        if (/\s+#{2,6}\s+|\|\s*---/.test(plain))
            errs.push(`flattened markdown block inside <h${hm[1]}>`);
    }
    const withoutCode = html.replace(/<pre\b[\s\S]*?<\/pre>/gi, '');
    if (/\{&quot;v&quot;:\s*1\b[^<]{0,160}&quot;narrative&quot;\s*:/.test(withoutCode)) {
        errs.push('leaked raw report JSON envelope in rendered HTML');
    }
    const paraMatches = withoutCode.matchAll(/<p\b[^>]*>([\s\S]*?)<\/p>/gi);
    for (const pm of paraMatches) {
        const plain = pm[1].replace(/<[^>]+>/g, '');
        if (/\|\s*:?-{3,}:?(?:\s*\|\s*:?-{3,}:?)*\s*\|/.test(plain)) {
            errs.push('flattened markdown table inside <p>');
        }
    }
    // Structured notes must never leak as raw prose: `escalating review -> @x`
    // and `dispatched @x (depth N, …)` have to become pills (#35562).
    for (const block of [...withoutCode.matchAll(/<p\b[^>]*>([\s\S]*?)<\/p>/gi), ...withoutCode.matchAll(/<li\b[^>]*>([\s\S]*?)<\/li>/gi)]) {
        const plain = decodeLintEntities(block[1].replace(/<[^>]+>/g, ''));
        for (const line of plain.split('\n')) {
            const hit = splitDirectiveLine(line);
            if (hit) {
                errs.push(`unrendered relay directive in prose (expected meta-pill): ${line.trim().slice(0, 80)}`);
                break;
            }
        }
    }
    const codeMatches = html.matchAll(/<pre\b[^>]*><code\b[^>]*>([\s\S]*?)<\/code><\/pre>/gi);
    for (const cm of codeMatches) {
        const plain = cm[1].replace(/<[^>]+>/g, '').trim();
        if (/^relay-(?:contract|dispatch|approve|ask|decision|chart|phases)\s+/i.test(plain)) {
            errs.push('flattened relay directive leaked into raw code block');
        }
    }
    return errs;
}
function renderApproveGateHtml(item, agent = '', placeholder = '') {
    const ph = placeholder || '输入约束条件（如：隔离端口、独立目录、指定机器、低峰窗口）…';
    return `<div class="ap-gate" data-approve-gate data-approve-item="${esc(item)}"${agent ? ` data-approve-agent="${esc(agent)}"` : ''}>
    <div class="ap-actions">
      <button type="button" class="ap-btn ap-ok" data-ap-act="approve">✓ 批准并继续</button>
      <button type="button" class="ap-btn ap-cond" data-ap-act="constrain">⚙ 附条件批准</button>
      <button type="button" class="ap-btn ap-no" data-ap-act="reject">✕ 拒绝</button>
    </div>
    <div class="ap-form" hidden>
      <input type="text" class="ap-input" placeholder="${esc(ph)}" />
      <button type="button" class="ap-btn ap-submit" data-ap-submit>发送</button>
      <button type="button" class="ap-btn ap-cancel" data-ap-cancel>取消</button>
    </div>
    <div class="ap-status" hidden></div>
  </div>`;
}
function renderApproveCard(code) {
    const fields = {};
    const extras = [];
    for (const raw of String(code || '').split('\n')) {
        const t = raw.trim();
        if (!t)
            continue;
        const m = /^([a-zA-Z0-9_-]+)\s*:\s*(.*)$/.exec(t);
        if (m) {
            fields[m[1].toLowerCase()] = m[2].trim();
        }
        else {
            extras.push(t);
        }
    }
    const item = fields.item || fields.id || 'approval';
    const title = fields.title || fields.summary || extras[0] || `Approval required: ${item}`;
    const agent = (fields.agent || fields.to || '').replace(/^@/, '');
    const metaRows = [];
    if (fields.target || fields.host)
        metaRows.push(['target', fields.target || fields.host]);
    if (fields.scope)
        metaRows.push(['scope', fields.scope]);
    if (fields.risks || fields.risk)
        metaRows.push(['risks', fields.risks || fields.risk]);
    if (fields.constraints || fields.isolation)
        metaRows.push(['constraints', fields.constraints || fields.isolation]);
    const metaHtml = metaRows.map(([k, v]) => `<div class="ap-kv"><span class="ap-k">${esc(k)}</span><span class="ap-v">${mdInline(esc(v))}</span></div>`).join('');
    return `<section class="approve-card" aria-label="Approval request">
    <div class="ap-hd">
      <span class="ap-tag">approval gate</span>
      <code class="ct-id">${esc(item)}</code>
      ${agent ? `<span class="ap-agent">@${esc(agent)}</span>` : ''}
    </div>
    <div class="ap-body">
      <div class="ap-title">${mdInline(esc(title))}</div>
      ${metaHtml ? `<div class="ap-meta">${metaHtml}</div>` : ''}
      ${renderApproveGateHtml(item, agent, fields.constraints || '')}
    </div>
  </section>`;
}
function renderContractCard(code) {
    const rows = [];
    for (const raw of String(code || '').split('\n')) {
        const t = raw.trim();
        if (!t)
            continue;
        const m = /^-\s*\[([ xX])\]\s*([^\s(—:]+)(?:\s*\(([^)]+)\))?(?:\s*[—:|-]\s*(.*))?$/.exec(t);
        if (!m)
            continue;
        rows.push({
            done: m[1].toLowerCase() === 'x',
            id: m[2].trim(),
            meta: (m[3] || '').trim(),
            desc: (m[4] || '').trim(),
        });
    }
    if (!rows.length)
        return null;
    const closed = rows.filter(r => r.done).length;
    const allClosed = closed === rows.length;
    const body = rows.map(r => {
        const metaPill = r.meta ? `<span class="ct-meta">${esc(r.meta)}</span>` : '';
        const descHtml = r.desc ? `<div class="ct-desc">${mdInline(esc(r.desc))}</div>` : '';
        return `<div class="ct-row ${r.done ? 'is-done' : 'is-open'}">
      <span class="ct-chk" aria-hidden="true">${r.done ? '✓' : '○'}</span>
      <div class="ct-main">
        <div class="ct-top"><code class="ct-id">${esc(r.id)}</code>${metaPill}</div>
        ${descHtml}
      </div>
    </div>`;
    }).join('');
    return `<section class="contract-card ${allClosed ? 'all-closed' : 'has-open'}" aria-label="Acceptance contract">
    <div class="ct-hd">
      <span class="ct-tag">contract</span>
      <span class="ct-stat ${allClosed ? 'ok' : 'warn'}">${closed}/${rows.length} closed</span>
    </div>
    <div class="ct-list">${body}</div>
  </section>`;
}
/**
 * Self-heal historical flattened Markdown produced by legacy single-line
 * escalations (e.g. #18661 where `one_line()` collapsed newlines inside
 * ```relay-contract ...``` blocks and pipe tables `| a | b | | --- | --- |`).
 */
function isCompleteObjectLine(line) {
    const start = line.indexOf('{');
    if (start < 0)
        return false;
    let depth = 0;
    let inStr = false;
    let escaped = false;
    for (let i = start; i < line.length; i++) {
        const ch = line[i];
        if (inStr) {
            if (escaped) {
                escaped = false;
                continue;
            }
            if (ch === '\\') {
                escaped = true;
                continue;
            }
            if (ch === '"')
                inStr = false;
            continue;
        }
        if (ch === '"') {
            inStr = true;
            continue;
        }
        if (ch === '{')
            depth++;
        else if (ch === '}') {
            depth--;
            if (depth === 0)
                return line.slice(i + 1).trim() === '';
        }
    }
    return false;
}
function fenceOpenMatch(line) {
    const m = line.match(/^ {0,3}(`{3,}|~{3,})(.*)$/);
    if (!m)
        return null;
    if (m[1][0] === '`' && m[2].includes('`'))
        return null;
    return m;
}
function normalizeFlattenedMarkdown(src) {
    // 0. Unwrap any embedded report JSON envelope line (e.g. after `Last output:\n{"v":1,...}` in review escalations).
    // Only outside fenced code blocks and only for complete single-line objects.
    let inFence0 = false, fenceChar0 = '`', fenceLen0 = 3;
    const unwrappedLines = src.split('\n').map(line => {
        if (inFence0) {
            const close = line.match(/^ {0,3}(`{3,}|~{3,})[ \t]*$/);
            if (close && close[1][0] === fenceChar0 && close[1].length >= fenceLen0)
                inFence0 = false;
            return line;
        }
        const open = fenceOpenMatch(line);
        if (open) {
            inFence0 = true;
            fenceChar0 = open[1][0];
            fenceLen0 = open[1].length;
            return line;
        }
        return /^\s*\{"v"\s*:\s*1\b/.test(line) && isCompleteObjectLine(line) ? unwrapNestedReportJson(line) : line;
    }).join('\n');
    // 1. Restore flattened inline fenced relay-* blocks (including truncated unclosed ones at EOL):
    let out = unwrappedLines.replace(/```(relay-(?:contract|dispatch|approve|ask|decision|chart|phases))[ \t]+((?:(?!```)[^\n])+?)(?:[ \t]*```|$)/gim, (_m, lang, body) => {
        let inner = body.trim();
        // An inline prose mention like "```relay-contract 显式跟踪…" is not a
        // flattened directive block; only heal when the body has its structure.
        const lc = lang.toLowerCase();
        if (lc === 'relay-contract' && !/-\s*\[[ xX]\]/.test(inner))
            return _m;
        if (lc === 'relay-dispatch' && !/(?:^|\s)to\s*:/.test(inner))
            return _m;
        if (lc === 'relay-approve' && !/(?:^|\s)item\s*:/.test(inner))
            return _m;
        if (lc === 'relay-phases' && !/^\s*\{/.test(inner))
            return _m;
        if (/^relay-contract$/i.test(lang)) {
            inner = inner.replace(/\s+(?=-\s*\[[ xX]\])/g, '\n');
        }
        else if (lc !== 'relay-phases') {
            inner = inner.replace(/\s+(?=(?:to|kind|item|agent|target|scope|risks|constraints|title|question|option)\s*:)/gi, '\n');
        }
        return `\n\n\`\`\`${lang.toLowerCase()}\n${inner}\n\`\`\`\n\n`;
    });
    // 2. Restore flattened pipe tables outside fenced code blocks: `| H1 | H2 | | --- | --- | | V1 | V2 |`
    // Use a line-aware fence state instead of splitting on every ``` so inline
    // triple-backtick mentions in prose are never mistaken for fences.
    let inFence = false, fenceChar = '`', fenceLen = 3;
    const repairedLines = out.split('\n').map((line) => {
        if (!inFence) {
            const open = fenceOpenMatch(line);
            if (open) {
                inFence = true;
                fenceChar = open[1][0];
                fenceLen = open[1].length;
                return line;
            }
            let l = line;
            if (/\|\s*:?-{3,}:?(?:\s*\|\s*:?-{3,}:?)*\s*\|/.test(l)) {
                const firstPipe = l.indexOf('|');
                const pre = firstPipe > 0 ? l.slice(0, firstPipe).trim() : '';
                const tblRaw = (firstPipe > 0 ? l.slice(firstPipe) : l).trim();
                let rows = tblRaw.replace(/\|\s+\|/g, '|\n|').split('\n').map(r => r.trim()).filter(Boolean);
                if (rows.length >= 2) {
                    const last = rows[rows.length - 1];
                    if (last.startsWith('|') && !last.endsWith('|'))
                        rows[rows.length - 1] = last + ' |';
                    rows = rows.map(r => ((r.match(/`/g) || []).length % 2 === 1 ? r.replace(/(\s*\|)$/, '`$1') : r));
                    l = (pre ? pre + '\n\n' : '\n') + rows.join('\n') + '\n';
                }
            }
            else if ((l.match(/`/g) || []).length % 2 === 1 && /(?:…|\.\.\.)\s*$/.test(l)) {
                l = l.replace(/(…|\.\.\.)\s*$/, '`$1');
            }
            return l;
        }
        const closer = line.match(/^ {0,3}(`{3,}|~{3,})[ \t]*$/);
        if (closer && closer[1][0] === fenceChar && closer[1].length >= fenceLen)
            inFence = false;
        return line;
    });
    return repairedLines.join('\n');
}
/** Repair malformed inline triple-backtick mentions inside one prose line. */
function repairInlineFenceMarks(line) {
    if (!line.includes('```'))
        return line;
    let out = '';
    let i = 0;
    while (i < line.length) {
        const idx = line.indexOf('```', i);
        if (idx < 0) {
            out += line.slice(i);
            break;
        }
        out += line.slice(i, idx);
        let j = idx;
        while (j < line.length && line[j] === '`')
            j++;
        const runLen = j - idx;
        if (runLen > 3) {
            out += line.slice(idx, j);
            i = j;
            continue;
        }
        const rest = line.slice(j);
        const word = rest.match(/^([A-Za-z][\w.-]*)/);
        const closeIdx = line.indexOf('```', j);
        let treatedAsMarker = false;
        if (word) {
            if (closeIdx < 0) {
                treatedAsMarker = true;
            }
            else {
                const afterClose = line[closeIdx + 3];
                // Two adjacent ```token markers (e.g. ```relay-wait、```relay-contract)
                // are separate mentions, not one code span.
                if (afterClose !== undefined && /[A-Za-z]/.test(afterClose))
                    treatedAsMarker = true;
            }
        }
        if (treatedAsMarker && word) {
            out += '`' + word[1] + '`';
            i = j + word[1].length;
            continue;
        }
        if (closeIdx >= 0) {
            const content = line.slice(j, closeIdx).trim();
            if (content) {
                out += '`' + content + '`';
                i = closeIdx + 3;
                continue;
            }
        }
        out += '```';
        i = j;
    }
    return out;
}
/** Line-aware inline fence repair that never edits inside real fenced blocks. */
function repairMalformedInlineFences(src) {
    if (!src.includes('```'))
        return src;
    let inFence = false, fenceChar = '`', fenceLen = 3;
    return src.split('\n').map((line) => {
        if (!inFence) {
            const open = fenceOpenMatch(line);
            if (open) {
                inFence = true;
                fenceChar = open[1][0];
                fenceLen = open[1].length;
                return line;
            }
            return repairInlineFenceMarks(line);
        }
        const closer = line.match(/^ {0,3}(`{3,}|~{3,})[ \t]*$/);
        if (closer && closer[1][0] === fenceChar && closer[1].length >= fenceLen)
            inFence = false;
        return line;
    }).join('\n');
}
/**
 * Fence-aware Markdown block splitter. Real fences must start on their own
 * line (optional info string, no backticks in a backtick fence's info);
 * inline ``` mentions stay in prose and are repaired later.
 */
function parseMarkdownSegments(src) {
    const lines = String(src ?? '').split('\n');
    const out = [];
    let buf = [];
    let inFence = false, fenceChar = '`', fenceLen = 3, lang = '', fenceLines = [];
    const flush = () => {
        if (buf.length) {
            const t = buf.join('\n');
            if (t.trim())
                out.push({ type: 'prose', text: t });
            buf = [];
        }
    };
    const openMatch = (line) => {
        const bm = line.match(/^ {0,3}(`{3,})([^`]*)$/);
        if (bm)
            return { ch: '`', len: bm[1].length, info: bm[2].trim() };
        const tm = line.match(/^ {0,3}(~{3,})(.*)$/);
        if (tm)
            return { ch: '~', len: tm[1].length, info: tm[2].trim() };
        return null;
    };
    const isCloser = (line, ch, len) => {
        const m = line.match(/^ {0,3}(`{3,}|~{3,})[ \t]*$/);
        return !!m && m[1][0] === ch && m[1].length >= len;
    };
    for (const line of lines) {
        if (!inFence) {
            const open = openMatch(line);
            if (open) {
                flush();
                inFence = true;
                fenceChar = open.ch;
                fenceLen = open.len;
                lang = open.info;
                fenceLines = [];
            }
            else {
                buf.push(repairInlineFenceMarks(line));
            }
        }
        else if (isCloser(line, fenceChar, fenceLen)) {
            out.push({ type: 'fence', lang, code: fenceLines.join('\n') });
            inFence = false;
            fenceLines = [];
        }
        else {
            fenceLines.push(line);
        }
    }
    if (inFence) {
        const content = fenceLines.join('\n');
        const lc = lang.toLowerCase();
        const explicitRelay = /^relay-/.test(lc);
        const knownLang = /^(?:rust|rs|ts|tsx|js|jsx|mjs|cjs|py|python|c|h|cc|cpp|cxx|hpp|go|golang|sh|bash|zsh|shell|sql|json|jsonc|yaml|yml|toml|ini|conf|diff|patch|log|lint|ci|output|diag|diagnostics|tla|tla\+|html|xml|css|java|text|txt|plain|ascii|diagram)$/.test(lc);
        let structural = false;
        try {
            const pred = classifyAutoUiBlock(content);
            structural = pred.confidence >= 0.55 && ['code', 'diff', 'log', 'diagram', 'kv', 'json', 'table', 'checklist', 'chart-data'].includes(pred.label);
        }
        catch { }
        const textFence = /^(?:text|txt|plain|output)$/.test(lc);
        let contentLooksProse = false;
        if (textFence || !knownLang) {
            try {
                contentLooksProse = classifyAutoUiBlock(content).label === 'prose';
            }
            catch { }
        }
        if (explicitRelay || (knownLang && !textFence) || structural || (textFence && !contentLooksProse)) {
            out.push({ type: 'fence', lang, code: content });
        }
        else {
            // Accidental/unclosed prose fence: drop the malformed marker and render
            // the content as Markdown so nothing is swallowed into a code box.
            out.push({ type: 'prose', text: content.split('\n').map((l) => repairInlineFenceMarks(l)).join('\n') });
        }
    }
    flush();
    return out;
}
export function fmtBody(raw) {
    const cleanRaw = sanitizeAutoUiText(raw);
    const unwrapped = normalizeFlattenedMarkdown(unwrapNestedReportJson(cleanRaw));
    const { fmHtml, rest: afterFm } = splitFrontmatter(unwrapped);
    const { preludeHtml, mainMd: rest } = collapseIntermediateTurns(afterFm);
    const segments = parseMarkdownSegments(rest);
    const headings = [];
    let html = fmHtml + preludeHtml;
    for (const seg of segments) {
        if (seg.type === 'prose') {
            if (seg.text && seg.text.trim())
                html += renderProseSegment(seg.text, headings);
            continue;
        }
        const lang = String(seg.lang || '').trim();
        const code = String(seg.code || '').replace(/\n$/, '');
        if (/^relay-dispatch$/i.test(lang)) {
            html += renderDispatchCard(code);
            continue;
        }
        if (/^relay-(ask|decision)$/i.test(lang)) {
            html += renderAskCard(code);
            continue;
        }
        if (/^relay-approve$/i.test(lang)) {
            html += renderApproveCard(code);
            continue;
        }
        if (/^relay-chart$/i.test(lang)) {
            const chartHtml = renderChartCard(code);
            if (chartHtml) {
                html += chartHtml;
                continue;
            }
        }
        if (/^relay-phases$/i.test(lang)) {
            const phaseHtml = renderPhaseTimeline(code);
            if (phaseHtml) {
                html += phaseHtml;
                continue;
            }
        }
        const id = 'c' + (++codeSeq);
        codeStore.set(id, code);
        if (/^relay-contract$/i.test(lang)) {
            const contractHtml = renderContractCard(code);
            if (contractHtml) {
                html += contractHtml;
                continue;
            }
        }
        const plainFence = !lang || /^(text|txt|plain|output)$/i.test(lang);
        if (plainFence) {
            const receiptHtml = renderReceiptCard(code, id);
            if (receiptHtml) {
                html += receiptHtml;
                continue;
            }
            if (code.trimStart().startsWith('{') && isPhaseTimelinePayload(code)) {
                const phaseHtml = renderPhaseTimeline(code);
                if (phaseHtml) {
                    html += phaseHtml;
                    continue;
                }
            }
            const pred = classifyAutoUiBlock(code);
            if (pred.confidence >= (AUTO_UI_FENCE_MIN[pred.label] ?? 0.6)) {
                const autoHtml = renderAutoUiStructured(code, pred.label, id);
                if (autoHtml) {
                    html += autoHtml;
                    continue;
                }
            }
        }
        const lines = code.split('\n');
        if (/^(diff|patch)$/i.test(lang)) {
            const { html: diffHtml, adds, dels } = renderDiff(code);
            const stats = `<span class="code-stats"><span class="diff-stat-add">+${adds}</span> <span class="diff-stat-del">−${dels}</span></span>`;
            html += `<figure class="code diff" data-lang="diff"><figcaption><span>${esc(lang)}</span>${stats}<span class="code-lines">${lines.length}L</span><div class="spacer"></div><button type="button" class="copy-code" data-code="${id}">Copy</button><button type="button" class="code-wrap-btn" data-code-wrap title="Toggle line wrap" aria-pressed="false">Wrap</button></figcaption><div class="diff-scroll">${diffHtml}</div></figure>`;
        }
        else if (!isAsciiDiagram(lang, code) && isLintOrLogBlock(lang, code)) {
            const { html: logHtml, errs, warns, oks } = renderLogBlock(code);
            const pills = [];
            if (errs)
                pills.push(`<span class="md-lint lint-err">${errs} err</span>`);
            if (warns)
                pills.push(`<span class="md-lint lint-warn">${warns} warn</span>`);
            if (oks)
                pills.push(`<span class="md-lint lint-ok">${oks} ok</span>`);
            const stats = pills.length ? `<span class="code-stats">${pills.join('')}</span>` : '';
            const label = lang || 'lint';
            const term = detectTerminalOutcome(code);
            const termCls = term ? ` aui-terminal-${term.kind}` : '';
            const termAttr = term ? ` data-terminal="${term.kind}" data-terminal-token="${esc(term.token)}"` : '';
            html += `<figure class="code log${termCls}" data-lang="log"${termAttr}><figcaption><span>${esc(label)}</span>${stats}<span class="code-lines">${lines.length}L</span><div class="spacer"></div><button type="button" class="copy-code" data-code="${id}">Copy</button><button type="button" class="code-wrap-btn" data-code-wrap title="Toggle line wrap" aria-pressed="false">Wrap</button></figcaption><div class="log-scroll">${logHtml}</div></figure>`;
        }
        else {
            const diagram = isAsciiDiagram(lang, code);
            const cls = `code${diagram ? ' diagram' : ''}`;
            const label = diagram ? 'diagram' : (lang || 'code');
            const effectiveLang = !lang ? guessCodeLang(code) : lang;
            const langKind = diagram ? 'diagram' : (normLang(effectiveLang) || 'plain');
            const body = diagram ? esc(code) : highlightCode(code, effectiveLang);
            const lineBadge = lines.length > 1 ? `<span class="code-lines">${lines.length}L</span>` : '';
            html += `<figure class="${cls}" data-lang="${esc(langKind)}"><figcaption><span>${esc(label)}</span>${lineBadge}<div class="spacer"></div><button type="button" class="copy-code" data-code="${id}">Copy</button><button type="button" class="code-wrap-btn" data-code-wrap title="Toggle line wrap" aria-pressed="false">Wrap</button></figcaption><pre><code>${body}</code></pre></figure>`;
        }
    }
    if (headings.length >= 3) {
        const toc = `<nav class="md-toc" aria-label="Document sections"><span class="toc-label">Sections</span>${headings.map(h => `<button type="button" class="toc-item" data-jump-sec="${esc(h.id)}">${esc(h.text)}</button>`).join('')}</nav>`;
        return toc + html;
    }
    if (renderLintObserver) {
        const issues = lintRenderedMarkdown(html);
        if (issues.length)
            renderLintObserver(issues, String(raw ?? '').slice(0, 140));
    }
    return html;
}
/**
 * Detect explicit test/check result counts in a report narrative and render a
 * compact donut card (Pass / Fail / Skip) so readers judge outcomes at a glance
 * instead of scanning prose. Returns '' when no unambiguous counts exist.
 */
export function testSummaryChart(narrativeRaw) {
    const text = String(narrativeRaw ?? '');
    if (!text.trim())
        return '';
    const context = /\b(?:tests?|test\s+suite|checks?|specs?|ctest|pytest|cargo\s+test|npm\s+test|go\s+test|junit|用例|测试|门禁|校验)\b|测试|用例|单元测试/i.test(text);
    if (!context)
        return '';
    const clean = text.replace(/\*\*/g, '');
    const fraction = /(\d{1,5})\s*\/\s*(\d{1,5})\s*(?:(?:tests?|checks?|cases?|specs?|用例|测试|项)\s*)?(?:passed|pass|通过|ok)\b/i.exec(clean);
    const passedFail = /(\d{1,5})\s+(?:tests?\s+|checks?\s+|cases?\s+|用例\s*)?(?:passed|pass|通过)\b[\s\S]{0,40}?(\d{1,5})\s+(?:tests?\s+|checks?\s+|cases?\s+|用例\s*)?(?:failed|fail|失败|errors?)\b/i.exec(clean);
    const failPass = /(\d{1,5})\s+(?:tests?\s+|checks?\s+)?(?:failed|fail|失败)\b[\s\S]{0,40}?(\d{1,5})\s+(?:tests?\s+|checks?\s+)?(?:passed|pass|通过)\b/i.exec(clean);
    const zhPass = /(?:通过|passed)\s*[:：=]?\s*(\d{1,5})/i.exec(clean);
    const zhFail = /(?:失败|failed|failures?)\s*[:：=]?\s*(\d{1,5})/i.exec(clean);
    let passed = 0, failed = 0, total = 0, skipped = 0;
    const skipM = /(?:skipped|skip|跳过)\s*[:：=]?\s*(\d{1,5})/i.exec(clean);
    if (skipM)
        skipped = Number(skipM[1]);
    if (fraction) {
        passed = Number(fraction[1]);
        total = Number(fraction[2]);
        failed = Math.max(0, total - passed);
    }
    else if (passedFail) {
        passed = Number(passedFail[1]);
        failed = Number(passedFail[2]);
        total = passed + failed;
    }
    else if (failPass) {
        failed = Number(failPass[1]);
        passed = Number(failPass[2]);
        total = passed + failed;
    }
    else if (zhPass || zhFail) {
        passed = zhPass ? Number(zhPass[1]) : 0;
        failed = zhFail ? Number(zhFail[1]) : 0;
        total = passed + failed;
    }
    if (total < 1 || passed + failed < 1)
        return '';
    if (failed < 0)
        failed = 0;
    // Intelligent UI is for comparison/trend. A single nonzero outcome (for
    // example "42 passed, 0 failed") has nothing to compare, so no chart.
    const positiveOutcomes = [passed, failed, Math.max(0, skipped)].filter(v => v > 0).length;
    if (positiveOutcomes < 2)
        return '';
    const spec = {
        type: 'donut',
        title: failed === 0 ? `Tests: ${passed} passed` : `Tests: ${passed} passed · ${failed} failed`,
        labels: ['Passed', 'Failed', 'Skipped'],
        series: [{ name: 'tests', values: [passed, failed, Math.max(0, skipped)] }],
    };
    return renderChartCard(JSON.stringify(spec)) || '';
}
/**
 * Shared structural validator for Auto-UI labels. Used by the renderer path
 * (defence in depth before dispatch) and by the offline literal-label
 * harvester (web/auto-ui/harvest.mjs), so weak labels and runtime validation
 * obey the same lossless contract.
 */
export function autoUiValidateBlock(code, label) {
    switch (label) {
        case 'diff': return looksLikeDiffBlock(code);
        case 'log': return looksLikeLogBlock(code);
        case 'diagram': return looksLikeDiagramBlock(code);
        case 'kv': return renderKvBlock(code) !== null;
        case 'checklist': return renderChecklistBlock(code) !== null;
        case 'table': return renderPipeTableBlock(code) !== null;
        case 'chart-data': return renderChartCard(code) !== null || renderCsvTableBlock(code) !== null;
        case 'json': {
            try {
                JSON.parse(String(code).trim());
                return true;
            }
            catch {
                return false;
            }
        }
        case 'callout': {
            const lines = nonBlankLines(code);
            return lines.length > 0 && lines.every((l) => /^\s*>/.test(l));
        }
        case 'code': return looksLikeCodeBlock(code);
        case 'trace-noise': return looksLikeNoiseBlock(code);
        case 'prose': return true;
        default: return false;
    }
}
