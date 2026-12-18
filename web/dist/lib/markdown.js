import { esc } from './text.js';
/* ---------- structured markdown renderer for human readers ---------- */
export const codeStore = new Map();
let codeSeq = 0;
let secSeq = 0;
const MD_REPO_BASE = 'https://code.byted.org/';
const CALLOUT_LABELS = {
    NOTE: 'Note',
    TIP: 'Tip',
    IMPORTANT: 'Important',
    WARNING: 'Warning',
    CAUTION: 'Caution',
};
export const mdInline = (seg) => {
    // 1. Protect inline code first so URLs, links, and formatting inside it stay literal.
    const codes = [];
    let out = String(seg ?? '').replace(/`([^`\n]+)`/g, (_m, c) => {
        codes.push(c);
        return '\u0000' + (codes.length - 1) + '\u0000';
    });
    // 2. Protect explicit markdown links [label](url) so bare-URL matcher does not double-wrap.
    const links = [];
    out = out.replace(/\[([^\]]+)\]\(((?:https?:\/\/|mailto:)[^\s)]+)\)/g, (_m, label, url) => {
        const cleanUrl = url.replace(/&amp;/g, '&');
        links.push(`<a class="md-link" href="${esc(cleanUrl)}" target="_blank" rel="noopener noreferrer">${label}</a>`);
        return '\u0001' + (links.length - 1) + '\u0001';
    });
    // 3. Emphasis: bold+italic, bold, italic, strikethrough.
    out = out.replace(/\*\*\*([^*\n]+)\*\*\*/g, '<strong><em>$1</em></strong>');
    out = out.replace(/\*\*([^*\n]+)\*\*/g, '<strong>$1</strong>');
    out = out.replace(/(^|[^*\w])\*([^*\n]+)\*(?!\*)/g, '$1<em>$2</em>');
    out = out.replace(/~~([^~\n]+)~~/g, '<del>$1</del>');
    // 4. Bare URLs, MR shorthand (group/repo!iid), and @mentions / #channels.
    out = out.replace(/\bhttps?:\/\/[^\s<>"')]+/g, url => `<a class="md-link" href="${url}" target="_blank" rel="noopener noreferrer">${url}</a>`);
    out = out.replace(/(^|[\s(])([\w.-]+\/[\w./-]+)!(\d+)\b/g, (_m, pre, proj, iid) => `${pre}<a class="md-link" href="${MD_REPO_BASE}${proj}/-/merge_requests/${iid}" target="_blank" rel="noopener noreferrer">${proj}!${iid}</a>`);
    out = out.replace(/(^|[\s(])(@[A-Za-z0-9._-]+|#[A-Za-z0-9._-]+)/g, '$1<span class="mention" data-m="$2">$2</span>');
    // 5. Restore protected links and inline code chips.
    out = out.replace(/\u0001(\d+)\u0001/g, (_m, i) => links[Number(i)] || '');
    out = out.replace(/\u0000(\d+)\u0000/g, (_m, i) => {
        const c = codes[Number(i)];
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
export function mdTableHtml(header, rows, aligns = []) {
    const attr = (i) => (aligns[i] ? ` style="text-align:${aligns[i]}"` : '');
    const th = header.map((c, i) => `<th${attr(i)}>${mdInline(c)}</th>`).join('');
    const tb = rows.map(r => `<tr>${header.map((_, i) => `<td${attr(i)}>${mdInline(r[i] || '')}</td>`).join('')}</tr>`).join('');
    return `<div class="md-table"><table><thead><tr>${th}</tr></thead><tbody>${tb}</tbody></table></div>`;
}
function renderListItem(text) {
    const task = text.match(/^\[([ xX])\]\s+(.*)$/);
    if (task) {
        const done = task[1].toLowerCase() === 'x';
        return `<li class="task-item ${done ? 'done' : 'todo'}"><span class="task-box" aria-hidden="true">${done ? '✓' : ''}</span><span>${mdInline(task[2])}</span></li>`;
    }
    return `<li>${mdInline(text)}</li>`;
}
export function mdBlock(raw, headings) {
    const lines = esc(raw).split('\n');
    const out = [];
    const listStack = [];
    let para = [];
    const flush = () => {
        if (para.length) {
            out.push('<p>' + para.join('<br>') + '</p>');
            para = [];
        }
    };
    const closeListsTo = (minIndent) => {
        while (listStack.length && listStack[listStack.length - 1].indent > minIndent) {
            out.push(`</${listStack.pop().tag}>`);
        }
    };
    const closeAllLists = () => {
        while (listStack.length)
            out.push(`</${listStack.pop().tag}>`);
    };
    for (let li = 0; li < lines.length; li++) {
        const line = lines[li];
        // Pipe table: header row, separator row, body rows.
        if (line.includes('|') && li + 1 < lines.length && mdTableSep(lines[li + 1])) {
            const header = mdTableRow(line);
            if (header && header.length) {
                flush();
                closeAllLists();
                const aligns = mdTableAligns(lines[li + 1]);
                const rows = [];
                let k = li + 2;
                while (k < lines.length && lines[k].includes('|') && lines[k].trim()) {
                    rows.push(mdTableRow(lines[k]) || []);
                    k++;
                }
                out.push(mdTableHtml(header, rows, aligns));
                li = k - 1;
                continue;
            }
        }
        // Blockquote / GitHub-style Callout (> [!NOTE] / [!TIP] / [!IMPORTANT] / [!WARNING] / [!CAUTION]).
        const bq = line.match(/^&gt;\s?(.*)$/);
        if (bq) {
            flush();
            closeAllLists();
            const qLines = [bq[1]];
            while (li + 1 < lines.length) {
                const nextBq = lines[li + 1].match(/^&gt;\s?(.*)$/);
                if (!nextBq)
                    break;
                qLines.push(nextBq[1]);
                li++;
            }
            const alert = qLines[0].trim().match(/^\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\]\s*(.*)$/i);
            if (alert) {
                const kind = alert[1].toUpperCase();
                const rest = [alert[2], ...qLines.slice(1)].filter(Boolean).map(mdInline).join('<br>');
                out.push(`<div class="md-callout callout-${kind.toLowerCase()}"><div class="callout-title">${CALLOUT_LABELS[kind] || kind}</div>${rest ? `<div class="callout-body">${rest}</div>` : ''}</div>`);
            }
            else {
                out.push(`<blockquote>${qLines.map(mdInline).join('<br>')}</blockquote>`);
            }
            continue;
        }
        const h = line.match(/^(#{1,6})\s+(.*)$/);
        const ul = line.match(/^(\s*)[-*]\s+(.*)$/);
        const ol = line.match(/^(\s*)\d+[.)]\s+(.*)$/);
        const hr = /^\s*(-{3,}|\*{3,})\s*$/.test(line);
        const bold = line.match(/^\*\*([^*]+)\*\*:?\s*$/);
        if (h) {
            flush();
            closeAllLists();
            const level = h[1].length;
            const text = h[2].trim();
            if (headings && level <= 3) {
                const id = 'sec-' + (++secSeq);
                headings.push({ id, level, text: text.replace(/[*`~]/g, '') });
                out.push(`<h${level} id="${id}" class="md-h">${mdInline(text)}</h${level}>`);
            }
            else {
                out.push(`<h${level}>${mdInline(text)}</h${level}>`);
            }
        }
        else if (bold) {
            flush();
            closeAllLists();
            out.push(`<h4>${mdInline(bold[1])}</h4>`);
        }
        else if (ul || ol) {
            flush();
            const tag = ul ? 'ul' : 'ol';
            const indent = (ul ? ul[1] : ol[1]).length;
            const itemText = ul ? ul[2] : ol[2];
            closeListsTo(indent);
            const top = listStack[listStack.length - 1];
            if (!top || indent > top.indent) {
                out.push(`<${tag}>`);
                listStack.push({ tag, indent });
            }
            else if (top.tag !== tag) {
                out.push(`</${listStack.pop().tag}><${tag}>`);
                listStack.push({ tag, indent });
            }
            out.push(renderListItem(itemText));
        }
        else if (hr) {
            flush();
            closeAllLists();
            out.push('<hr>');
        }
        else if (!line.trim()) {
            flush();
            closeAllLists();
        }
        else {
            closeAllLists();
            para.push(mdInline(line));
        }
    }
    flush();
    closeAllLists();
    return out.join('');
}
function isAsciiDiagram(lang, code) {
    if (lang && !/^(text|ascii|diagram|txt)$/i.test(lang))
        return false;
    return /\+---+\+/.test(code) || (/[|┌┐└┘├┤]/.test(code) && /[-─]{3,}/.test(code));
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
    return `<div class="dispatch-card"><div class="dispatch-head"><span class="dispatch-tag">dispatch</span>${to ? `<span class="mention" data-m="${esc(to)}">${esc(to)}</span>` : ''}<span class="kind">${esc(kind)}</span></div>${body ? `<div class="dispatch-body">${mdBlock(body)}</div>` : ''}</div>`;
}
export function fmtBody(raw) {
    const parts = String(raw ?? '').split(/```/);
    const headings = [];
    let html = '';
    parts.forEach((seg, i) => {
        if (i % 2 === 1) {
            const nl = seg.indexOf('\n');
            const lang = nl >= 0 ? seg.slice(0, nl).trim() : '';
            const code = (nl >= 0 ? seg.slice(nl + 1) : seg).replace(/\n$/, '');
            if (/^relay-dispatch$/i.test(lang)) {
                html += renderDispatchCard(code);
                return;
            }
            const id = 'c' + (++codeSeq);
            codeStore.set(id, code);
            const lines = code.split('\n');
            const longCode = lines.length > 22;
            if (/^(diff|patch)$/i.test(lang)) {
                let adds = 0, dels = 0;
                const body = lines.map(line => {
                    const safe = esc(line);
                    if (/^\+{3}/.test(line) || /^-{3}/.test(line))
                        return `<span class="diff-file">${safe}</span>`;
                    if (/^@@/.test(line))
                        return `<span class="diff-hunk">${safe}</span>`;
                    if (/^\+/.test(line)) {
                        adds++;
                        return `<span class="diff-add">${safe}</span>`;
                    }
                    if (/^-/.test(line)) {
                        dels++;
                        return `<span class="diff-del">${safe}</span>`;
                    }
                    return safe;
                }).join('\n');
                const stats = `<span class="code-stats"><span class="diff-add">+${adds}</span> <span class="diff-del">−${dels}</span></span>`;
                html += `<figure class="code diff${longCode ? ' code-fold' : ''}"><figcaption><span>${esc(lang)}</span>${stats}<div class="spacer"></div>${longCode ? `<button type="button" class="code-expand" data-code-expand="${lines.length}">Expand ${lines.length} lines</button>` : ''}<button type="button" class="copy-code" data-code="${id}">Copy</button></figcaption><pre><code>${body}</code></pre></figure>`;
            }
            else {
                const diagram = isAsciiDiagram(lang, code);
                const cls = `code${diagram ? ' diagram' : ''}${longCode && !diagram ? ' code-fold' : ''}`;
                const label = diagram ? 'diagram' : (lang || 'code');
                html += `<figure class="${cls}"><figcaption><span>${esc(label)}</span><div class="spacer"></div>${longCode && !diagram ? `<button type="button" class="code-expand" data-code-expand="${lines.length}">Expand ${lines.length} lines</button>` : ''}<button type="button" class="copy-code" data-code="${id}">Copy</button></figcaption><pre><code>${esc(code)}</code></pre></figure>`;
            }
        }
        else if (seg.trim()) {
            html += mdBlock(seg, headings);
        }
    });
    if (headings.length >= 3) {
        const toc = `<nav class="md-toc" aria-label="Document sections"><span class="toc-label">Sections</span>${headings.map(h => `<button type="button" class="toc-item" data-jump-sec="${esc(h.id)}">${esc(h.text)}</button>`).join('')}</nav>`;
        return toc + html;
    }
    return html;
}
