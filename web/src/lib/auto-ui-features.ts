// Auto-UI block features: the single feature definition shared by the offline
// training pipeline (web/auto-ui/train.mjs) and the browser classifier
// (web/src/lib/auto-ui-core.ts). Every feature is quantized to an integer in
// [0, 255] so decision-tree thresholds stay integer-only and deterministic.
//
// No imports here: this module must stay a pure function of one text block so
// training and inference can never drift.

export const AUTO_UI_LABELS = [
  'prose',
  'table',
  'code',
  'diff',
  'log',
  'diagram',
  'kv',
  'checklist',
  'callout',
  'chart-data',
  'json',
  'trace-noise',
] as const;

export type AutoUiLabel = (typeof AUTO_UI_LABELS)[number];

export const AUTO_UI_FEATURES = [
  'len_log',
  'lines_log',
  'avg_line_len',
  'max_line_len',
  'pipe_ratio',
  'table_sep',
  'table_row_ratio',
  'bullet_ratio',
  'task_box_ratio',
  'glyph_check_ratio',
  'ordered_ratio',
  'kv_colon_ratio',
  'kv_eq_ratio',
  'diff_ratio',
  'hunk_ratio',
  'plus_minus_ratio',
  'json_shape',
  'json_key_ratio',
  'quote_ratio',
  'indent_ratio',
  'tab_ratio',
  'timestamp_ratio',
  'elapsed_ratio',
  'sev_err_ratio',
  'sev_warn_ratio',
  'sev_ok_ratio',
  'log_level_ratio',
  'box_char_ratio',
  'box_corner_ratio',
  'arrow_ratio',
  'brace_code_ratio',
  'comment_ratio',
  'sentence_ratio',
  'cjk_ratio',
  'digit_ratio',
  'dup_line_ratio',
  'progress_glyph_ratio',
  'caret_ratio',
  'csv_num_ratio',
  'chart_spec_hint',
  'md_markup_ratio',
  // layout shape
  'short_line_ratio',
  'long_line_ratio',
  'paren_ratio',
  'bracket_ratio',
  'quote_char_ratio',
  'equals_ratio',
  'colon_char_ratio',
  'comma_ratio',
  'semicolon_ratio',
  'slash_ratio',
  'underscore_ratio',
  'hyphen_ratio',
  'code_kw_ratio',
  'md_heading_ratio',
  'md_link_ratio',
  'md_emphasis_ratio',
  'file_line_ratio',
  'exit_code_ratio',
  'kv_section_ratio',
  'conflict_ratio',
  'json_array_shape',
  'shell_prompt_ratio',
  'tree_glyph_ratio',
  'box_draw_ratio',
  'percent_ratio',
  'path_token_ratio',
  'number_token_ratio',
  'snake_camel_ratio',
  'single_line',
  'step_number_ratio',
  // code language cues (also used by the secondary language model)
  'kw_rust_ratio',
  'kw_js_ratio',
  'kw_py_ratio',
  'kw_c_ratio',
  'kw_go_ratio',
  'kw_sh_ratio',
  'kw_sql_ratio',
  'kw_tla_ratio',
  'kw_html_ratio',
  'kw_java_ratio',
  // hashed lexical buckets (12): frequency of hashed normalized words
  'word_h00',
  'word_h01',
  'word_h02',
  'word_h03',
  'word_h04',
  'word_h05',
  'word_h06',
  'word_h07',
  'word_h08',
  'word_h09',
  'word_h10', 'word_h11', 'word_h12', 'word_h13', 'word_h14', 'word_h15',
  'word_h16', 'word_h17', 'word_h18', 'word_h19', 'word_h20', 'word_h21',
  'word_h22', 'word_h23', 'word_h24', 'word_h25', 'word_h26', 'word_h27',
  'word_h28', 'word_h29', 'word_h30', 'word_h31',
] as const;

