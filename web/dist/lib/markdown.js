import { esc } from './text.js';
/* ---------- markdown-lite ---------- */
export const codeStore = new Map();
let codeSeq = 0;
const MD_REPO_BASE = 'https://code.byted.org/';
export const mdInline = seg => {
    // Inline code is protected first so URLs and mentions inside it stay code.
    const codes = [];
    let out = String(seg).replace(/`([^`\n]+)`/g, (m, c) => { codes.push(c); return '\u0000' + (codes.length - 1) + '\u0000'; });
    out = out.replace(/\*\*([^*\n]+)\*\*/g, '<strong>$1</strong>');
    out = out.replace(/\bhttps?:\/\/[^\s<>"')]+/g, url => `<a class="md-link" href="${url}" target="_blank" rel="noopener noreferrer">${url}</a>`);
    out = out.replace(/(^|[\s(])([\w.-]+\/[\w./-]+)!(\d+)\b/g, (m, pre, proj, iid) => `${pre}<a class="md-link" href="${MD_REPO_BASE}${proj}/-/merge_requests/${iid}" target="_blank" rel="noopener noreferrer">${proj}!${iid}</a>`);
    out = out.replace(/(^|[\s(])(@[A-Za-z0-9._-]+|#[A-Za-z0-9._-]+)/g, '$1<span class="mention" data-m="$2">$2</span>');
    out = out.replace(/\u0000(\d+)\u0000/g, (m, i) => {
        const c = codes[Number(i)];
        // A path in backticks is something the operator mostly copies.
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
export function mdTableHtml(header, rows) {
    const th = header.map(c => `<th>${mdInline(c)}</th>`).join('');
    const tb = rows.map(r => `<tr>${header.map((_, i) => `<td>${mdInline(r[i] || '')}</td>`).join('')}</tr>`).join('');
    return `<div class="md-table"><table><thead><tr>${th}</tr></thead><tbody>${tb}</tbody></table></div>`;
}
export function mdBlock(raw) {
    const lines = esc(raw).split('\n');
    const out = [];
    let list = null, para = [];
    const flush = () => { if (para.length) {
        out.push('<p>' + para.join('<br>') + '</p>');
        para = [];
    } };
    const closeList = () => { if (list) {
        out.push(`</${list}>`);
        list = null;
    } };
    for (let li = 0; li < lines.length; li++) {
        const line = lines[li];
        // A pipe table: header row, separator row, then body rows.
        if (line.includes('|') && li + 1 < lines.length && mdTableSep(lines[li + 1])) {
            const header = mdTableRow(line);
            if (header && header.length) {
                flush();
                closeList();
                const rows = [];
                let k = li + 2;
                while (k < lines.length && lines[k].includes('|') && lines[k].trim()) {
                    rows.push(mdTableRow(lines[k]) || []);
                    k++;
                }
                out.push(mdTableHtml(header, rows));
                li = k - 1;
                continue;
            }
        }
        const h = line.match(/^(#{1,4})\s+(.*)$/);
        const ul = line.match(/^\s*[-*]\s+(.*)$/);
        const ol = line.match(/^\s*\d+[.)]\s+(.*)$/);
        const bq = line.match(/^&gt;\s?(.*)$/);
        const hr = /^\s*(-{3,}|\*{3,})\s*$/.test(line);
        // A line that is only bold text is how agent reports write a heading.
        const bold = line.match(/^\*\*([^*]+)\*\*:?\s*$/);
        if (h) {
            flush();
            closeList();
            const n = h[1].length;
            out.push(`<h${n}>${mdInline(h[2])}</h${n}>`);
        }
        else if (bold) {
            flush();
            closeList();
            out.push(`<h4>${mdInline(bold[1])}</h4>`);
        }
        else if (ul) {
            flush();
            if (list !== 'ul') {
                closeList();
                out.push('<ul>');
                list = 'ul';
            }
            out.push(`<li>${mdInline(ul[1])}</li>`);
        }
        else if (ol) {
            flush();
            if (list !== 'ol') {
                closeList();
                out.push('<ol>');
                list = 'ol';
            }
            out.push(`<li>${mdInline(ol[1])}</li>`);
        }
        else if (bq) {
            flush();
            closeList();
            out.push(`<blockquote>${mdInline(bq[1])}</blockquote>`);
        }
        else if (hr) {
            flush();
            closeList();
            out.push('<hr>');
        }
        else if (!line.trim()) {
            flush();
            closeList();
        }
        else {
            closeList();
            para.push(mdInline(line));
        }
    }
    flush();
    closeList();
    return out.join('');
}
export function fmtBody(raw) {
    const parts = String(raw ?? '').split(/```/);
    let html = '';
    parts.forEach((seg, i) => {
        if (i % 2 === 1) {
            const nl = seg.indexOf('\n');
            const lang = nl >= 0 ? seg.slice(0, nl).trim() : '';
            const code = (nl >= 0 ? seg.slice(nl + 1) : seg).replace(/\n$/, '');
            const id = 'c' + (++codeSeq);
            codeStore.set(id, code);
            if (/^(diff|patch)$/i.test(lang)) {
                const body = code.split('\n').map(line => {
                    const safe = esc(line);
                    if (/^\+{3}/.test(line) || /^-{3}/.test(line))
                        return `<span class="diff-file">${safe}</span>`;
                    if (/^@@/.test(line))
                        return `<span class="diff-hunk">${safe}</span>`;
                    if (/^\+/.test(line))
                        return `<span class="diff-add">${safe}</span>`;
                    if (/^-/.test(line))
                        return `<span class="diff-del">${safe}</span>`;
                    return safe;
                }).join('\n');
                html += `<figure class="code diff"><figcaption><span>${esc(lang)}</span><button type="button" class="copy-code" data-code="${id}">Copy</button></figcaption><pre><code>${body}</code></pre></figure>`;
            }
            else {
                html += `<figure class="code"><figcaption><span>${esc(lang || 'code')}</span><button type="button" class="copy-code" data-code="${id}">Copy</button></figcaption><pre><code>${esc(code)}</code></pre></figure>`;
            }
        }
        else if (seg.trim())
            html += mdBlock(seg);
    });
    return html;
}
