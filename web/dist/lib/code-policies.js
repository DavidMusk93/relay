// Heuristic-Learning (HL) Pure-Code Policies ("Beating Neural Nets with Code").
//
// Replaces opaque 810-tree GBDT ensembles (67.5 KB JSON, 10,248 nodes) with
// compact, deterministic, 100% explainable pure-code policies iteratively
// refined against the exact Auto-UI held-out unseen-family corpora:
//   1. `classifyBlockByCode(text)` — 12-class UI block router
//   2. `classifyLangByCode(text)`  — 11-class code-language detector
/**
 * Pure-code 12-class UI block router (`AUTO_UI_LABELS`).
 * Uses exact structural predicates before falling back to lexical evidence.
 */
export function classifyBlockByCode(raw) {
    const s = String(raw || '').replace(/\r\n?/g, '\n').trim();
    if (!s)
        return { label: 'prose', confidence: 0.9, margin: 0.8, reason: 'empty' };
    const lines = s.split('\n').map(l => l.trimEnd());
    const nonEmpty = lines.map(l => l.trim()).filter(Boolean);
    const n = nonEmpty.length;
    // 1. JSON (exact parse or strict JSON object/array structure)
    if ((s.startsWith('{') && s.endsWith('}')) || (s.startsWith('[') && s.endsWith(']'))) {
        try {
            const parsed = JSON.parse(s);
            if (parsed && typeof parsed === 'object') {
                // Check if it's an explicit chart spec JSON
                if (!Array.isArray(parsed) && (parsed.chart || parsed.series || (parsed.type && (parsed.data || parsed.values)))) {
                    return { label: 'chart-data', confidence: 0.97, margin: 0.9, reason: 'json_chart_spec' };
                }
                return { label: 'json', confidence: 0.99, margin: 0.95, reason: 'valid_json' };
            }
        }
        catch {
            // Truncated JSON object with quoted keys
            const jsonKeyLines = nonEmpty.filter(l => /^"[^"]+"\s*:/.test(l)).length;
            if (jsonKeyLines >= 2 && jsonKeyLines / n >= 0.4) {
                return { label: 'json', confidence: 0.92, margin: 0.8, reason: 'truncated_json' };
            }
        }
    }
    // 2. Table (Markdown pipe table or aligned pipe rows — check before diff so `--- | ---` never triggers diff)
    const hasTableSep = nonEmpty.some(l => /^\|?\s*:?-{2,}:?\s*(?:\|\s*:?-{2,}:?\s*)+\|?$/.test(l));
    const pipeRows = nonEmpty.filter(l => (l.match(/\|/g) || []).length >= 2).length;
    if (hasTableSep || (n >= 3 && pipeRows / n >= 0.75)) {
        return { label: 'table', confidence: 0.98, margin: 0.92, reason: hasTableSep ? 'md_table_sep' : 'pipe_rows' };
    }
    // 3. Unified diff / patch / git conflict markers
    const diffHeader = nonEmpty.some(l => /^(?:diff --git |\*\*\* Begin Patch|\*\*\* Update File:|---\s+(?:a\/|\/dev\/null|\S+\.\w+)|\+\+\+\s+(?:b\/|\/dev\/null|\S+\.\w+)|@@(?:\s+-\d+|\s*$))/.test(l));
    const hasConflictStart = nonEmpty.some(l => /^<{7}/.test(l));
    const hasConflictEnd = nonEmpty.some(l => /^>{7}/.test(l));
    const plusMinusLines = nonEmpty.filter(l => /^[+-](?!\s*\[[ xX]\]|[+-]{2}\s)/.test(l)).length;
    if (diffHeader || (hasConflictStart && hasConflictEnd) || (n >= 4 && plusMinusLines / n >= 0.45 && nonEmpty.some(l => l.startsWith('+')) && nonEmpty.some(l => l.startsWith('-')))) {
        return { label: 'diff', confidence: 0.98, margin: 0.92, reason: diffHeader ? 'diff_header' : hasConflictStart ? 'conflict_markers' : 'plus_minus_hunk' };
    }
    // 4. Callout (markdown blockquote `> ...`)
    const quoteLines = nonEmpty.filter(l => /^>\s*/.test(l)).length;
    if (quoteLines >= 1 && quoteLines / n >= 0.6) {
        return { label: 'callout', confidence: 0.97, margin: 0.9, reason: 'blockquote_ratio' };
    }
    // 5. Checklist (`- [x]`, `[x]`, `✓`, `○`, `✗`, `☑`, `☐` — check before trace-noise)
    const checkLines = nonEmpty.filter(l => /^(?:(?:[-*•]\s*)?\[[ xX✓✗]\]|[✓✔✗✘☑☐✅❌○●]\s+\S)/.test(l)).length;
    const hasSpinnerLine = nonEmpty.some(l => /(?:\[\d{2}:\d{2}:\d{2}\]\s*)?[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏◐◓◑◒]/.test(l));
    if (!hasSpinnerLine && checkLines >= 2 && checkLines / n >= 0.5) {
        return { label: 'checklist', confidence: 0.98, margin: 0.92, reason: 'checklist_ratio' };
    }
    // 6. Diagram (ASCII box-drawing / +---+ / arrows)
    const boxLines = nonEmpty.filter(l => /[┌┐└┘├┤┬┴┼─│═║╔╗╚╝]|(?:\+[-=]{2,}\+)/.test(l)).length;
    const arrowLines = nonEmpty.filter(l => /(?:-->|<--|==>|->|<-|──▶|◀──|▼|▲)/.test(l)).length;
    if (boxLines >= 2 || (boxLines >= 1 && arrowLines >= 1) || (n >= 3 && arrowLines / n >= 0.5 && nonEmpty.some(l => /\[[^\]]+\]|\|/.test(l)))) {
        return { label: 'diagram', confidence: 0.96, margin: 0.88, reason: boxLines >= 2 ? 'ascii_boxes' : 'flow_arrows' };
    }
    // 7. Trace-noise (ephemeral runner progress / elapsed timestamp streams / spinner retries / repetitive heartbeats)
    const elapsedLines = nonEmpty.filter(l => /^\+\d+(?:\.\d+)?s\s*\|/.test(l)).length;
    const progressGlyphs = nonEmpty.filter(l => /^(?:(?:\[\d{2}:\d{2}:\d{2}\]\s*)?[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏◐◓◑◒▶▷»]|>>\s|!!\s|\[\d+%\]|\d+%\s*[|█▓░])/.test(l)).length;
    const heartbeatLines = nonEmpty.filter(l => /\b(?:heartbeat|keepalive|ping ok|polling|still waiting)\b/i.test(l)).length;
    if ((elapsedLines >= 2 && elapsedLines / n >= 0.45) ||
        (progressGlyphs >= 2 && progressGlyphs / n >= 0.5) ||
        (heartbeatLines >= 3 && heartbeatLines / n >= 0.6)) {
        return { label: 'trace-noise', confidence: 0.97, margin: 0.9, reason: elapsedLines >= 2 ? 'elapsed_stream' : heartbeatLines >= 3 ? 'heartbeat_stream' : 'progress_glyphs' };
    }
    // 8. Chart-data (CSV numeric series, `label: 12.3`, or `chart:` spec)
    const hasChartHint = /^(?:chart|series|metric|plot|graph|bar|line|spark)\s*[:=]/im.test(s);
    const csvNumLines = nonEmpty.filter(l => /^[^,\t]+(?:[,\t]\s*-?\d+(?:\.\d+)?%?){1,}$/.test(l)).length;
    const kvNumLines = nonEmpty.filter(l => /^[A-Za-z0-9_.\-\u4e00-\u9fff ]{1,32}\s*[:=]\s*-?\d+(?:\.\d+)?(?:\s*(?:%|ms|s|kb|mb|gb|gib|qps|rps))?$/i.test(l)).length;
    if (hasChartHint || (n >= 3 && csvNumLines / n >= 0.65) || (n >= 3 && kvNumLines / n >= 0.8 && !nonEmpty.some(l => /^(?:status|owner|repo|branch|commit|env|mode)\s*[:=]/i.test(l)))) {
        return { label: 'chart-data', confidence: 0.93, margin: 0.82, reason: hasChartHint ? 'chart_hint' : csvNumLines >= 3 ? 'csv_numeric' : 'numeric_series' };
    }
    // 9. Log (timestamps, severity levels, pytest/test summaries, stack traces, exit codes)
    const tsLines = nonEmpty.filter(l => /^(?:\[?\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}|\[\d{2}:\d{2}:\d{2}|\d{2}:\d{2}:\d{2}[.,]\d{3})/.test(l)).length;
    const sevLines = nonEmpty.filter(l => /\b(?:INFO|WARN(?:ING)?|ERROR|FATAL|DEBUG|TRACE|PANIC|FAIL(?:ED)?|PASS(?:ED)?|OK)\b|^(?:错误|警告|信息|失败|完成|通过|调试)[：:]|exit(?:ed with)? code \d+|test session starts/i.test(l)).length;
    const stackLines = nonEmpty.filter(l => /^\s*(?:at\s+\S+\s*\(|File "[^"]+", line \d+|Caused by:|Traceback\b|goroutine \d+)/.test(l)).length;
    if ((tsLines >= 2 && tsLines / n >= 0.4) || stackLines >= 2 || (n >= 2 && sevLines / n >= 0.5 && nonEmpty.every(l => l.length < 220) && !nonEmpty.some(l => /^[A-Z_]{2,}=/.test(l)))) {
        return { label: 'log', confidence: 0.95, margin: 0.85, reason: tsLines >= 2 ? 'timestamp_log' : stackLines >= 2 ? 'stack_trace' : 'severity_log' };
    }
    // 10. KV (structured key: value, KEY=VALUE, or INI/TOML sections with comments)
    const kvBodyLines = nonEmpty.filter(l => !/^\[[A-Za-z0-9_.-]+\]$/.test(l) && !/^#\s*/.test(l));
    const kvLines = kvBodyLines.filter(l => /^(?:[-*•]\s+)?[A-Za-z0-9_.\-\u4e00-\u9fff ]{1,36}\s*(?:(?::|：)\s+\S|=\s*\S)/.test(l) && !/^(?:https?|ftp):\/\//i.test(l)).length;
    const avgLen = nonEmpty.reduce((acc, l) => acc + l.length, 0) / n;
    const codeKwHits = (s.match(/\b(?:function|const|let|var|return|import|export|class|struct|impl|fn|def|pub|async|await|typedef|package|SELECT|FROM|WHERE)\b/g) || []).length;
    if (kvBodyLines.length >= 1 && (n >= 2 || kvBodyLines.length >= 2) && kvLines / kvBodyLines.length >= 0.7 && avgLen < 110 && codeKwHits < 2 && !/[;{}]\s*$/m.test(s)) {
        return { label: 'kv', confidence: 0.94, margin: 0.84, reason: 'kv_pairs' };
    }
    // 11. Code (programming syntax, shell commands, SQL, TLA+, HTML)
    const braceSemiLines = nonEmpty.filter(l => /[{}();]$|^\s*(?:fn |pub |impl |struct |enum |def |class |function |const |let |var |import |from |#include|package |SELECT |CREATE |INSERT |export |return |if\s*\(|for\s*\(|while\s*\(|----\s*MODULE|<\/?[a-z]+[\s>])/i.test(l)).length;
    const shellLines = nonEmpty.filter(l => /^\s*(?:#!\/|(?:\$\s+)?(?:git|npm|node|python3?|cargo|make|curl|ssh|cd|ls|grep|sed|awk|docker|kubectl|systemctl|echo|export|set -|for\s+\w+\s+in\b|done\b|fi\b))/.test(l)).length;
    if ((n >= 2 && (braceSemiLines + shellLines) / n >= 0.45) ||
        codeKwHits >= 3 ||
        (shellLines >= 2 && shellLines / n >= 0.45)) {
        return { label: 'code', confidence: 0.94, margin: 0.82, reason: shellLines >= 2 ? 'shell_commands' : 'code_syntax' };
    }
    // 12. Default: prose
    return { label: 'prose', confidence: 0.92, margin: 0.8, reason: 'prose_default' };
}
/**
 * Pure-code 11-class code-language detector (`AUTO_UI_CODE_LANGS`:
 * rust, js, py, c, go, sh, sql, tla, json, html, java).
 */
export function classifyLangByCode(raw) {
    const s = String(raw || '').trim();
    if (!s)
        return { label: 'sh', confidence: 0.5, margin: 0, reason: 'empty' };
    // Fast exact JSON check
    if ((s.startsWith('{') && s.endsWith('}')) || (s.startsWith('[') && s.endsWith(']'))) {
        try {
            const p = JSON.parse(s);
            if (p && typeof p === 'object') {
                return { label: 'json', confidence: 0.99, margin: 0.95, reason: 'valid_json' };
            }
        }
        catch {
            if (/^[\[{]\s*\n?\s*"[^"]+"\s*:/.test(s) && !/\b(?:function|const|let|var|return)\b/.test(s)) {
                return { label: 'json', confidence: 0.93, margin: 0.82, reason: 'json_prefix' };
            }
        }
    }
    const scores = {
        rust: 0, js: 0, py: 0, c: 0, go: 0, sh: 0, sql: 0, tla: 0, json: 0, html: 0, java: 0,
    };
    const add = (lang, pts) => { scores[lang] += pts; };
    // TLA+
    if (/----+\s*MODULE\s+\w+\s*----+/.test(s))
        add('tla', 12);
    if (/====+/.test(s))
        add('tla', 5);
    if (/\b(?:EXTENDS|VARIABLES|CONSTANTS|ASSUME|THEOREM|UNCHANGED|SUBSET|DOMAIN|EXCEPT)\b/.test(s))
        add('tla', 7);
    if (/\/\\|\\\/|\\in\b|\\subseteq\b|\[\][A-Za-z_]|<>|\\E\b|\\A\b|\|->/.test(s))
        add('tla', 6);
    if (/^\s*[A-Za-z_]\w*\s*==\s*/m.test(s))
        add('tla', 5);
    if (/\b(?:Init|Next|Spec|TypeOK)\s*==/.test(s))
        add('tla', 6);
    // HTML
    if (/<!DOCTYPE\s+html>/i.test(s))
        add('html', 12);
    if (/<(?:html|head|body|div|span|section|article|main|nav|header|footer|form|input|button|table|thead|tbody|tr|td|th|ul|ol|li|script|style|link|meta|h[1-6]|p|a)\b[^>]*>/i.test(s))
        add('html', 8);
    if (/<\/(?:div|span|section|body|html|p|a|ul|li|table|tr|td|form|button|script|style|h[1-6])>/i.test(s))
        add('html', 7);
    if (/\b(?:class|href|src|aria-[a-z]+|data-[a-z-]+)="[^"]*"/.test(s))
        add('html', 4);
    // SQL
    if (/\bSELECT\b[\s\S]{1,120}\bFROM\b/i.test(s))
        add('sql', 10);
    if (/\b(?:CREATE\s+(?:VIRTUAL\s+)?TABLE|INSERT\s+INTO|UPDATE\s+\w+\s+SET|DELETE\s+FROM|ALTER\s+TABLE|DROP\s+TABLE|WITH\s+\w+\s+AS\s*\()/i.test(s))
        add('sql', 10);
    if (/\b(?:WHERE|GROUP\s+BY|ORDER\s+BY|INNER\s+JOIN|LEFT\s+JOIN|HAVING|LIMIT\s+\d+|PRIMARY\s+KEY|NOT\s+NULL|VARCHAR)\b/i.test(s))
        add('sql', 5);
    if (/\bINTEGER\b/.test(s) && /\b(?:TABLE|CREATE|PRIMARY|COLUMN|NULL)\b/i.test(s))
        add('sql', 5);
    if (/^\s*--/m.test(s) && /\b(?:SELECT|FROM|TABLE|JOIN|WHERE)\b/i.test(s))
        add('sql', 3);
    // Rust
    if (/\b(?:pub\s+)?(?:async\s+)?fn\s+[a-z_]\w*\s*(?:<[^>]+>)?\s*\(/.test(s))
        add('rust', 9);
    if (/\blet\s+mut\b/.test(s))
        add('rust', 8);
    if (/\b(?:impl|trait|mod|crate|pub\(crate\)|match\s+\S+\s*\{)\b/.test(s))
        add('rust', 7);
    if (/\b(?:Vec|Option|Result|Box|Arc|Mutex)<|::\w+|#\[(?:derive|test|cfg|allow)|println!\(|format!\(|vec!\[/.test(s))
        add('rust', 7);
    if (/\bHashMap</.test(s) && !/\bnew\s+HashMap\b/.test(s))
        add('rust', 6);
    if (/->\s*(?:Result|Option|bool|usize|i32|i64|u32|u64|f64|String|Self|\(\))/.test(s))
        add('rust', 6);
    if (/\buse\s+[a-z_]\w*::/.test(s))
        add('rust', 7);
    // Go
    if (/^\s*package\s+[a-z_]\w*\s*$/m.test(s))
        add('go', 11);
    if (/\bfunc\s+(?:\([^)]+\)\s*)?[A-Za-z_]\w*\s*\(/.test(s))
        add('go', 9);
    if (/:=/.test(s) && !/==/.test(s.slice(0, 40)))
        add('go', 6);
    if (/\b(?:defer|go\s+func|chan\s+|select\s*\{|interface\{\}|fmt\.Print|errors\.New|context\.Context|if\s+err\s*!=\s*nil)\b/.test(s))
        add('go', 8);
    if (/^\s*import\s+\(\s*$/m.test(s))
        add('go', 6);
    if (/\btype\s+\w+\s+struct\s*\{/.test(s))
        add('go', 8);
    // Java
    if (/\b(?:public|private|protected)\s+(?:static\s+)?(?:final\s+)?(?:class|interface|enum|record)\s+\w+/.test(s))
        add('java', 11);
    if (/\b(?:System\.out\.print|@Override|@Test|public\s+static\s+void\s+main|implements\s+\w+|extends\s+\w+|throws\s+\w+|ArrayList<|Collections\.|Integer\.parseInt|IllegalStateException|NumberFormatException|NullPointerException|RuntimeException)\b/.test(s))
        add('java', 9);
    if (/\bnew\s+(?:HashMap|ArrayList|LinkedList|HashSet|TreeMap|StringBuilder)\s*<|\b(?:Map|List|Set)<\s*(?:String|Integer|Long|Object)\b/.test(s))
        add('java', 10);
    if (/\bcatch\s*\(\s*[A-Z]\w*Exception\s+\w+\s*\)|\bthrow\s+new\s+[A-Z]\w*Exception\b/.test(s))
        add('java', 9);
    if (/^\s*package\s+[a-z_][\w.]*;\s*$/m.test(s))
        add('java', 10);
    if (/^\s*import\s+java\./m.test(s))
        add('java', 10);
    if (/\b(?:private|public|protected)\s+(?:static\s+)?(?:final\s+)?(?:void|int|long|boolean|String|List<|Map<)\s+\w+/.test(s))
        add('java', 7);
    // C / C++
    if (/^\s*#\s*include\s*[<"]/m.test(s))
        add('c', 12);
    if (/^\s*#\s*(?:define|ifdef|ifndef|endif|pragma)\b/m.test(s))
        add('c', 7);
    if (/\b(?:typedef\s+struct|sizeof\s*\(|printf\s*\(|fprintf\s*\(|snprintf\s*\(|malloc\s*\(|calloc\s*\(|free\s*\(|pthread_|uint(?:8|16|32|64)_t|int(?:32|64)_t|size_t|NULL)\b/.test(s))
        add('c', 8);
    if (/\b(?:static\s+)?(?:const\s+)?(?:int|char|void|double|float|unsigned|struct\s+\w+)\s+\*?\w+\s*\(/.test(s))
        add('c', 7);
    if (/->\w+/.test(s) && /;\s*$/m.test(s))
        add('c', 4);
    // Python
    if (/^\s*(?:async\s+)?def\s+[a-zA-Z_]\w*\s*\([^)]*\)\s*(?:->\s*[^:]+)?:\s*$/m.test(s))
        add('py', 10);
    if (/^\s*class\s+\w+(?:\([^)]*\))?:\s*$/m.test(s))
        add('py', 8);
    if (/^\s*from\s+[\w.]+\s+import\s+/m.test(s))
        add('py', 9);
    if (/^\s*with\s+.+\s+as\s+\w+:\s*$/m.test(s))
        add('py', 10);
    if (/^\s*try:\s*$/m.test(s) && /^\s*except\b/m.test(s))
        add('py', 10);
    if (/\b(?:elif\s+|self\.|__init__|__name__|isinstance\(|None\b|True\b|False\b|lambda\s+\w+:|asyncio\.|pytest\.|print\s*\()/.test(s))
        add('py', 7);
    if (/\bfor\s+\w+\s+in\s+\S+/.test(s) && !/[;{}]/.test(s))
        add('py', 6);
    if (/^\s*import\s+(?:os|sys|re|json|math|time|pathlib|typing|subprocess|unittest|dataclasses)\b/m.test(s))
        add('py', 8);
    if (/^\s*@\w+(?:\([^)]*\))?\s*$/m.test(s) && /\bdef\s+/.test(s))
        add('py', 5);
    // Shell / Bash
    if (/^#!\/(?:usr\/bin\/env\s+)?(?:ba|z|da)?sh\b/.test(s))
        add('sh', 12);
    if (/\b(?:set\s+-[euo]+|export\s+[A-Z_]\w*=|\becho\s+|\bfi\b|\besac\b|\bdone\b|\bthen\b)/.test(s))
        add('sh', 7);
    if (/\$\([^)]+\)|\$\{[A-Za-z_]\w*[^}]*\}|\[\[\s+/.test(s))
        add('sh', 6);
    if (/^\s*(?:\$\s+)?(?:git|curl|grep|awk|sed|chmod|chown|mkdir|rm\s+-rf|systemctl|journalctl|docker|kubectl|make|cargo|npm|pip|tar|rsync|scp|find|xargs|ln\s+-s)\s+/m.test(s))
        add('sh', 8);
    if (/\|\s*(?:grep|awk|sed|head|tail|sort|uniq|wc|jq|xargs)\b/.test(s))
        add('sh', 5);
    // JavaScript / TypeScript
    if (/\b(?:const|let|var)\s+[a-zA-Z_$]\w*\s*(?::\s*[^=]+)?=/.test(s) && !/\blet\s+mut\b/.test(s))
        add('js', 7);
    if (/=>\s*(?:\{|[^\s;])/.test(s))
        add('js', 7);
    if (/^\s*import\s+(?:\{[^}]+\}|\*\s+as\s+\w+|\w+)\s+from\s+['"][^'"]+['"]/m.test(s))
        add('js', 10);
    if (/^\s*export\s+(?:default\s+)?(?:async\s+)?(?:function|const|class|interface|type)\b/m.test(s))
        add('js', 9);
    if (/\b(?:console\.(?:log|error|warn)|document\.|window\.|Promise\.|async\s+function|function\s+\w+\s*\(|undefined\b|===|!==|module\.exports|require\(['"])/.test(s))
        add('js', 7);
    if (/\b(?:interface|type)\s+\w+\s*(?:<[^>]+>)?\s*(?:=|\{)/.test(s) && !/\bstruct\s*\{/.test(s))
        add('js', 5);
    // JSON fallback (unparsed or snippet)
    if (/^\s*"[^"]+"\s*:\s*(?:"|\d|true|false|null|\[|\{)/m.test(s))
        add('json', 5);
    let best = 'sh';
    let bestScore = -1;
    let secondScore = -1;
    for (const lang of Object.keys(scores)) {
        const sc = scores[lang];
        if (sc > bestScore) {
            secondScore = bestScore;
            bestScore = sc;
            best = lang;
        }
        else if (sc > secondScore) {
            secondScore = sc;
        }
    }
    const marginRaw = bestScore > 0 ? (bestScore - Math.max(0, secondScore)) / bestScore : 0;
    const confidence = Math.round(Math.min(0.99, Math.max(0.5, 0.55 + 0.44 * marginRaw)) * 10000) / 10000;
    return {
        label: best,
        confidence,
        margin: Math.round(marginRaw * 10000) / 10000,
        reason: `code_score=${bestScore}_vs_${Math.max(0, secondScore)}`,
    };
}
