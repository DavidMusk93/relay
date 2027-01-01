// Operator clarity primitives: centralized Approvals queue, human-readable
// Task Brief parsing, Session Context Health evaluation, and Executive Brief
// synthesis (mirrors `web/spec/operator_clarity_approvals.ts`).
import { esc } from './text.js?v=6600c36b';
function unwrapNarrative(body) {
    const s = String(body || '').trim();
    if (s.startsWith('{')) {
        try {
            const j = JSON.parse(s);
            if (typeof j.narrative === 'string')
                return j.narrative;
        }
        catch {
            const m = /"narrative"\s*:\s*"((?:[^"\\]|\\.)*)/.exec(s);
            if (m)
                return m[1].replace(/\\n/g, '\n').replace(/\\"/g, '"').replace(/\\\\/g, '\\');
        }
    }
    return s;
}
/**
 * Resolve the root thread id for a message. Missing (truncated) parents group
 * direct siblings under the missing parent id, but an existing ancestor wins
 * when the chain reaches one before truncation.
 */
function buildRootOf(byId) {
    return (m) => {
        let cur = m;
        let guard = 0;
        while (cur && Number(cur.reply_to) > 0 && guard++ < 20) {
            const parentId = Number(cur.reply_to);
            if (!byId.has(parentId))
                return parentId;
            cur = byId.get(parentId);
        }
        return Number(cur?.id || m?.reply_to || m?.id || 0);
    };
}
/** Parse tag item text, including the structured duplicate-block discriminator. */
function parseTagItem(raw) {
    const quoted = /^item=['"]([^'"]*)['"](?:\s+block=(\d+))?$/.exec(raw);
    if (quoted) {
        let item = quoted[1];
        try {
            item = decodeURIComponent(item);
        }
        catch (e) {
            item = quoted[1];
        }
        return { item, block: quoted[2] ? Number(quoted[2]) : undefined };
    }
    return { item: raw };
}
/** Canonical `relay-approve` item key shared by Markdown gates and the list. */
export function approvalItemFromFields(fields) {
    const picked = String(fields.item || fields.id || fields.action || '').trim();
    return picked || 'approval';
}
const APPROVAL_FIELD_NAMES = [
    'item', 'id', 'action', 'agent', 'target', 'host', 'scope',
    'risks', 'risk', 'constraints', 'isolation', 'title', 'summary',
];
/**
 * Split flattened inline `key: value key: value` approval fields onto lines.
 * Only lines that begin with a field are split so prose containing `item:` or
 * `target:` mid-sentence is not rewritten into phantom fields. `to:` is split
 * only when it introduces an agent handle (`to: @agent`) so a prose value like
 * `scope: drain traffic to: node-3` stays intact.
 */