export const AUTO_UI_FEATURE_COUNT = AUTO_UI_FEATURES.length;
export const AUTO_UI_WORD_BUCKETS = 32;
export const AUTO_UI_WORD_HASH_START = AUTO_UI_FEATURES.indexOf('word_h00');

const q = (v: number): number => {
  if (!Number.isFinite(v)) return 0;
  const n = Math.round(v);
  return n < 0 ? 0 : n > 255 ? 255 : n;
};

const ratioQ = (hits: number, total: number): number => (total > 0 ? q((hits / total) * 255) : 0);

const SEP_RE = /^\s*\|?\s*:?-{2,}:?\s*(?:\|\s*:?-{2,}:?\s*)*\|?\s*$/;
const TASK_RE = /^\s*(?:[-*+]\s+)?\[[ xX]\]\s+\S/;
const BULLET_RE = /^\s*[-*+]\s+/;
const ORDERED_RE = /^\s*\d+[.)]\s+/;
const KV_COLON_RE = /^\s*(?:[-*]\s+)?[A-Za-z_][A-Za-z0-9_.-]{0,40}\s*:\s+\S/;
const KV_EQ_RE = /^\s*[A-Za-z_][A-Za-z0-9_.-]{0,40}\s*=\s*\S/;
const DIFF_HEAD_RE = /^(?:diff --git |index [0-9a-f]{4,}\.\.|new file mode |deleted file mode |similarity index |rename (?:from|to) |--- (?:\/dev\/null|[ab]\/)|(?:\+\+\+) (?:\/dev\/null|[ab]\/)|\*\*\* (?:Update|Add|Delete) File:)/;
const DIFF_LINE_RE = /^(?:[+-](?!\s*[|#>])\S|[+-]$)/;
const HUNK_RE = /^@@ -\d+(?:,\d+)? \+\d+(?:,\d+)? @@/;
const JSON_KEY_RE = /^\s*"[^"\n]{1,80}"\s*:/;
const TIMESTAMP_RE = /^(?:\+\d+(?:\.\d+)?s\b|\[\d{1,2}:\d{2}(?::\d{2})?(?:\.\d+)?\]|\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}|\d{2}:\d{2}:\d{2}\b)/;
const ELAPSED_RE = /\b\d+(?:\.\d+)?(?:s|ms|µs|us)\b|\b\d+%|=\d+\b|\belapsed\b|\bstep \d+\/\d+/i;
const SEV_ERR_RE = /\b(?:ERROR|FATAL|PANIC|FAIL(?:ED|URE)?|BLOCKED|CRITICAL|Traceback)\b|error(?:\[[A-Z0-9]+\])?:|^\s*[✗✘✖]\s|错误|失败|异常|阻断|致命/;
const SEV_WARN_RE = /\b(?:WARN|WARNING|SKIP(?:PED)?|FLAKY|DEPRECATED|TODO|FIXME)\b|warning(?:\[[^\]]+\])?:|警告|跳过|待办/;
const SEV_OK_RE = /\b(?:PASS(?:ED)?|OK|SUCCESS|DONE)\b|^\s*[✓✔]\s|test result: ok|0 errors?\b|通过|成功|完成|正常/;
const LOG_LEVEL_RE = /(?:^|\s)\[?(?:INFO|DEBUG|TRACE|NOTICE|WARN(?:ING)?|ERROR|FATAL)\]?[:\]\s]|^\s*(?:error|warning)\[|\b[\w./-]+\.(?:rs|ts|tsx|js|mjs|py|c|cc|cpp|h|hpp|go|sql|tla|md|json|toml|ya?ml):\d+(?::\d+)?\b|^\[\d{4}-\d{2}-\d{2}/;
const BOX_LINE_RE = /\+[-=]{2,}\+|┌|┐|└|┘|├|┤|┬|┴|┼|╔|╗|╚|╝|─{2,}|│/;
const ARROW_RE = /-->|->|=>|<-|──|==>|⇒|→|←/;
const CODE_CHARS_RE = /[{}();=<>\[\]]/g;
const COMMENT_RE = /^\s*(?:\/\/|#(?:\s|!)|\/\*|\*(?:\s|\/)|\*\/|--\s)/;
const SENTENCE_RE = /[.!?。！？]\s*$/;
const CJK_RE = /[\u3040-\u30ff\u3400-\u9fff\uf900-\ufaff]/g;
const DIGIT_RE = /\d/g;
const PROGRESS_GLYPH_RE = /^\s*(?:[•●○◐◑◒◓]|\.{2,}|…|⠋|⠙|⠹|⠸|⠼|⠴|⠦|⠧|⠇|⠏|\[\s*\]|\d+\/\d+)/;
const CARET_RE = /^\s*[\^~↑↓⟩>]|^\s*(?:├|└|│|╰|╭)/;
const BOX_CHAR_RE = /[+\-|┌┐└┘├┤┬┴┼╔╗╚╝╭╮╰╯─│=><↔←→↑↓]/g;
const PATH_TOKEN_RE = /(?:^|[\s`'"(])(?:[\w.-]+\/)+[\w.-]+/;
const FILE_LINE_RE = /\b[\w./-]+\.(?:rs|ts|tsx|js|mjs|py|c|cc|cpp|h|hpp|go|sql|tla|md|json|toml|ya?ml):\d+/;
const CODE_KW_RE = /\b(?:fn|def|func|function|class|import|const|let|return|if|for|while|struct|impl|select|from|where|package|include|pub|static|void|int|bool|match|async|await|export|new)\b/i;
const STEP_NUM_RE = /\bstep\s+\d+\s*\/\s*\d+|\b\d+\s*\/\s*\d+\b/;
const WORD_RE = /[A-Za-z][A-Za-z0-9_]{2,}/g;
const SNAKE_CAMEL_RE = /\b(?:[a-z]+_[a-z0-9_]+|[a-z]+[A-Z][A-Za-z0-9]+)\b/;

function fnv1a(str: string): number {
  let h = 0x811c9dc5;
  for (let i = 0; i < str.length; i++) {
    h ^= str.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return h >>> 0;
}

/**
 * Extract the integer feature vector (length AUTO_UI_FEATURE_COUNT) for one
 * candidate block. Pure, deterministic, allocation-light; safe on any input.
 */
export function extractAutoUiFeatures(raw: string): number[] {
  const text = String(raw ?? '');
  const normalized = text.replace(/\r\n?/g, '\n');
  const allLines = normalized.split('\n');
  let start = 0;
  let end = allLines.length;
  while (start < end && !allLines[start].trim()) start++;
  while (end > start && !allLines[end - 1].trim()) end--;
  const lines = allLines.slice(start, end);
  const nonBlank = lines.filter((l) => l.trim().length > 0);
  const nb = Math.max(1, nonBlank.length);
  const trimmedLen = normalized.trim().length;
  const avgLen = nonBlank.reduce((sum, l) => sum + l.length, 0) / nb;
  const maxLen = nonBlank.reduce((m, l) => Math.max(m, l.length), 0);

  let pipeLines = 0, tableRows = 0, tableSep = 0, bullets = 0, tasks = 0, glyphChecks = 0, ordered = 0;
  let kvColon = 0, kvEq = 0, diffHead = 0, diffLine = 0, hunks = 0, plusMinus = 0;
  let jsonKey = 0, quotes = 0, indented = 0, tabs = 0, tsLines = 0, elapsed = 0;
  let sevErr = 0, sevWarn = 0, sevOk = 0, logLevel = 0, boxLines = 0, corners = 0, arrows = 0;
  let comments = 0, sentences = 0, boxes = 0, progress = 0, carets = 0;
  let csvNum = 0, mdMarkup = 0, digits = 0, cjk = 0, codeChars = 0;
  let shortLines = 0, longLines = 0, parens = 0, brackets = 0, quoteChars = 0;
  let equalsCh = 0, colonCh = 0, commaCh = 0, semiCh = 0, slashCh = 0, underCh = 0, hyphenCh = 0;
  let codeKw = 0, mdHeading = 0, mdLink = 0, mdEmphasis = 0, fileLine = 0, exitCode = 0;
  let kvSection = 0, conflicts = 0, shellPrompt = 0, treeGlyph = 0, boxDraw = 0, pct = 0;
  let pathTokens = 0, numberTokens = 0, snakeCamel = 0, stepNums = 0;
  let kwRust = 0, kwJs = 0, kwPy = 0, kwC = 0, kwGo = 0, kwSh = 0, kwSql = 0, kwTla = 0, kwHtml = 0, kwJava = 0;
  const seen = new Map<string, number>();
  let dup = 0;
  const wordBuckets = new Array(AUTO_UI_WORD_BUCKETS).fill(0);
  let totalWords = 0;

  for (const line of lines) {
    const t = line.trim();
    if (!t) continue;
    const prev = seen.get(t) || 0;
    if (prev > 0) dup++;
    seen.set(t, prev + 1);
    if (t.length <= 20) shortLines++;
    if (t.length >= 80) longLines++;

    if (line.includes('|')) pipeLines++;
    if (t.includes('|') && (t.startsWith('|') || t.endsWith('|') || /\s\|\s|\|\s*:?-{2,}/.test(t))) tableRows++;
    if (SEP_RE.test(t) && t.includes('-')) tableSep = 1;
    if (BULLET_RE.test(line)) bullets++;
    if (TASK_RE.test(line)) tasks++;
    if (/^(?:[✓✔✗✘×○◐☐◻◼])\s+/.test(t)) glyphChecks++;
    if (ORDERED_RE.test(line)) ordered++;
    if (KV_COLON_RE.test(line)) kvColon++;
    if (KV_EQ_RE.test(line)) kvEq++;
    if (DIFF_HEAD_RE.test(t)) diffHead++;
    if (HUNK_RE.test(t)) hunks++;
    if (!t.includes('|') && DIFF_LINE_RE.test(t)) diffLine++;
    if (/^[+-](?!--|-\s*[-|+]|\+\s*[-|+]|\+\+)/.test(t)) plusMinus++;
    if (JSON_KEY_RE.test(line)) jsonKey++;
    if (/^\s*>/.test(line)) quotes++;
    if (/^(?: {2,}|\t)/.test(line)) indented++;
    if (line.includes('\t')) tabs++;
    if (TIMESTAMP_RE.test(t)) tsLines++;
    if (ELAPSED_RE.test(t)) elapsed++;
    if (SEV_ERR_RE.test(t)) sevErr++;
    if (SEV_WARN_RE.test(t)) sevWarn++;
    if (SEV_OK_RE.test(t)) sevOk++;
    if (LOG_LEVEL_RE.test(t)) logLevel++;
    if (BOX_LINE_RE.test(t)) boxLines++;
    if (/(?:\+[-=]{2,}\+|┌|┐|└|┘|╔|╗|╚|╝|╭|╮|╰|╯)/.test(t)) corners++;
    if (ARROW_RE.test(t)) arrows++;
    if (COMMENT_RE.test(line)) comments++;
    if (SENTENCE_RE.test(t)) sentences++;
    if (PROGRESS_GLYPH_RE.test(line)) progress++;
    if (CARET_RE.test(line)) carets++;
    if (t.includes(',')) {
      const fields = t.split(',').map((f) => f.trim()).filter(Boolean);
      if (fields.length >= 2) {
        const nums = fields.filter((f) => /^-?\d+(?:\.\d+)?%?$/.test(f)).length;
        if (nums >= Math.ceil(fields.length * 0.5) && nums >= 1) csvNum++;
      }
    }
    if (/(?:\*\*|`[^`]+`|^#{1,6}\s|\[[^\]]+\]\([^)]+\)|^\s*>\s|^\s*[-*+]\s|^\s*\d+[.)]\s)/.test(t)) mdMarkup++;
    if (/^#{1,6}\s/.test(t)) mdHeading++;
    if (/!?\[[^\]]*\]\([^)]+\)/.test(t)) mdLink++;
    if (/\*\*|__|`[^`]+`|(?:^|\s)\*[^*\s][^*]*\*/.test(t)) mdEmphasis++;
    if (FILE_LINE_RE.test(t)) fileLine++;
    if (/\bexit(?: code)?[= :]\d+|status[=: ]\d+\b/i.test(t)) exitCode++;
    if (/^\[[A-Za-z0-9_.-]{1,40}\]$/.test(t)) kvSection++;
    if (/^(?:<<<<<<<|=======|>>>>>>>)/.test(t)) conflicts++;
    if (/^\s*\$\s+\S|^\s*\w+@[\w.-]+[:~]/.test(line)) shellPrompt++;
    if (/^[\s│├└┌┐┘┤┬┴┼╭╮╰╯]*[├└│─]/.test(line)) treeGlyph++;
    if (/[┌┐└┘├┤┬┴┼╔╗╚╝╭╮╰╯─━│┃┄┅]/.test(line)) boxDraw++;
    if (t.includes('%')) pct++;
    if (PATH_TOKEN_RE.test(t)) pathTokens++;
    if (STEP_NUM_RE.test(t)) stepNums++;

    if (CODE_KW_RE.test(t)) codeKw++;
    if (/\b(?:fn |let (?:mut )?|pub (?:fn|struct|enum|use|mod|type)|impl |use [a-z_]+::|match |trait |struct |enum )/.test(t) || /\.unwrap\(|\b(?:Some|None|Ok|Err)\(|&mut |&str\b|::|->\s*(?:Self|Result|Option|u\d+|String)/.test(t)) kwRust++;
    if (/\b(?:const |let |var |function |export |async |await |interface |type |readonly |=>|require\(|console\.|document\.|window\.|Promise<|new [A-Z])/.test(t) || /:\s*(?:string|number|boolean)\b|import\s+\{[^}]+\}\s+from\s+['"]/.test(t)) kwJs++;
    if ((/^\s*(?:def |class |import |from .* import |async def |@\w+)/.test(line) && !/;\s*$/.test(t) && !/^@(?:Override|Deprecated|SuppressWarnings|FunctionalInterface|Nullable|NotNull)\b/.test(t)) || /\b(?:self|None|True|False|print\(|len\()/.test(t)) kwPy++;
    if (/^#include|^#define|^#pragma|\b(?:uint\d+_t|int\d+_t|size_t|malloc|printf|struct |typedef|NULL)\b/.test(t)) kwC++;
    if (/^\s*(?:package |func |defer |go func|range )|:=|\bfmt\.|\bstrings\.|\berr != nil\b|\bmake\(|\bchan\s/.test(t)) kwGo++;
    if (/^#!\/|^\s*(?:set -e|echo |printf |export |fi$|done$|esac$|then$|do$)/.test(t) || /\$\{?[A-Za-z_][A-Za-z0-9_]*\}?/.test(t)) kwSh++;
    if (/\b(?:SELECT|INSERT|UPDATE|DELETE|CREATE|ALTER|DROP|FROM|WHERE|JOIN|GROUP BY|ORDER BY|LIMIT)\b/.test(t)) kwSql++;
    if (/\b(?:MODULE|EXTENDS|VARIABLES?|CONSTANTS?|THEOREM|LEMMA|ASSUME|PROOF|QED|UNCHANGED|ENABLED)\b|\\in|====/.test(t)) kwTla++;
    if (/<\/?(?:div|span|section|main|html|head|body|link|meta|button|input|ul|li|a|p|h[1-6]|table|tr|td|th|script|style|svg|form|label|img|header|footer|nav|article|title)\b[^>]*>|<!DOCTYPE|\bclass=["']/.test(t)) kwHtml++;
    if (/\b(?:public|private|protected)\s+(?:final\s+)?(?:class|interface|record|enum|void|static|int|long|boolean|double|String|[A-Z]\w*)|\bSystem\.out\b|\bimport\s+java\.|\bpackage\s+[a-z][a-z0-9_.]*;|@Override\b|\bthrows\s+[A-Z]|\b(?:extends|implements)\s+[A-Z]|\bString\[\]|\b(?:List|Map|Set|Optional|ArrayList|HashMap)</.test(t)) kwJava++;

    const nonSpace = t.replace(/\s/g, '');
    digits += (t.match(DIGIT_RE) || []).length;
    cjk += (t.match(CJK_RE) || []).length;
    codeChars += (t.match(CODE_CHARS_RE) || []).length;
    boxes += (t.match(BOX_CHAR_RE) || []).length;
    parens += (t.match(/[()]/g) || []).length;
    brackets += (t.match(/[\[\]]/g) || []).length;
    quoteChars += (t.match(/["'`]/g) || []).length;
    equalsCh += (t.match(/=/g) || []).length;
    colonCh += (t.match(/:/g) || []).length;
    commaCh += (t.match(/,/g) || []).length;
    semiCh += (t.match(/;/g) || []).length;
    slashCh += (t.match(/[\\/]/g) || []).length;
    underCh += (t.match(/_/g) || []).length;
    hyphenCh += (t.match(/-/g) || []).length;
    if (SNAKE_CAMEL_RE.test(t)) snakeCamel++;
    const numTokens = t.match(/(?:^|[\s(=,:[-])\d+(?:\.\d+)?(?=$|[\s),.:;\]%])/g);
    if (numTokens) numberTokens += numTokens.length;

    // word-level buckets (normalized lowercase words of length >= 3)
    const words = t.match(WORD_RE);
    if (words) {
      for (const w of words) {
        const lw = w.toLowerCase();
        totalWords++;
        wordBuckets[fnv1a(lw) % AUTO_UI_WORD_BUCKETS]++;
      }
    }
  }

  const nonSpaceQ = Math.max(1, lines.join('').replace(/\s/g, '').length);
  const t0 = normalized.trim();
  const jsonShape = (t0.startsWith('{') || t0.startsWith('[')) && (/"\s*:/.test(t0) || /^\s*\[\s*[{["\d-]/.test(t0)) ? 255 : 0;
  const chartSpecHint = /"series"\s*:/.test(t0) && /"(?:values|labels)"\s*:/.test(t0) ? 255 : 0;
  const jsonArrayShape = t0.startsWith('[') && /^\s*\[/.test(t0) && /[\]}]/.test(t0) ? 255 : 0;

  const perNonSpace = (n: number) => q((n / nonSpaceQ) * 255);
  const perLine = (n: number) => ratioQ(n, nb);
  const wordBucketFeature = (i: number) => q(Math.sqrt(wordBuckets[i] / Math.max(1, totalWords)) * 255);

  return [
    q(Math.log2(trimmedLen + 1) * 24),                    // len_log
    q(Math.log2(lines.length + 1) * 28),                  // lines_log
    q(avgLen / 2),                                        // avg_line_len
    q(maxLen / 2),                                        // max_line_len
    perLine(pipeLines),                                   // pipe_ratio
    tableSep ? 255 : 0,                                   // table_sep
    perLine(tableRows),                                   // table_row_ratio
    perLine(bullets),                                     // bullet_ratio
    perLine(tasks),                                       // task_box_ratio
    perLine(glyphChecks),                                 // glyph_check_ratio
    perLine(ordered),                                     // ordered_ratio
    perLine(kvColon),                                     // kv_colon_ratio
    perLine(kvEq),                                        // kv_eq_ratio
    ratioQ(diffHead * 2 + diffLine, nb),                  // diff_ratio
    perLine(hunks),                                       // hunk_ratio
    perLine(plusMinus),                                   // plus_minus_ratio
    jsonShape,                                            // json_shape
    perLine(jsonKey),                                     // json_key_ratio
    perLine(quotes),                                      // quote_ratio
    perLine(indented),                                    // indent_ratio
    perLine(tabs),                                        // tab_ratio
    perLine(tsLines),                                     // timestamp_ratio
    perLine(elapsed),                                     // elapsed_ratio
    perLine(sevErr),                                      // sev_err_ratio
    perLine(sevWarn),                                     // sev_warn_ratio
    perLine(sevOk),                                       // sev_ok_ratio
    perLine(logLevel),                                    // log_level_ratio
    perNonSpace(boxes),                                   // box_char_ratio
    perLine(boxLines),                                    // box_corner_ratio
    q((arrows / nb) * 110),                               // arrow_ratio
    perNonSpace(codeChars),                               // brace_code_ratio
    perLine(comments),                                    // comment_ratio
    perLine(sentences),                                   // sentence_ratio
    perNonSpace(cjk),                                     // cjk_ratio
    perNonSpace(digits),                                  // digit_ratio
    perLine(dup),                                         // dup_line_ratio
    perLine(progress),                                    // progress_glyph_ratio
    perLine(carets),                                      // caret_ratio
    perLine(csvNum),                                      // csv_num_ratio
    chartSpecHint,                                        // chart_spec_hint
    perLine(mdMarkup),                                    // md_markup_ratio
    perLine(shortLines),                                  // short_line_ratio
    perLine(longLines),                                   // long_line_ratio
    perNonSpace(parens),                                  // paren_ratio
    perNonSpace(brackets),                                // bracket_ratio
    perNonSpace(quoteChars),                              // quote_char_ratio
    perNonSpace(equalsCh),                                // equals_ratio
    perNonSpace(colonCh),                                 // colon_char_ratio
    perNonSpace(commaCh),                                 // comma_ratio
    perNonSpace(semiCh),                                  // semicolon_ratio
    perNonSpace(slashCh),                                 // slash_ratio
    perNonSpace(underCh),                                 // underscore_ratio
    perNonSpace(hyphenCh),                                // hyphen_ratio
    perLine(codeKw),                                      // code_kw_ratio
    perLine(mdHeading),                                   // md_heading_ratio
    perLine(mdLink),                                      // md_link_ratio
    perLine(mdEmphasis),                                  // md_emphasis_ratio
    perLine(fileLine),                                    // file_line_ratio
    perLine(exitCode),                                    // exit_code_ratio
    perLine(kvSection),                                   // kv_section_ratio
    perLine(conflicts),                                   // conflict_ratio
    jsonArrayShape,                                       // json_array_shape
    perLine(shellPrompt),                                 // shell_prompt_ratio
    perLine(treeGlyph),                                   // tree_glyph_ratio
    perLine(boxDraw),                                     // box_draw_ratio
    perLine(pct),                                         // percent_ratio
    perLine(pathTokens),                                  // path_token_ratio
    perLine(numberTokens),                                // number_token_ratio
    perLine(snakeCamel),                                  // snake_camel_ratio
    lines.length === 1 ? 255 : 0,                         // single_line
    perLine(stepNums),                                    // step_number_ratio
    perLine(kwRust),                                      // kw_rust_ratio
    perLine(kwJs),                                        // kw_js_ratio
    perLine(kwPy),                                        // kw_py_ratio
    perLine(kwC),                                         // kw_c_ratio
    perLine(kwGo),                                        // kw_go_ratio
    perLine(kwSh),                                        // kw_sh_ratio
    perLine(kwSql),                                       // kw_sql_ratio
    perLine(kwTla),                                       // kw_tla_ratio
    perLine(kwHtml),                                      // kw_html_ratio
    perLine(kwJava),                                      // kw_java_ratio
    ...Array.from({ length: AUTO_UI_WORD_BUCKETS }, (_, i) => wordBucketFeature(i)),
  ];
}

/** Code language labels predicted for unlabeled code blocks (secondary model). */
export const AUTO_UI_CODE_LANGS = ['rust', 'js', 'py', 'c', 'go', 'sh', 'sql', 'tla', 'json', 'html', 'java'] as const;
export type AutoUiCodeLang = (typeof AUTO_UI_CODE_LANGS)[number];
