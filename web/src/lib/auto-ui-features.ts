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
] as const;

export const AUTO_UI_FEATURE_COUNT = AUTO_UI_FEATURES.length;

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
const NONSPACE_RE = /\S/g;
const BOX_CHAR_RE = /[+\-|┌┐└┘├┤┬┴┼╔╗╚╝╭╮╰╯─│=><↔←→↑↓]/g;

/**
 * Extract the integer feature vector (length AUTO_UI_FEATURE_COUNT) for one
 * candidate block. Pure, deterministic, allocation-light; safe on any input.
 */
export function extractAutoUiFeatures(raw: string): number[] {
  const text = String(raw ?? '');
  const normalized = text.replace(/\r\n?/g, '\n');
  const allLines = normalized.split('\n');
  // Ignore leading/trailing blank lines so padding does not change classification.
  let start = 0;
  let end = allLines.length;
  while (start < end && !allLines[start].trim()) start++;
  while (end > start && !allLines[end - 1].trim()) end--;
  const lines = allLines.slice(start, end);
  const n = Math.max(1, lines.length);
  const nonBlank = lines.filter((l) => l.trim().length > 0);
  const nb = Math.max(1, nonBlank.length);
  const len = lines.reduce((sum, l) => sum + l.length, 0);
  const trimmedLen = normalized.trim().length;
  const avgLen = nonBlank.reduce((sum, l) => sum + l.length, 0) / nb;
  const maxLen = nonBlank.reduce((m, l) => Math.max(m, l.length), 0);

  let pipeLines = 0, tableRows = 0, tableSep = 0, bullets = 0, tasks = 0, ordered = 0;
  let kvColon = 0, kvEq = 0, diffHead = 0, diffLine = 0, hunks = 0, plusMinus = 0;
  let jsonKey = 0, quotes = 0, indented = 0, tabs = 0, tsLines = 0, elapsed = 0;
  let sevErr = 0, sevWarn = 0, sevOk = 0, logLevel = 0, boxLines = 0, corners = 0, arrows = 0;
  let comments = 0, sentences = 0, boxes = 0, progress = 0, carets = 0;
  let digits = 0, cjk = 0, codeChars = 0, csvNum = 0, mdMarkup = 0;
  const seen = new Map<string, number>();
  let dup = 0;

  for (const line of lines) {
    const t = line.trim();
    if (!t) continue;
    const prev = seen.get(t) || 0;
    if (prev > 0) dup++;
    seen.set(t, prev + 1);

    if (line.includes('|')) pipeLines++;
    if (t.includes('|') && (t.startsWith('|') || (t.match(/\|/g) || []).length >= 2)) tableRows++;
    if (SEP_RE.test(t) && t.includes('-')) tableSep = 1;
    if (BULLET_RE.test(line)) bullets++;
    if (TASK_RE.test(line)) tasks++;
    if (ORDERED_RE.test(line)) ordered++;
    if (KV_COLON_RE.test(line)) kvColon++;
    if (KV_EQ_RE.test(line)) kvEq++;
    if (DIFF_HEAD_RE.test(t)) diffHead++;
    if (HUNK_RE.test(t)) hunks++;
    if (DIFF_LINE_RE.test(t)) diffLine++;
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
    if (/(?:\*\*|`[^`]+`|^#{1,6}\s|\[[^\]]+\]\([^)]+\)|^\s*>\s|^\s*[-*+]\s|^\s*\d+[.)]\s)/.test(t)) mdMarkup++;
    if (t.includes(',')) {
      const fields = t.split(',').map((f) => f.trim()).filter(Boolean);
      if (fields.length >= 2) {
        const nums = fields.filter((f) => /^-?\d+(?:\.\d+)?%?$/.test(f)).length;
        if (nums >= Math.ceil(fields.length * 0.5) && nums >= 1) csvNum++;
      }
    }

    const nonSpace = t.replace(/\s/g, '');
    digits += (t.match(DIGIT_RE) || []).length;
    cjk += (t.match(CJK_RE) || []).length;
    codeChars += (t.match(CODE_CHARS_RE) || []).length;
    boxes += (t.match(BOX_CHAR_RE) || []).length;
  }

  const nonSpaceQ = Math.max(1, lines.join('').replace(/\s/g, '').length);
  const t0 = normalized.trim();
  const jsonShape = (t0.startsWith('{') || t0.startsWith('[')) && (/"\s*:/.test(t0) || /^\s*\[\s*[{["\d-]/.test(t0)) ? 255 : 0;
  const chartSpecHint = /"series"\s*:/.test(t0) && /"(?:values|labels)"\s*:/.test(t0) ? 255 : 0;

  return [
    q(Math.log2(trimmedLen + 1) * 24),                    // 0 len_log
    q(Math.log2(lines.length + 1) * 28),                  // 1 lines_log
    q(avgLen / 2),                                        // 2 avg_line_len
    q(maxLen / 2),                                        // 3 max_line_len
    ratioQ(pipeLines, nb),                                // 4 pipe_ratio
    tableSep ? 255 : 0,                                   // 5 table_sep
    ratioQ(tableRows, nb),                                // 6 table_row_ratio
    ratioQ(bullets, nb),                                  // 7 bullet_ratio
    ratioQ(tasks, nb),                                    // 8 task_box_ratio
    ratioQ(ordered, nb),                                  // 9 ordered_ratio
    ratioQ(kvColon, nb),                                  // 10 kv_colon_ratio
    ratioQ(kvEq, nb),                                     // 11 kv_eq_ratio
    ratioQ(diffHead * 2 + diffLine, nb),                  // 12 diff_ratio
    ratioQ(hunks, nb),                                    // 13 hunk_ratio
    ratioQ(plusMinus, nb),                                // 14 plus_minus_ratio
    jsonShape,                                            // 15 json_shape
    ratioQ(jsonKey, nb),                                  // 16 json_key_ratio
    ratioQ(quotes, nb),                                   // 17 quote_ratio
    ratioQ(indented, nb),                                 // 18 indent_ratio
    ratioQ(tabs, nb),                                     // 19 tab_ratio
    ratioQ(tsLines, nb),                                  // 20 timestamp_ratio
    ratioQ(elapsed, nb),                                  // 21 elapsed_ratio
    ratioQ(sevErr, nb),                                   // 22 sev_err_ratio
    ratioQ(sevWarn, nb),                                  // 23 sev_warn_ratio
    ratioQ(sevOk, nb),                                    // 24 sev_ok_ratio
    ratioQ(logLevel, nb),                                 // 25 log_level_ratio
    q((boxes / nonSpaceQ) * 255),                         // 26 box_char_ratio
    ratioQ(boxLines, nb),                                 // 27 box_corner_ratio
    q((arrows / nb) * 110),                               // 28 arrow_ratio
    q((codeChars / nonSpaceQ) * 255),                     // 29 brace_code_ratio
    ratioQ(comments, nb),                                 // 30 comment_ratio
    ratioQ(sentences, nb),                                // 31 sentence_ratio
    q((cjk / nonSpaceQ) * 255),                           // 32 cjk_ratio
    q((digits / nonSpaceQ) * 255),                        // 33 digit_ratio
    ratioQ(dup, nb),                                      // 34 dup_line_ratio
    ratioQ(progress, nb),                                 // 35 progress_glyph_ratio
    ratioQ(carets, nb),                                   // 36 caret_ratio
    ratioQ(csvNum, nb),                                   // 37 csv_num_ratio
    chartSpecHint,                                        // 38 chart_spec_hint
    ratioQ(mdMarkup, nb),                                  // 39 md_markup_ratio
  ];
}