export function splitApprovalFieldsInline(text) {
    const fieldNames = APPROVAL_FIELD_NAMES.join('|');
    const lineStartRe = new RegExp(`^\\s*(?:${fieldNames})\\s*:`, 'i');
    const toStartRe = /^\s*to\s*:\s*@[A-Za-z0-9_-]/i;
    return String(text || '').split('\n').map(line => {
        if (!lineStartRe.test(line) && !toStartRe.test(line))
            return line;
        return line
            .replace(new RegExp(`\\s+(?=(?:${fieldNames})\\s*:)`, 'gi'), '\n')
            .replace(/\s+(?=to\s*:\s*@[A-Za-z0-9_-])/gi, '\n');
    }).join('\n');
}
/** True when text carries at least one line-anchored approval field. */
export function hasApprovalFields(text) {
    const s = String(text || '');
    if (new RegExp(`(?:^|\\n)\\s*(?:${APPROVAL_FIELD_NAMES.join('|')})\\s*:`, 'i').test(s))
        return true;
    return /(?:^|\n)\s*to\s*:\s*@[A-Za-z0-9_-]/i.test(s);
}
const DECISION_TAG_PREFIX_RE = /^(?:(?:@[A-Za-z0-9_-]+|ok|okay|yes|actually|final|decision)\b[\s,:—-]*)*$/i;
const NOTE_SUFFIX_RE = /[，,]\s*(?:约束条件|原因)\s*[：:][\s\S]*?(?=\[(?:APPROVED|REJECTED)\s+#\d+|$)/i;
const TRAILING_TAG_INSTRUCTION_RE = /\b(?:to\s+(?:approve|reject|reply|send|use|post)|reply|use|post|format|example|copy|paste)\b/i;
const ZH_TAG_BLOCK_RE = /请勿|不要|禁止|不可|不能|不得|示例|例子|例如|比如|模板|格式|复制|粘贴|回复/;
const PREV_SENTENCE_INSTRUCTION_RE = /(?:[:：]\s*$|\b(?:format|example|e\.g\.|use|copy|paste|template|sample|reply)\b)/i;
/**
 * Item spans that may be masked as labels before blocker checks: known item
 * aliases, or the first parenthetical following a decision verb in a clause
 * with no known item (`Approved (after-hours)`).
 */
function maskableItemSpans(part, items, maskAliases, targetId) {
    const known = items.filter(it => itemRawAliases(it.raw, targetId).some(a => maskAliases.has(a)));
    if (known.length)
        return known;
    const masked = maskSpans(part, items);
    const verb = /\b(?:approve[sd]?|reject(?:s|ed)?)\b/i.exec(masked);
    if (!verb)
        return [];
    const verbEnd = Number(verb.index || 0) + verb[0].length;
    const firstAfter = items.find(it => it.index >= verbEnd);
    return firstAfter ? [firstAfter] : [];
}
/**
 * True when a tag's message carries a blocker in any clause not scoped to a
 * different item token (`If CI passes, [APPROVED #1]`, `Maybe later and
 * [APPROVED #1]`, `Not approved (sibling), [APPROVED #1 · target]`).
 */
function tagHasBlocker(cleaned, tagItem, targetId, knownAliases) {
    const wanted = tagItem ? approvalItemAliases(tagItem, targetId) : [];
    const maskAliases = new Set([...(knownAliases || []), ...wanted]);
    for (const sentence of splitDecisionSentences(cleaned)) {
        for (const part of sentenceClauses(sentence.text)) {
            const items = collectItemSpans(part);
            const maskable = maskableItemSpans(part, items, maskAliases, targetId);
            const masked = maskSpans(part, maskable);
            const blocker = NEGATION_RE.test(masked) || FUTURE_OR_CONDITIONAL_RE.test(masked)
                || MODAL_ANY_RE.test(masked) || MODAL_BEFORE_DECISION_RE.test(masked)
                || HOLD_OR_CANCEL_RE.test(masked) || DO_NOT_DECIDE_RE.test(masked)
                || NARRATION_RE.test(masked);
            if (!blocker)
                continue;
            const hasWanted = items.some(it => itemRawAliases(it.raw, targetId).some(a => wanted.includes(a)));
            const hasKnownSibling = items.some(it => itemRawAliases(it.raw, targetId).some(a => maskAliases.has(a)));
            if (wanted.length && hasKnownSibling && !hasWanted)
                continue;
            return true;
        }
    }
    return false;
}
/** Parse explicit `[APPROVED #id]` / `[APPROVED #id · item]` decision tags. */
function parseDecisionTags(body, knownAliases) {
    const tags = [];
    // Generated confirmation notes (`，约束条件：…` / `，原因：…`) are
    // constraints, not decision clauses; strip them only for generated
    // confirmations so a `?` or blocker word inside the note does not invalidate
    // the tag, while a hand-written `原因: hold off` still blocks.
    const generated = /(?:操作员已批准|操作员暂不批准)/.test(body);
    const cleaned = stripNonDecisionText(body);
    const cleanedForTags = generated ? cleaned.replace(NOTE_SUFFIX_RE, ' ') : cleaned;
    const blockerRaw = stripNonDecisionText(body, true);
    const blockerBase = generated ? blockerRaw.replace(NOTE_SUFFIX_RE, ' ') : blockerRaw;
    const tagsStripped = blockerBase.replace(/\[(?:APPROVED|REJECTED)\s+#\d+[^\]]*\]/gi, ' ');
    let prevSentence = '';
    const accepted = [];
    const tagSentences = splitDecisionSentences(cleanedForTags);
    for (let si = 0; si < tagSentences.length; si++) {
        const sentence = tagSentences[si];
        if (!sentence.text || sentence.question) {
            prevSentence = sentence.text || prevSentence;
            continue;
        }
        for (const part of sentenceClauses(sentence.text)) {
            const tagMatches = [...part.matchAll(/\[(APPROVED|REJECTED)\s+#(\d+)(?:\s*·\s*([^\]]+?))?\]/gi)];
            if (!tagMatches.length)
                continue;
            // The generated confirmation note (`，约束条件：…` / `，原因：…`) may
            // contain words like `not`, `after`, or `pending`; it constrains the
            // approval rather than negating it.
            const declaration = generated ? part.replace(NOTE_SUFFIX_RE, ' ') : part;
            const firstIdx = Number(tagMatches[0].index || 0);
            const prefix = declaration.slice(0, firstIdx).trim();
            // Only declaration-shaped tags count: a tag quoted inside an instruction
            // (`@se reply [APPROVED #1] to approve`, `Use [APPROVED #1]`, or a
            // markdown link) must never clear a gate.
            if (prefix && !DECISION_TAG_PREFIX_RE.test(prefix))
                continue;
            // A standalone empty-prefix tag is only a declaration at the start of a
            // message, never after preceding prose or a numbered-list marker.
            if (!prefix && prevSentence)
                continue;
            const lastTag = tagMatches[tagMatches.length - 1];
            const lastEnd = Number(lastTag.index || 0) + lastTag[0].length;
            const trailing = declaration.slice(lastEnd).trim();
            const trailingMasked = maskSpans(trailing, collectItemSpans(trailing));
            if (/^[(\[]/.test(trailing) || TRAILING_TAG_INSTRUCTION_RE.test(trailingMasked)
                || ZH_TAG_BLOCK_RE.test(trailingMasked)
                || HOLD_OR_CANCEL_RE.test(trailingMasked) || DO_NOT_DECIDE_RE.test(trailingMasked))
                continue;
            const trailingDecision = /^(?:(?:actually|final|decision|ok|okay|yes)\b[\s,:—-]*)*(approved|rejected)\b[\s,.;:!—-]*$/i.exec(trailingMasked);
            const trailingModifierOnly = /^(?:(?:actually|final|decision|ok|okay|yes)\b[\s,:—-]*)+$/i.test(trailingMasked);
            const trailingAllowed = !trailing
                || DECISION_CLAUSE_TAIL_RE.test(trailingMasked)
                || /^(?:操作员已批准|操作员暂不批准)/.test(trailingMasked)
                || !!trailingDecision
                || trailingModifierOnly;
            if (!trailingAllowed)
                continue;
            const withoutTags = declaration.replace(/\[(?:APPROVED|REJECTED)\s+#\d+[^\]]*\]/gi, ' ');
            const masked = maskSpans(withoutTags, collectItemSpans(withoutTags));
            if (NEGATION_RE.test(masked) || FUTURE_OR_CONDITIONAL_RE.test(masked)
                || MODAL_ANY_RE.test(masked) || NARRATION_RE.test(masked))
                continue;
            for (const m of tagMatches) {
                const refId = Number(m[2] || 0);
                if (refId <= 0)
                    continue;
                const tagAct = /^approv/i.test(m[1] || '') ? 'approve' : 'reject';
                if (trailingDecision && /^approv/i.test(trailingDecision[1] || '') !== (tagAct === 'approve'))
                    continue;
                const parsedItem = parseTagItem((m[3] || '').trim());
                if (tagHasBlocker(tagsStripped, parsedItem.item, refId, knownAliases))
                    continue;
                accepted.push({
                    tag: {
                        act: tagAct,
                        refId,
                        item: parsedItem.item,
                        block: parsedItem.block,
                    },
                    sentenceIdx: si,
                });
            }
        }
        prevSentence = sentence.text;
    }
    // Trailing sentences after a tag must be benign acknowledgements, another
    // explicit decision, or generated confirmation prose; `No.` / `I changed my
    // mind.` veto the tag.
    for (const entry of accepted) {
        let blocked = false;
        for (let j = entry.sentenceIdx + 1; j < tagSentences.length; j++) {
            const text = tagSentences[j].text.trim();
            if (!text)
                continue;
            const stripped = text.replace(/\[(?:APPROVED|REJECTED)\s+#\d+[^\]]*\]/gi, ' ').trim();
            if (!stripped)
                continue;
            const items = collectItemSpans(stripped);
            const maskable = items.filter(it => itemRawAliases(it.raw, entry.tag.refId).some(a => (knownAliases || new Set()).has(a)));
            const masked = maskSpans(stripped, maskable).trim();
            if (!masked)
                continue;
            if (DECISION_CLAUSE_TAIL_RE.test(masked))
                continue;
            if (/^(?:操作员已批准|操作员暂不批准)/.test(masked))
                continue;
            if (items.length > 0 && /\b(?:approve[sd]?|reject(?:s|ed)?)\b/i.test(masked))
                continue;
            blocked = true;
            break;
        }
        if (!blocked)
            tags.push(entry.tag);
    }
    return tags;
}
const NEGATION_RE = /\b(?:not|never|cannot)\b|\b\w+n['’]t\b/i;
const FUTURE_OR_CONDITIONAL_RE = /\b(?:tomorrow|later|after|until|unless|if|when|whenever|once|waiting|wait|pending|provided|assuming|as\s+long\s+as|subject\s+to|contingent\s+on|before)\b/i;
const MODAL_ANY_RE = /\b(?:will|would|shall|should|could|can|may|might|going\s+to|gonna|maybe|perhaps)\b/i;
const MODAL_BEFORE_DECISION_RE = /\b(?:will|would|shall|should|could|can|may|might|going\s+to|gonna|need|needs|needed|plan|plans|planned|planning|expect|expects|expected|hope|hoping|maybe|perhaps)\b[^.!?\n;]{0,24}\b(?:approve[sd]?|reject(?:s|ed)?)\b/i;
const DECISION_PREFIX_RE = /^(?:(?:@[A-Za-z0-9_-]+|ok|okay|yes|actually|final|decision|i|we)\b[\s,:—-]*)*$/i;
const DECISION_HEAD_RE = /^(?:(?:@[A-Za-z0-9_-]+|ok|okay|yes|actually|final|decision|i|we)\b[\s,:—-]*)*(?:approve[sd]?|reject(?:s|ed)?)\b/i;
const COPULA_BETWEEN_RE = /^(?:(?:is|are|be)\b[\s,:—-]*)?$/i;
const NARRATION_RE = /\b(?:was|were|has\s+been|have\s+been|had\s+been|is\s+being|got|gets|applied|failed|broke|broken|reverted|merged|shipped|deployed|executed|completed|finished|landed|passed|started|pending|waiting|stuck|blocked|investigated|reported|received)\b/i;
const DECISION_CLAUSE_TAIL_RE = /^[\s,.;:!—-]*(?:(?:go(?:\s+ahead)?|proceed|continue|now|please|thanks|thank\s+you|ok|okay|yes|done|confirmed?|and|or|&|\+)[\s,.;:!—-]*)*$/i;
const HOLD_OR_CANCEL_RE = /\b(?:hold(?:\s+off)?|cancel(?:led|ed)?|abort(?:ed)?|stop|wait(?:ing)?|not\s+yet|on\s+hold|reconsider|revert(?:ed)?|disregard|never\s*mind|do\s+not\s+proceed|don['’]t\s+proceed)\b/i;
const DO_NOT_DECIDE_RE = /\b(?:do\s+not|don['’]t|never)\s+(?:approve|reject)\b/i;
const NON_DECISION_CONTEXT_RE = /\b(?:please|let|lets|need|needs|needed|must|should|shall|will|would|can|could|may|might|review|reviews|reviewed|reviewing|consider|considering|discuss|asking|ask)\b/i;
/**
 * Replace inline code spans of any backtick-run length with spaces.
 */
function maskInlineCode(text) {
    let out = '';
    let i = 0;
    while (i < text.length) {
        if (text[i] !== '`') {
            out += text[i++];
            continue;
        }
        let j = i;
        while (j < text.length && text[j] === '`')
            j++;
        const run = j - i;
        let c = j;
        let found = -1;
        while (c < text.length) {
            if (text[c] === '`') {
                let k = c;
                while (k < text.length && text[k] === '`')
                    k++;
                if (k - c === run) {
                    found = c;
                    break;
                }
                c = k;
            }
            else
                c++;
        }
        if (found < 0) {
            out += text.slice(i, j);
            i = j;
            continue;
        }
        out += ' '.repeat(found + run - i);
        i = found + run;
    }
    return out;
}
/**
 * Remove code fences, inline code, directive names (`relay-approve`), quoted
 * spans, and blockquotes so prose that mentions a directive or quotes a
 * decision is never mistaken for an explicit operator decision. With
 * `keepQuoted` the raw text is kept for blocker detection so conditions/holds
 * inside quotes or code still veto a decision.
 */
function stripNonDecisionText(body, keepQuoted = false) {
    if (keepQuoted)
        return String(body || '');
    const lines = String(body || '').split('\n');
    const kept = [];
    let fence = null;
    let inBlockquote = false;
    for (const line of lines) {
        if (fence) {
            const trimmed = line.trim();
            if (trimmed.length >= fence.length && trimmed.split('').every(c => c === fence[0]))
                fence = null;
            kept.push('');
            continue;
        }
        const open = /^ {0,3}(`{3,}|~{3,})/.exec(line);
        if (open) {
            const marker = open[1];
            const rest = line.slice(open[0].length);
            const closesInline = new RegExp(`${marker[0]}{${marker.length},}[ \\t]*$`).test(rest);
            if (!closesInline)
                fence = marker;
            kept.push('');
            continue;
        }
        if (/^\s*>/.test(line)) {
            inBlockquote = true;
            kept.push('');
            continue;
        }
        if (inBlockquote) {
            if (!line.trim()) {
                inBlockquote = false;
                kept.push('');
                continue;
            }
            kept.push('');
            continue;
        }
        if (/^(?: {4}|\t)/.test(line)) {
            kept.push('');
            continue;
        }
        kept.push(line);
    }
    return maskInlineCode(kept.join('\n'))
        .replace(/"[^"\n]*"/g, ' ')
        .replace(/(^|[\s(])'[^'\n]*'(?=$|[\s).,!?])/g, ' ')
        .replace(/\brelay-approv(?:e|al)\b/gi, ' ');
}
/** Collect complete `(item)` and `「item」` tokens with their source spans. */
function collectItemSpans(text) {
    const items = [];
    for (const m of text.matchAll(/\(((?:[^()\n]|\([^()\n]*\)){1,160})\)/g)) {
        const idx = Number(m.index || 0);
        items.push({ raw: (m[1] || '').trim(), index: idx, end: idx + m[0].length });
    }
    for (const m of text.matchAll(/「([^」\n]{1,160})」/g)) {
        const idx = Number(m.index || 0);
        items.push({ raw: (m[1] || '').trim(), index: idx, end: idx + m[0].length });
    }
    return items.sort((a, b) => a.index - b.index);
}
function maskSpans(text, spans) {
    if (!spans.length)
        return text;
    let out = '';
    let pos = 0;
    for (const s of spans) {
        if (s.index < pos)
            continue;
        out += text.slice(pos, s.index) + ' '.repeat(s.end - s.index);
        pos = s.end;
    }
    return out + text.slice(pos);
}
/** Extract complete `(item)` and `「item」` tokens from a message body. */
function extractItemTokens(body) {
    return collectItemSpans(body).map(it => it.raw);
}
/** Split sentences without breaking inside `(...)` / `「...」` item tokens. */
function splitDecisionSentences(text) {
    const out = [];
    let buf = '';
    let depth = 0;
    for (let i = 0; i < text.length; i++) {
        const ch = text[i];
        if (ch === '(' || ch === '「' || ch === '[')
            depth++;
        else if ((ch === ')' || ch === '」' || ch === ']') && depth > 0)
            depth--;
        buf += ch;
        if (depth === 0 && (ch === '.' || ch === '!' || ch === '?' || ch === ';' || ch === '\n')) {
            const t = buf.trim();
            if (t)
                out.push({ text: t, question: ch === '?' });
            buf = '';
        }
    }
    const rest = buf.trim();
    if (rest)
        out.push({ text: rest, question: /\?\s*$/.test(rest) });
    return out;
}
/** Split a sentence on top-level `,` / `—` / `--` / `but` / `and` boundaries. */
function splitDecisionClauses(sentence) {
    const parts = [];
    let buf = '';
    let depth = 0;
    let nextConj = false;
    for (let i = 0; i < sentence.length; i++) {
        const ch = sentence[i];
        if (ch === '(' || ch === '「' || ch === '[')
            depth++;
        else if ((ch === ')' || ch === '」' || ch === ']') && depth > 0)
            depth--;
        if (depth === 0) {
            if (ch === ',' || ch === '—' || (ch === '-' && sentence[i + 1] === '-')) {
                const t = buf.trim();
                if (t)
                    parts.push({ text: t, viaConj: nextConj });
                buf = '';
                nextConj = false;
                if (ch === '-')
                    i++;
                continue;
            }
            const atWord = (word) => sentence.slice(i, i + word.length).toLowerCase() === word
                && !/[A-Za-z]/.test(sentence[i - 1] || '')
                && !/[A-Za-z]/.test(sentence[i + word.length] || '');
            if (atWord('but') || atWord('and')) {
                const t = buf.trim();
                if (t)
                    parts.push({ text: t, viaConj: nextConj });
                buf = '';
                nextConj = true;
                i += 2;
                continue;
            }
        }
        buf += ch;
    }
    const rest = buf.trim();
    if (rest)
        parts.push({ text: rest, viaConj: nextConj });
    return parts;
}
/** Split unpunctuated multi-decision sequences (`Rejected (a) approved (b)`). */
function splitVerbItemPairs(part) {
    const items = collectItemSpans(part);
    if (!items.length)
        return [part];
    const masked = maskSpans(part, items);
    const verbs = [...masked.matchAll(/\b(?:approve[sd]?|reject(?:s|ed)?)\b/gi)];
    if (verbs.length <= 1)
        return [part];
    const cuts = [];
    for (const v of verbs) {
        const idx = Number(v.index || 0);
        if (idx > 0 && items.some(it => it.end <= idx))
            cuts.push(idx);
    }
    if (!cuts.length)
        return [part];
    const out = [];
    let start = 0;
    for (const cut of cuts) {
        if (cut <= start)
            continue;
        const seg = part.slice(start, cut).trim();
        if (seg)
            out.push(seg);
        start = cut;
    }
    const tail = part.slice(start).trim();
    if (tail)
        out.push(tail);
    return out;
}
/** Keep item-only or plain predicate tails attached to their governing verb clause. */
function sentenceClauses(sentence) {
    const merged = [];
    for (const { text: rawPart, viaConj } of splitDecisionClauses(sentence)) {
        for (const part of splitVerbItemPairs(rawPart)) {
            const items = collectItemSpans(part);
            const masked = maskSpans(part, items);
            const hasVerb = /\b(?:approve[sd]?|reject(?:s|ed)?)\b/i.test(masked);
            const remainder = masked.replace(/[\s,&+—\-.:;!?]/g, '');
            const itemOnlyTail = items.length > 0 && !remainder;
            const blocker = NEGATION_RE.test(masked)
                || FUTURE_OR_CONDITIONAL_RE.test(masked)
                || MODAL_ANY_RE.test(masked)
                || MODAL_BEFORE_DECISION_RE.test(masked);
            const narration = NARRATION_RE.test(masked);
            const prevHasItems = merged.length ? collectItemSpans(merged[merged.length - 1]).length > 0 : false;
            let merge = false;
            if (!hasVerb && merged.length) {
                if (itemOnlyTail)
                    merge = true;
                else if (items.length === 0) {
                    if (blocker)
                        merge = true;
                    else if (narration)
                        merge = viaConj || !prevHasItems;
                    else
                        merge = true;
                }
            }
            if (merge)
                merged[merged.length - 1] += (viaConj ? ' and ' : ' ') + part;
            else
                merged.push(part);
        }
    }
    return merged;
}
function parseDecisionClause(raw) {
    const text = raw.trim();
    if (!text)
        return null;
    const items = collectItemSpans(text);
    const masked = maskSpans(text, items);
    if (NEGATION_RE.test(masked))
        return null;
    if (FUTURE_OR_CONDITIONAL_RE.test(masked) || MODAL_BEFORE_DECISION_RE.test(masked))
        return null;
    const verbs = [];
    for (const m of masked.matchAll(/\b(approve[sd]?|reject(?:s|ed)?)\b/gi)) {
        const idx = Number(m.index || 0);
        verbs.push({ act: /^approv/i.test(m[1] || '') ? 'approve' : 'reject', index: idx, end: idx + m[0].length });
    }
    if (!verbs.length)
        return null;
    return { masked, verbs, items };
}
/**
 * Split a message into explicit decision clauses. Questions, negated clauses,
 * future/conditional clauses, and status narration are dropped entirely so
 * ordinary comments (`still waiting on relay-approve`, `Can I approve this
 * tomorrow?`, `I will approve after CI is green`, `Not approved (seed)`) never
 * resolve. Item names are masked before those checks so names like
 * `pending-migration` or `not-ready` stay valid.
 */
function extractDecisionClauses(body) {
    const cleaned = stripNonDecisionText(body);
    const out = [];
    for (const sentence of splitDecisionSentences(cleaned)) {
        if (!sentence.text || sentence.question)
            continue;
        let narrated = false;
        for (const part of sentenceClauses(sentence.text)) {
            const clause = parseDecisionClause(part);
            if (clause) {
                // `The PR was reviewed and approved (item)` / `Please review and
                // approve (item)` split into a context clause and a bare second
                // clause; earlier narration or request context vetoes the coordinated
                // predicate so status prose/instructions never resolve a gate.
                if (!narrated)
                    out.push(clause);
                continue;
            }
            const partItems = collectItemSpans(part);
            const partMasked = maskSpans(part, partItems);
            if (NARRATION_RE.test(partMasked)
                || NON_DECISION_CONTEXT_RE.test(partMasked))
                narrated = true;
        }
    }
    return out;
}
/** Pick the decision verb governing an item token within its own clause. */
function actForClauseItem(clause, item) {
    if (!clause.verbs.length)
        return null;
    let before = null;
    let after = null;
    for (const v of clause.verbs) {
        if (v.index <= item.index) {
            if (!before || v.index > before.index)
                before = v;
        }
        else if (!after || v.index < after.index) {
            after = v;
        }
    }
    const best = before || after;
    if (!best)
        return null;
    const verbText = clause.masked.slice(best.index, best.end);
    // An imperative verb addressed to an agent (`@se approve (item)`) or a
    // request (`Please approve (item)`, `Approve now`) is not an operator
    // decision; only past-tense (`Approved`) or first-person declarative
    // (`I approve`) verbs count.
    const mentionImperative = (prefix) => /@[A-Za-z0-9_-]/.test(prefix) && !/ed$/i.test(verbText);
    const verbAllowed = (prefix) => /ed$/i.test(verbText) || /(?:^|\s)(?:i|we)\s*$/i.test(prefix);
    if (best === before) {
        const prefix = clause.masked.slice(0, best.index).trim();
        if (!DECISION_PREFIX_RE.test(prefix) && !DECISION_HEAD_RE.test(prefix))
            return null;
        if (mentionImperative(prefix))
            return null;
        if (NARRATION_RE.test(prefix))
            return null;
        if (!verbAllowed(prefix))
            return null;
        const between = clause.masked.slice(best.end, item.index).trim();
        const betweenAllowed = /^(?:[\s,.;:!—-]|and|or|&|\+)*$/i;
        if (!betweenAllowed.test(between))
            return null;
        const earlierItems = clause.items.filter(it => it.index >= best.end && it.end <= item.index && it.index !== item.index);
        if (earlierItems.length > 0 && !/(?:\band\b|\bor\b|&|\+)/i.test(between))
            return null;
        const tail = clause.masked.slice(item.end).trim();
        if (!DECISION_CLAUSE_TAIL_RE.test(tail))
            return null;
    }
    else {
        const prefix = clause.masked.slice(0, item.index).trim();
        if (prefix && !DECISION_PREFIX_RE.test(prefix))
            return null;
        if (mentionImperative(prefix))
            return null;
        if (!verbAllowed(prefix))
            return null;
        const between = clause.masked.slice(item.end, best.index).trim();
        if (!COPULA_BETWEEN_RE.test(between))
            return null;
        const tail = clause.masked.slice(best.end).trim();
        if (!DECISION_CLAUSE_TAIL_RE.test(tail))
            return null;
    }
    if (NARRATION_RE.test(clause.masked.slice(best.end)))
        return null;
    return best.act;
}
const BARE_DECISION_PREFIX_RE = /^(?:(?:ok|okay|yes|actually|final|decision|i|we)\b[\s,:—-]*)*$/i;
const BARE_DECISION_TAIL_RE = /^(?:[\s,.;:!—-]*(?:go(?:\s+ahead)?|proceed|continue|now|thanks|thank\s+you))*[\s.!?]*$/i;
/**
 * Bare (no item token) direct reply must be a decision-headed clause with no
 * extra instruction prose (`@se approve the design` is a task dispatch, not an
 * operator decision).
 */
function bareDecisionAct(clause) {
    const acts = new Set();
    for (const v of clause.verbs) {
        const before = clause.masked.slice(0, v.index).trim();
        if (!BARE_DECISION_PREFIX_RE.test(before))
            continue;
        if (NARRATION_RE.test(before))
            continue;
        const verbText = clause.masked.slice(v.index, v.end);
        if (!/ed$/i.test(verbText) && !/(?:^|\s)(?:i|we)\s*$/i.test(before))
            continue;
        const after = clause.masked.slice(v.end).trim();
        if (NARRATION_RE.test(after))
            continue;
        if (!BARE_DECISION_TAIL_RE.test(after))
            continue;
        acts.add(v.act);
    }
    return acts.size === 1 ? [...acts][0] : null;
}
/** Collect the single unambiguous act from matching clause items. */
function actForItems(clauses, wantedAliases, targetId) {
    const acts = new Set();
    for (const clause of clauses) {
        for (const it of clause.items) {
            const tokAliases = approvalItemAliases(it.raw, targetId);
            if (!wantedAliases.some(a => tokAliases.includes(a)))
                continue;
            const act = actForClauseItem(clause, it);
            if (act)
                acts.add(act);
        }
    }
    return acts.size === 1 ? [...acts][0] : null;
}
/** True when the target item also appears in a negated/conditional/narrated clause. */
function targetItemHasBlockedMention(body, wantedAliases, targetId, knownAliases) {
    const cleaned = stripNonDecisionText(body, true);
    const maskAliases = new Set([...(knownAliases || []), ...wantedAliases]);
    let anyTargetMatched = false;
    let decisionSentenceIdx = -1;
    const sentences = splitDecisionSentences(cleaned);
    for (let si = 0; si < sentences.length; si++) {
        const sentence = sentences[si];
        if (sentence.question)
            continue;
        const parts = sentenceClauses(sentence.text).map(part => {
            const items = collectItemSpans(part);
            const targetSpans = items.filter(it => {
                const tokAliases = itemRawAliases(it.raw, targetId);
                return wantedAliases.some(a => tokAliases.includes(a));
            });
            const maskable = maskableItemSpans(part, items, maskAliases, targetId);
            return { items, matched: targetSpans.length > 0, masked: maskSpans(part, maskable) };
        });
        const sentenceHasTarget = parts.some(p => p.matched);
        let seenTarget = false;
        for (const { items, matched, masked } of parts) {
            if (!matched) {
                // Clauses about another known item (e.g. `Not approved (sibling)`)
                // stay isolated; arbitrary parenthetical prose does not bypass checks.
                const knownSibling = items.some(it => itemRawAliases(it.raw, targetId).some(a => maskAliases.has(a)));
                if (knownSibling)
                    continue;
                // A blocker clause without an item token (`Approved (x). Do not
                // proceed.` / `Hold off until review.` / `Only if CI passes.`) still
                // vetoes the decision. Negation only vetoes from a separate sentence so
                // `Not rejected — approved (x)` remains an approval.
                if (HOLD_OR_CANCEL_RE.test(masked) || DO_NOT_DECIDE_RE.test(masked)
                    || FUTURE_OR_CONDITIONAL_RE.test(masked)
                    || MODAL_BEFORE_DECISION_RE.test(masked) || MODAL_ANY_RE.test(masked))
                    return true;
                if (!sentenceHasTarget && NEGATION_RE.test(masked))
                    return true;
                // A coordinated decision predicate without an item token (`Approved
                // (x) and rejected`, `Approved (x), but rejected`) conflicts with the
                // item decision. A negated earlier predicate (`Not rejected —
                // approved (x)`) is a sibling statement and stays allowed.
                if (/\b(?:approve[sd]?|reject(?:s|ed)?)\b/i.test(masked)
                    && (sentenceHasTarget ? (seenTarget || !NEGATION_RE.test(masked)) : anyTargetMatched))
                    return true;
                continue;
            }
            seenTarget = true;
            anyTargetMatched = true;
            if (decisionSentenceIdx < 0)
                decisionSentenceIdx = si;
            if (NEGATION_RE.test(masked) || FUTURE_OR_CONDITIONAL_RE.test(masked)
                || MODAL_BEFORE_DECISION_RE.test(masked) || MODAL_ANY_RE.test(masked)
                || NARRATION_RE.test(masked) || HOLD_OR_CANCEL_RE.test(masked))
                return true;
            if (decisionSentenceIdx < 0)
                decisionSentenceIdx = si;
        }
    }
    if (decisionSentenceIdx >= 0) {
        for (let j = decisionSentenceIdx + 1; j < sentences.length; j++) {
            const text = sentences[j].text.trim();
            if (!text)
                continue;
            const items = collectItemSpans(text);
            const maskable = items.filter(it => itemRawAliases(it.raw, targetId).some(a => maskAliases.has(a)));
            const masked = maskSpans(text, maskable).trim();
            if (!masked)
                continue;
            if (DECISION_CLAUSE_TAIL_RE.test(masked))
                continue;
            if (/^(?:操作员已批准|操作员暂不批准)/.test(masked))
                continue;
            // Another explicit item decision sentence (`Rejected (other).`) is valid.
            if (items.some(it => itemRawAliases(it.raw, targetId).some(a => maskAliases.has(a)))
                && /\b(?:approve[sd]?|reject(?:s|ed)?)\b/i.test(masked))
                continue;
            return true;
        }
    }
    return false;
}
/**
 * Extract `relay-approve` block bodies from a narrative. Supports multiline
 * backtick/tilde fences, single-line flattened blocks (` ```relay-approve id:
 * cleanup target: node-2``` `), and unclosed flattened tails.
 */
export function extractApprovalBlocks(nar) {
    const lines = String(nar || '').split('\n');
    const blocks = [];
    let otherFence = null;
    for (let i = 0; i < lines.length; i++) {
        const line = lines[i];
        if (otherFence) {
            const trimmed = line.trim();
            if (trimmed.length >= otherFence.length
                && trimmed.split('').every(c => c === otherFence[0]))
                otherFence = null;
            continue;
        }
        const otherOpen = /^ {0,3}(`{3,}|~{3,})[ \t]*([^\s`]*)/.exec(line);
        if (otherOpen && !/^relay-approve$/i.test(otherOpen[2] || '')) {
            const fence = otherOpen[1];
            const rest = line.slice(otherOpen[0].length);
            const closesInline = new RegExp(`^[ \\t]*${fence[0]}{${fence.length},}[ \\t]*$`).test(rest);
            if (!closesInline)
                otherFence = fence;
            continue;
        }
        const open = /^ {0,3}(`{3,}|~{3,})[ \t]*relay-approve(?=[ \t]|$)[ \t]*(.*)$/i.exec(line);
        if (open) {
            const fence = open[1];
            const rawRest = (open[2] || '').trim();
            const closeRe = new RegExp(`[ \\t]*${fence[0]}{${fence.length},}[ \\t]*`);
            const closeMatch = closeRe.exec(rawRest);
            const content = closeMatch ? rawRest.slice(0, closeMatch.index).trim() : rawRest;
            if (rawRest && !content)
                continue; // closed empty fence
            if (content) {
                if (hasApprovalFields(content))
                    blocks.push(content);
                if (closeMatch) {
                    const remainder = rawRest.slice(closeMatch.index + closeMatch[0].length);
                    if (remainder.trim())
                        scanInlineApprovalBlocks(remainder, blocks);
                }
                continue;
            }
            const bodyLines = [];
            let closed = false;
            for (let j = i + 1; j < lines.length; j++) {
                const candidate = lines[j].trim();
                const isClose = candidate.length >= fence.length
                    && candidate.split('').every(c => c === fence[0]);
                if (isClose) {
                    i = j;
                    closed = true;
                    break;
                }
                bodyLines.push(lines[j]);
            }
            if (!closed)
                i = lines.length;
            const body = bodyLines.join('\n').trim();
            if (body && hasApprovalFields(body))
                blocks.push(body);
            continue;
        }
        // Inline flattened block(s) on this line.
        scanInlineApprovalBlocks(line, blocks);
    }
    return blocks;
}
/** Scan a line segment for one or more inline flattened relay-approve blocks. */
function scanInlineApprovalBlocks(line, blocks) {
    const spans = [];
    for (const m of line.matchAll(/(`{3,}|~{3,})[ \t]*relay-approve(?=[ \t])[ \t]+([^\n]*?)[ \t]*\1/gi)) {
        const s = Number(m.index || 0);
        spans.push([s, s + m[0].length]);
        const body = (m[2] || '').trim();
        if (body && hasApprovalFields(body))
            blocks.push(body);
    }
    for (const m of line.matchAll(/(`{3,}|~{3,})[ \t]*relay-approve(?=[ \t])[ \t]+(.+)$/gi)) {
        const s = Number(m.index || 0);
        const e = s + m[0].length;
        if (spans.some(([a, b]) => s < b && e > a))
            continue;
        const body = (m[2] || '').trim().replace(/[ \t]*(`{3,}|~{3,})[ \t]*$/, '').trim();
        if (body && hasApprovalFields(body))
            blocks.push(body);
    }
}
/** Parse `key: value` fields from one approval block (flattened or multiline). */
export function approvalBlockFields(block) {
    const normalized = splitApprovalFieldsInline(block);
    const fields = {};
    for (const line of normalized.split('\n')) {
        const m = /^\s*([A-Za-z_][A-Za-z0-9_-]*)\s*:\s*(.+?)\s*$/.exec(line);
        if (m)
            fields[m[1].toLowerCase()] = m[2].trim();
    }
    return fields;
}
function approvalBlockItems(nar, msgId) {
    return extractApprovalBlocks(nar).map(block => {
        const f = approvalBlockFields(block);
        return approvalItemFromFields({ item: f.item, id: f.id, action: f.action });
    });
}
/** Item span aliases, tolerating display labels like `item (block 1)`. */
function itemRawAliases(raw, msgId) {
    const aliases = approvalItemAliases(raw, msgId);
    const m = /^(.*?)\s*\(block\s+\d+\)$/i.exec(String(raw || ''));
    if (m)
        return [...aliases, ...approvalItemAliases(m[1].trim(), msgId)];
    return aliases;
}
/** Item names that refer to the same approval block (default label alias). */
function approvalItemAliases(item, msgId) {
    const t = String(item || '').trim();
    if (!t)
        return [];
    const legacy = `Approval request #${msgId}`;
    if (t === 'approval')
        return ['approval', legacy];
    if (t === legacy)
        return [t, 'approval'];
    return [t];
}
/**
 * True when one message carries multiple approval blocks sharing the same
 * item label (including legacy default aliases), requiring a block tag.
 */
export function isAmbiguousApprovalItem(messages, msgId, item) {
    const list = Array.isArray(messages) ? messages : [];
    const target = list.find(m => Number(m?.id) === Number(msgId));
    if (!target)
        return false;
    const items = approvalBlockItems(unwrapNarrative(target.body), Number(msgId));
    const aliases = approvalItemAliases(item, Number(msgId));
    const count = items.filter(it => approvalItemAliases(it, Number(msgId)).some(a => aliases.includes(a))).length;
    return count > 1;
}
/**
 * Find the authoritative human decision that resolves a specific approval
 * request `(msgId, item)`, if any. Resolution requires an explicit decision:
 *   - `[APPROVED #msgId]` / `[REJECTED #msgId]` (all items of that message), or
 *     `[APPROVED #msgId · item]` with an exact item match;
 *   - a direct lead reply to `msgId` with an explicit decision clause
 *     (`Approved (<item>)`, `Rejected (<item>)`) scoped to that clause, or an
 *     unambiguous bare decision on a single-item request;
 *   - a legacy root-level `Approved (<item>)` reply with an exact item match,
 *     only when that item name is unique among approval blocks in the root.
 * A normal comment in the same root, a question, a future/conditional
 * statement, a directive mention, or a negated clause never resolves a pending
 * approval, and item matching is exact rather than substring-based. The latest
 * decision by message id wins when multiple human decisions match.
 */
export function findApprovalDecision(messages, msgId, item, blockIndex) {
    const list = Array.isArray(messages) ? messages : [];
    const targetId = Number(msgId || 0);
    if (targetId <= 0)
        return null;
    const byId = new Map();
    for (const m of list)
        if (m && Number(m.id) > 0)
            byId.set(Number(m.id), m);
    const rootOf = buildRootOf(byId);
    const target = byId.get(targetId);
    const rid = target ? rootOf(target) : targetId;
    const targetItems = target ? approvalBlockItems(unwrapNarrative(target.body), targetId) : [];
    const itemCount = targetItems.length || 1;
    const baseAliases = approvalItemAliases(item, targetId);
    const targetItemMatches = targetItems.filter(it => approvalItemAliases(it, targetId).some(a => baseAliases.includes(a)));
    // Two blocks in the same message with the same item label need a block
    // discriminator (`item #<1-based block>`) so an item-only tag or direct reply
    // cannot clear a sibling silently.
    const targetItemAmbiguous = targetItemMatches.length > 1;
    const wantedAliases = baseAliases;
    const wanted = baseAliases[0] || String(item || '').trim();
    let rootAliasCache = null;
    const getRootAliases = () => {
        if (rootAliasCache)
            return rootAliasCache;
        rootAliasCache = new Set(baseAliases);
        if (rid > 0) {
            for (const m of list) {
                if (!m || !Number(m.id))
                    continue;
                if (rootOf(m) !== rid)
                    continue;
                if (m.kind === 'review_escalation') {
                    const escItem = `Review SLA escalation (#${Number(m.reply_to || m.id || 0)})`;
                    for (const a of approvalItemAliases(escItem, Number(m.id)))
                        rootAliasCache.add(a);
                    continue;
                }
                for (const it of approvalBlockItems(unwrapNarrative(m.body), Number(m.id))) {
                    for (const a of approvalItemAliases(it, Number(m.id)))
                        rootAliasCache.add(a);
                }
            }
        }
        return rootAliasCache;
    };
    const targetAncestors = new Set();
    if (target) {
        let cur = target;
        let guard = 0;
        while (cur && guard++ < 20) {
            const parentId = Number(cur.reply_to || 0);
            if (parentId > 0)
                targetAncestors.add(parentId);
            if (!byId.has(parentId))
                break;
            cur = byId.get(parentId);
        }
    }
    // Count matching approval blocks (not messages) across the root so an
    // identical item name in another message or sibling block stays ambiguous.
    // Computed lazily: only the legacy root-level fallback needs it.
    let rootSameItemCount = -1;
    const countRootSameItems = () => {
        if (rootSameItemCount >= 0)
            return rootSameItemCount;
        rootSameItemCount = 0;
        if (rid > 0 && wanted) {
            for (const m of list) {
                if (!m || !Number(m.id))
                    continue;
                if (rootOf(m) !== rid)
                    continue;
                if (m.kind === 'review_escalation') {
                    const escItem = `Review SLA escalation (#${Number(m.reply_to || m.id || 0)})`;
                    if (approvalItemAliases(escItem, Number(m.id)).some(a => baseAliases.includes(a)))
                        rootSameItemCount++;
                    continue;
                }
                const nar = unwrapNarrative(m.body);
                for (const it of approvalBlockItems(nar, Number(m.id))) {
                    const aliases = approvalItemAliases(it, Number(m.id));
                    if (aliases.some(a => baseAliases.includes(a)))
                        rootSameItemCount++;
                }
            }
        }
        return rootSameItemCount;
    };
    let best = null;
    let bestId = 0;
    for (const lm of list) {
        if (!lm || String(lm.from || '') !== 'lead')
            continue;
        const lid = Number(lm.id || 0);
        if (lid <= targetId)
            continue;
        const lb = String(lm.body || '');
        const tags = parseDecisionTags(lb, getRootAliases());
        const tagsForTarget = tags.filter(t => t.refId === targetId);
        let tagAct = null;
        let tagConflict = false;
        if (tagsForTarget.length) {
            const allItems = tagsForTarget.filter(t => !t.item);
            const specific = tagsForTarget.filter(t => !!t.item && wantedAliases.includes(t.item)
                && (!targetItemAmbiguous || (blockIndex !== undefined && t.block === blockIndex + 1)));
            const pool = specific.length ? specific : allItems;
            if (pool.length) {
                const acts = new Set(pool.map(t => t.act));
                if (acts.size === 1)
                    tagAct = pool[pool.length - 1].act;
                else
                    tagConflict = true;
            }
        }
        if (tagConflict)
            continue;
        const clauseBody = lb.replace(/\[(?:APPROVED|REJECTED)\s+#\d+[^\]]*\]/gi, ' ');
        const cleaned = stripNonDecisionText(clauseBody);
        const clauses = extractDecisionClauses(clauseBody);
        let clauseAct = null;
        if (clauses.length) {
            const bodyItems = extractItemTokens(cleaned);
            const replyTo = Number(lm.reply_to || 0);
            if (replyTo === targetId) {
                if (bodyItems.length > 0) {
                    // Any explicit item token must name this exact item; never fall back
                    // to resolving on a different/partial item name or a verb-less mention.
                    // Duplicate labels in one message require the structured tag block.
                    if (!targetItemAmbiguous)
                        clauseAct = actForItems(clauses, wantedAliases, targetId);
                }
                else if (itemCount <= 1) {
                    const quotedTokens = [...lb.matchAll(/["'`]([^"'`\n]{1,160})["'`]/g)]
                        .map(m => (m[1] || '').trim()).filter(Boolean);
                    const quotedConflicts = quotedTokens.some(q => !approvalItemAliases(q, targetId).some(a => wantedAliases.includes(a)));
                    if (!quotedConflicts) {
                        const acts = new Set();
                        for (const clause of clauses) {
                            const a = bareDecisionAct(clause);
                            if (a)
                                acts.add(a);
                        }
                        if (acts.size === 1)
                            clauseAct = [...acts][0];
                    }
                }
            }
            else if ((replyTo === rid || targetAncestors.has(replyTo)) && rid > 0 && rid !== targetId) {
                const legacyShape = /^\s*(?:@[A-Za-z0-9_-]+\s+)?(?:approved|rejected)\b/i.test(cleaned);
                if (legacyShape && !targetItemAmbiguous && countRootSameItems() <= 1 && bodyItems.length > 0) {
                    clauseAct = actForItems(clauses, wantedAliases, targetId);
                }
            }
            if (clauseAct && targetItemHasBlockedMention(clauseBody, wantedAliases, targetId, getRootAliases()))
                clauseAct = null;
        }
        if (tagAct && clauseAct && tagAct !== clauseAct)
            continue;
        const act = clauseAct || tagAct;
        if (!act)
            continue;
        if (lid >= bestId) {
            best = { msg: lm, act };
            bestId = lid;
        }
    }
    return best;
}
/**
 * Collect all unresolved `relay-approve` requests and `review_escalation`
 * decisions across the canonical state window into one centralized list
 * (enforces TLA+ `invApprovalsCentralized` and `invNoSilentApprovalResolution`).
 */
export function collectPendingApprovals(messages, apLocks, nowMs = Date.now()) {
    const list = Array.isArray(messages) ? messages : [];
    const byId = new Map();
    for (const m of list)
        if (m && Number(m.id) > 0)
            byId.set(Number(m.id), m);
    const rootOf = buildRootOf(byId);
    // Track the latest report per root to close review SLA escalations; approval
    // decisions are resolved per item through `findApprovalDecision` so a normal
    // operator comment in the same root cannot silently clear pending gates.
    const latestReportByRoot = new Map();
    for (const m of list) {
        if (!m || !Number(m.id))
            continue;
        const rid = rootOf(m);
        const mid = Number(m.id);
        if (m.kind === 'report' && mid > (latestReportByRoot.get(rid) || 0)) {
            latestReportByRoot.set(rid, mid);
        }
    }
    const isItemResolved = (mid, item, lockId, blockIndex, ambiguous) => {
        if (findApprovalDecision(list, mid, item, blockIndex))
            return true;
        if (apLocks) {
            const lockKeys = [lockId];
            // Legacy per-item lock keys are only safe for unambiguous labels.
            if (!ambiguous) {
                for (const alias of approvalItemAliases(item, mid))
                    lockKeys.push(`${mid}:${alias}`);
            }
            for (const key of lockKeys) {
                const lock = apLocks[key];
                if (lock && (!lock.ts || nowMs - Number(lock.ts) < 24 * 3600 * 1000))
                    return true;
            }
        }
        return false;
    };
    const out = [];
    for (const m of list) {
        if (!m || !Number(m.id))
            continue;
        const mid = Number(m.id);
        const rid = rootOf(m);
        const tid = (m.kind === 'report' || m.kind === 'review_escalation') && Number(m.reply_to || 0) > 0
            ? Number(m.reply_to)
            : mid;
        const ts = Number(m.ts || 0);
        if (m.kind === 'review_escalation') {
            const closedByReport = (latestReportByRoot.get(rid) || 0) > mid;
            const escItem = `Review SLA escalation (#${m.reply_to || mid})`;
            if (closedByReport || isItemResolved(mid, escItem, `esc:${mid}`, 0, false))
                continue;
            const body = String(m.body || '').trim();
            out.push({
                id: `esc:${mid}`,
                kind: 'escalation',
                msgId: mid,
                taskId: tid,
                rootId: rid,
                from: String(m.from || 'system'),
                item: escItem,
                target: `#${tid}`,
                scope: body.slice(0, 140),
                risks: '10m review SLA exceeded — operator decision required',
                ts,
                blockIndex: 0,
            });
            continue;
        }
        const nar = unwrapNarrative(m.body);
        const blocks = extractApprovalBlocks(nar);
        if (!blocks.length)
            continue;
        const parsed = blocks.map(block => {
            const f = approvalBlockFields(block);
            return { f, item: approvalItemFromFields({ item: f.item, id: f.id, action: f.action }) };
        });
        const aliasesFor = (item) => approvalItemAliases(item, mid);
        const labelCount = (item) => {
            const a = aliasesFor(item);
            return parsed.filter(other => aliasesFor(other.item).some(x => a.includes(x))).length;
        };
        parsed.forEach(({ f, item }, idx) => {
            const ambiguous = labelCount(item) > 1;
            if (isItemResolved(mid, item, `approve:${mid}:${idx}`, idx, ambiguous))
                return;
            out.push({
                id: `approve:${mid}:${idx}`,
                kind: 'approve',
                msgId: mid,
                taskId: tid,
                rootId: rid,
                from: String(m.from || 'agent'),
                item,
                target: f.target || `#${tid}`,
                scope: f.scope || '',
                risks: f.risks || f.constraints || '',
                ts,
                blockIndex: idx,
                ambiguousLabel: ambiguous || undefined,
            });
        });
    }
    return out.sort((a, b) => b.ts - a.ts || b.msgId - a.msgId);
}
/**
 * Parse a task prompt that starts with machine contract metadata
 * (`contract_id=... environment=... scope=... covers=... reference_valid=true`)
 * into structured pills plus a clean human-readable goal headline.
 */
export function parseTaskBrief(raw) {
    const s = String(raw || '').replace(/^\s*(?:\|-?\s*)?(?:@\S+\s+)*/, '').trim();
    const grab = (k) => {
        const m = new RegExp(`\\b${k}=([^\\s\\n]+)`, 'i').exec(s);
        return m ? m[1].trim() : '';
    };
    const contractId = grab('contract_id');
    const environment = grab('environment');
    const scope = grab('scope');
    const covers = grab('covers');
    const hasMeta = !!(contractId || environment || scope || covers);
    // Strip machine key=value preamble and `[relay-todo-scheduler ...]` tags for headline.
    let goal = s
        .replace(/\[relay-todo-scheduler[^\]]*\]/gi, '')
        .replace(/\[relay-discuss[^\]]*\]/gi, '')
        .replace(/\b(?:contract_id|environment|scope|covers|reference_valid|reference)=\S+/gi, ' ')
        .replace(/^\s*(?:\|-?\s*)+/, '')
        .replace(/\s+/g, ' ')
        .trim();
    if (!goal && (scope || covers || contractId)) {
        goal = `${scope || covers || contractId}${environment ? ` (${environment})` : ''}`;
    }
    return { goal, contractId, environment, scope, covers, hasMeta };
}
/**
 * Derive deterministic Session Context Health from report metadata notes
 * (`session:`, `context_fit:`, `tokens: thread_in=... cache=... out=... turns=...`).
 * Mirrors TLA+ `invContextHealthBounded`.
 */
export function parseSessionContextHealth(notes, maxTokensK = 400) {
    const list = Array.isArray(notes) ? notes.map(n => String(n || '').trim()) : [];
    let sessionId = '';
    let runner = '';
    let tokensInK = 0;
    let cachePct = 0;
    let turns = 0;
    let fitLabel = '';
    for (const s of list) {
        const sm = /^session:\s*([^\s(]+)(?:\s*\(([^)]+)\))?/i.exec(s);
        if (sm) {
            sessionId = sm[1];
            runner = sm[2] || '';
        }
        const fm = /^context_fit:\s*([^\s(]+)(?:\s*\(([^)]+)\))?/i.exec(s);
        if (fm) {
            fitLabel = fm[1].toLowerCase();
        }
        const tm = /^tokens:\s*(.+)$/i.exec(s);
        if (tm) {
            const body = tm[1];
            const inM = /thread_in=(\d+(?:\.\d+)?)(k|m)?/i.exec(body);
            if (inM) {
                const val = Number(inM[1]);
                const unit = (inM[2] || '').toLowerCase();
                tokensInK = unit === 'm' ? val * 1000 : unit === 'k' ? val : val / 1000;
            }
            const caM = /cache=(\d+(?:\.\d+)?)%/i.exec(body);
            if (caM)
                cachePct = Math.round(Number(caM[1]));
            const tuM = /turns=(\d+)/i.exec(body);
            if (tuM)
                turns = Number(tuM[1]);
        }
    }
    if (!sessionId && !fitLabel && !tokensInK && !turns)
        return null;
    const budgetPct = Math.min(100, Math.round((tokensInK / Math.max(1, maxTokensK)) * 100));
    let tier = 'healthy';
    if (fitLabel === 'fresh' || (turns <= 1 && cachePct === 0)) {
        tier = 'cold';
    }
    else if (budgetPct >= 75 || turns >= 20) {
        tier = 'heavy';
    }
    else if (budgetPct >= 45 || turns >= 10 || (turns >= 3 && cachePct < 20)) {
        tier = 'warm';
    }
    else {
        tier = 'healthy';
    }
    const parts = [`ctx ${tier}`];
    if (budgetPct > 0)
        parts.push(`${budgetPct}%`);
    if (cachePct > 0)
        parts.push(`cache ${cachePct}%`);
    if (turns > 0)
        parts.push(`${turns}t`);
    return {
        sessionId,
        runner,
        tier,
        tokensInK: Number(tokensInK.toFixed(1)),
        budgetPct,
        cachePct,
        turns,
        fitLabel,
        summary: parts.join(' · '),
    };
}
/**
 * Collect currently parked asynchronous wakeups (`relay-wait` watchers and
 * `fan-in` / `barrier` waits) that have not yet settled or resumed running.
 */
export function collectAsyncWakeups(messages, liveProgress = [], nowMs = Date.now(), maxAgeMs = 12 * 3600 * 1000) {
    const list = Array.isArray(messages) ? messages : [];
    const byId = new Map();
    for (const m of list)
        if (m && Number(m.id) > 0)
            byId.set(Number(m.id), m);
    const rootOf = buildRootOf(byId);
    const liveKeys = new Set();
    for (const lp of (Array.isArray(liveProgress) ? liveProgress : [])) {
        const tid = Number(lp?.task_id || 0);
        const ag = String(lp?.from || '').replace(/^@/, '').trim();
        if (tid > 0 && ag)
            liveKeys.add(`${tid}:${ag}`);
    }
    const settledByTask = new Map();
    const latestReportByTaskAgent = new Map();
    for (const m of list) {
        if (!m || !Number(m.id))
            continue;
        const mid = Number(m.id);
        const body = String(m.body || '');
        const sm = /\[relay-wait (?:settled|expired|timed out) for #(\d+)\]/i.exec(body);
        if (sm) {
            const tid = Number(sm[1] || 0);
            if (tid > 0 && mid > (settledByTask.get(tid) || 0))
                settledByTask.set(tid, mid);
        }
        if (m.kind === 'report') {
            const tid = Number(m.reply_to || m.id || 0);
            const ag = String(m.from || '').replace(/^@/, '').trim();
            const k = `${tid}:${ag}`;
            if (mid > (latestReportByTaskAgent.get(k) || 0))
                latestReportByTaskAgent.set(k, mid);
        }
    }
    const byTaskAgent = new Map();
    for (const m of list) {
        if (!m || !Number(m.id))
            continue;
        const mid = Number(m.id);
        const ts = Number(m.ts || 0);
        if (nowMs > 0 && maxAgeMs > 0 && ts > 0 && (nowMs - ts) > maxAgeMs)
            continue;
        const raw = String(m.body || '');
        const nar = unwrapNarrative(raw);
        const combined = raw + '\n' + nar;
        const hasWaitBlock = /```relay-wait\b/i.test(combined);
        const armedMatch = /\[relay-wait armed for #(\d+)\]/i.exec(combined);
        const proseWait = /已(?:重)?注册\s*`?relay-wait`?/i.test(nar);
        const hasFanIn = /\bfan-in\b.*(?:barrier|等待|waiting)|barrier\s+waiting/i.test(nar) && !/settled|已结束|均已结束|超时/i.test(nar);
        if (!hasWaitBlock && !armedMatch && !proseWait && !hasFanIn)
            continue;
        const agent = String(m.from || '').replace(/^@/, '').trim() || 'agent';
        const taskId = armedMatch
            ? Number(armedMatch[1])
            : (m.kind === 'report' && Number(m.reply_to || 0) > 0 ? Number(m.reply_to) : mid);
        const rootId = rootOf(m);
        if ((settledByTask.get(taskId) || 0) > mid)
            continue;
        if ((latestReportByTaskAgent.get(`${taskId}:${agent}`) || 0) > mid)
            continue;
        if (liveKeys.has(`${taskId}:${agent}`))
            continue;
        let condition = '';
        let schedule = '';
        const wb = /```relay-wait\s*\n([\s\S]*?)```/i.exec(combined);
        if (wb) {
            const blk = wb[1] || '';
            const grab = (k) => {
                const mm = new RegExp(`^\\s*${k}\\s*:\\s*(.+)$`, 'im').exec(blk);
                return mm ? mm[1].trim() : '';
            };
            const chk = grab('check') || grab('watch_cmd') || grab('resume');
            const after = grab('after') || grab('after_secs');
            const interval = grab('interval') || grab('interval_secs');
            const timeout = grab('timeout') || grab('timeout_secs');
            condition = chk.slice(0, 120);
            schedule = [
                after ? `after ${after}` : '',
                interval ? `every ${interval}` : '',
                timeout ? `max ${timeout}` : '',
            ].filter(Boolean).join(' · ');
        }
        if (!condition) {
            const firstLine = nar.split('\n').map(l => l.trim()).find(Boolean) || raw.slice(0, 120);
            condition = firstLine.replace(/^#+\s*/, '').replace(/\*\*/g, '').slice(0, 120);
        }
        const kind = (hasWaitBlock || armedMatch || proseWait) ? 'relay-wait' : 'fan-in';
        const key = `${taskId}:${agent}`;
        const prev = byTaskAgent.get(key);
        if (!prev || mid > prev.msgId) {
            byTaskAgent.set(key, { id: `${kind}:${taskId}:${agent}`, kind, msgId: mid, taskId, rootId, agent, condition, schedule, ts });
        }
    }
    return [...byTaskAgent.values()].sort((a, b) => b.ts - a.ts || b.msgId - a.msgId);
}
const EVIDENCE_HEX40_OR_64 = /^[0-9a-f]{40}(?:[0-9a-f]{24})?$/;
const EVIDENCE_HEX64 = /^[0-9a-f]{64}$/;
const EVIDENCE_TYPES = new Set([
    'gate_dev', 'gate_release', 'test', 'deploy', 'soak', 'review', 'readback', 'audit', 'benchmark', 'verification',
]);
const EVIDENCE_LEVELS = new Set(['producer_reported', 'service_attested', 'independently_read']);
const EVIDENCE_VERDICTS = new Set(['pass', 'fail', 'warn', 'waiting', 'unknown']);
const EVIDENCE_SCOPE = /^[A-Za-z0-9._:/=+@-]{1,128}$/;
const EVIDENCE_PRINCIPAL = /^[A-Za-z0-9._:@-]{1,128}$/;
/**
 * Normalize and classify one evidence record for the operator view:
 * invalid/incomplete => unknown, revoked/expired are explicit states, and only
 * independently_read / service_attested receipts may satisfy a pass gate.
 */
export function classifyEvidence(raw, nowMs = Date.now()) {
    const rec = raw && typeof raw === 'object' && !Array.isArray(raw)
        ? { ...raw }
        : {};
    const digest = String(rec.digest || rec.artifact_digest || '');
    const sourceCommit = String(rec.source_commit || '');
    const criteriaSha256 = String(rec.criteria_sha256 || '');
    const artifactDigest = String(rec.artifact_digest || '');
    const level = String(rec.verification_level || '');
    const producer = String(rec.producer_principal || '');
    const verifier = String(rec.verifier_principal || '');
    const verdict = String(rec.verdict || '');
    const receiptType = String(rec.receipt_type || '');
    const schemaVersionRaw = rec.schema_version;
    const schemaVersion = typeof schemaVersionRaw === 'number' && Number.isFinite(schemaVersionRaw) ? schemaVersionRaw : 0;
    const expiresRaw = rec.expires_ts ?? rec.expires_at;
    let expiresTs = 0;
    let expiresInvalid = false;
    if (expiresRaw !== undefined && expiresRaw !== null) {
        if (typeof expiresRaw !== 'number' || !Number.isFinite(expiresRaw) || expiresRaw < 0)
            expiresInvalid = true;
        else
            expiresTs = expiresRaw;
    }
    const revoked = rec.revoked === true || Number(rec.revoked_ts || 0) > 0 || String(rec.state || '') === 'revoked';
    const problems = [];
    if (typeof schemaVersionRaw !== 'number' || !Number.isFinite(schemaVersionRaw) || schemaVersionRaw !== 1) {
        problems.push('schema_version must be 1');
    }
    if (!EVIDENCE_TYPES.has(receiptType))
        problems.push('invalid receipt_type');
    if (!EVIDENCE_HEX40_OR_64.test(sourceCommit))
        problems.push('source_commit must be 40 or 64 hex');
    if (rec.target_sha && !EVIDENCE_HEX40_OR_64.test(String(rec.target_sha)))
        problems.push('target_sha must be 40 or 64 hex');
    if (!EVIDENCE_HEX64.test(criteriaSha256))
        problems.push('criteria_sha256 must be 64 hex');
    if (!EVIDENCE_HEX64.test(artifactDigest))
        problems.push('artifact_digest must be 64 hex');
    if (!EVIDENCE_HEX64.test(digest))
        problems.push('digest must be 64 hex');
    if (digest && artifactDigest && digest !== artifactDigest)
        problems.push('digest must equal artifact_digest');
    if (!EVIDENCE_LEVELS.has(level))
        problems.push('invalid verification_level');
    if (!EVIDENCE_PRINCIPAL.test(producer))
        problems.push('producer_principal required');
    if (!EVIDENCE_VERDICTS.has(verdict))
        problems.push('invalid verdict');
    if (!EVIDENCE_SCOPE.test(String(rec.scope || '')))
        problems.push('scope required');
    if (rec.window !== undefined && rec.window !== '' && !EVIDENCE_SCOPE.test(String(rec.window))) {
        problems.push('invalid window');
    }
    if (expiresInvalid)
        problems.push('invalid expires_ts');
    if (level === 'producer_reported' && verdict === 'pass')
        problems.push('producer_reported cannot pass');
    if (level && level !== 'producer_reported') {
        if (!verifier.trim())
            problems.push('verifier_principal required for attested receipts');
        else if (!EVIDENCE_PRINCIPAL.test(verifier.trim()))
            problems.push('invalid verifier_principal');
        else if (verifier.trim() === producer.trim())
            problems.push('verifier_principal must be independent of producer_principal');
        const att = typeof rec.attestation === 'string' ? rec.attestation : '';
        if (!att.trim())
            problems.push('attestation required for attested receipts');
        else if (att.length > 512 || /[\u0000-\u001f\u007f]/.test(att))
            problems.push('invalid attestation');
    }
    else if (verifier !== '') {
        problems.push('verifier_principal not allowed for producer_reported');
    }
    let state = 'valid';
    let reason = '';
    if (problems.length) {
        state = 'unknown';
        reason = problems.join('; ');
    }
    else if (revoked) {
        state = 'revoked';
        reason = `revoked${rec.revoked_by ? ` by ${String(rec.revoked_by)}` : ''}`;
    }
    else if (expiresTs > 0 && nowMs > expiresTs) {
        state = 'expired';
        reason = `expired at ${new Date(expiresTs).toISOString()}`;
    }
    else {
        reason = 'verified';
    }
    let freshness = 'fresh';
    if (state === 'revoked')
        freshness = 'revoked';
    else if (state === 'expired')
        freshness = 'expired';
    else if (state === 'unknown')
        freshness = 'unknown';
    else if (expiresTs > 0) {
        const left = Math.max(0, expiresTs - nowMs);
        freshness = left >= 3600000 ? `expires in ${Math.round(left / 3600000)}h` : `expires in ${Math.round(left / 60000)}m`;
    }
    const canPass = state === 'valid' && verdict === 'pass'
        && (level === 'independently_read' || level === 'service_attested');
    return {
        digest,
        receiptType,
        schemaVersion,
        sourceCommit,
        targetSha: String(rec.target_sha || ''),
        criteriaSha256,
        artifactDigest,
        verificationLevel: level,
        producerPrincipal: producer,
        verifierPrincipal: verifier,
        verdict,
        checks: rec.checks,
        scope: String(rec.scope || ''),
        window: String(rec.window || ''),
        state,
        canPass,
        fresh: state === 'valid',
        freshness,
        reason,
        expiresTs,
        revoked,
        record: rec,
    };
}
export function collectEvidenceViews(records, nowMs = Date.now()) {
    const list = Array.isArray(records) ? records : [];
    return list.map((r) => classifyEvidence(r, nowMs));
}
/** Render one evidence receipt for the operator view: digest, source commit,
 *  criteria, verification level, producer/verifier principals, freshness and
 *  unknown/expired/revoked state. */
export function renderEvidenceCard(raw, nowMs = Date.now()) {
    if (!raw || typeof raw !== 'object')
        return '';
    const v = classifyEvidence(raw, nowMs);
    const stateCls = v.state === 'valid' ? 'ok' : (v.state === 'unknown' ? 'warn' : 'bad');
    const passTxt = v.canPass ? 'can pass gate' : 'cannot pass gate';
    return `<section class="ev-card ev-${esc(v.state)}" aria-label="Evidence receipt">
    <div class="ev-hd"><span class="ev-tag">evidence</span><span class="ev-state ${stateCls}">${esc(v.state)}</span><span class="ev-level">${esc(v.verificationLevel || 'unknown')}</span><span class="ev-pass">${esc(passTxt)}</span><span class="ev-fresh">${esc(v.freshness)}</span></div>
    <dl class="ev-dl">
      <div><dt>digest</dt><dd><code>${esc(v.digest)}</code></dd></div>
      <div><dt>source_commit</dt><dd><code>${esc(v.sourceCommit)}</code></dd></div>
      <div><dt>criteria_sha256</dt><dd><code>${esc(v.criteriaSha256)}</code></dd></div>
      <div><dt>producer</dt><dd>${esc(v.producerPrincipal || '—')}</dd></div>
      <div><dt>verifier</dt><dd>${esc(v.verifierPrincipal || '—')}</dd></div>
      <div><dt>verdict</dt><dd>${esc(v.verdict || '—')}</dd></div>
      ${v.reason ? `<div><dt>state</dt><dd>${esc(v.reason)}</dd></div>` : ''}
    </dl>
  </section>`;
}
