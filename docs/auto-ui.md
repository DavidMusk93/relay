# Auto-UI: trained block and language models for arbitrary Markdown

`auto-ui` (`github.com/DavidMusk93/auto-ui`, embedded here as the git submodule
`web/src/lib/auto-ui`) is Relay's rendering router for agent output and human
input. Relay owns only the DOM renderer, structural validators and integration
scripts; the classifier, sanitizer, training pipeline and Rust port live in the
shared repo. Two small quantized decision-tree ensembles classify every text
block:

- a **12-class block model** (113 integer features, 40 boosting rounds, depth 4,
  480 trees, ~41 KB) routes blocks to lossless UI primitives — prose, table,
  code, diff, log, diagram, key-value, checklist, callout, chart-data, JSON, or
  trace-noise;
- an **11-class code-language model** (30 boosting rounds, depth 4, 330 trees,
  ~26 KB) detects the language of unlabeled code blocks for syntax
  highlighting.

Both models are temperature-calibrated on holdout data and run on CPU with zero
dependencies. When the model is unsure or a structural validator cannot prove
the source survives intact, rendering falls back to plain Markdown or an
escaped code figure. No block is ever dropped or stretched into an ugly layout.

The training path follows the same pattern as small browser ML extractors such
as Webxtract: measure per-block layout and lexical cues, train tiny decision
trees on labeled blocks, quantize thresholds and leaves to integers, ship the
models as source, and run inference on CPU.

## Architecture

```text
  source         +--------------------------+
                 | raw markdown or text     |
                 | user input / agent body  |
                 +--------------------------+
                              | sanitized text
                              v
  segment        +--------------------------+
                 | fence splitter           |
                 | prose vs fenced blocks   |
                 +--------------------------+
                              | candidate block
                              v
  classify       +--------------------------+
                 | auto-ui block classifier |
                 | 113 features -> 480 trees|
                 +--------------------------+
                              | label + confidence
                              v
  validate       +--------------------------+
                 | structural validators    |
                 | kv / diff / log / table  |
                 +--------------------------+
                    | yes                 | no or low confidence
                    v                     v
  render    +-----------------+   +------------------+
            | rich primitive  |   | safe fallback    |
            | lossless card   |   | markdown / code  |
            +-----------------+   +------------------+

  code block     +--------------------------+
                 | language classifier      |
                 | 11 classes -> 330 trees  |
                 +--------------------------+
                              | language + confidence
                              v
                 +--------------------------+
                 | syntax highlighter       |
                 | or plain escaped code    |
                 +--------------------------+
```

```text
  offline        +--------------------------+
                 | synthetic corpus         |
                 | relay repo + state       |
                 | nmem memory sample       |
                 +--------------------------+
                              | blocks / labels
                              v
                 +--------------------------+
                 | harvest.mjs              |
                 | structural weak labels   |
                 +--------------------------+
                              | anonymized feature rows only
                              v
                 +--------------------------+
                 | real-features.jsonl.gz   |
                 | 2,147 block + 443 lang   |
                 +--------------------------+
                              | + synthetic corpus
                              v
                 +--------------------------+
                 | train.mjs                |
                 | GBDT + temperature       |
                 +--------------------------+
                    |                     |
                    | block model         | language model
                    v                     v
            auto-ui-model.ts      auto-ui-lang-model.ts
```

## Block taxonomy

| Label         | Renderer                                                 | Source validation                                       |
| ------------- | -------------------------------------------------------- | ------------------------------------------------------- |
| `prose`       | existing Markdown pipeline                               | Markdown AST                                            |
| `table`       | `.md-table` with alignment and auto-chart button         | header + separator + consistent pipe rows               |
| `code`        | syntax-highlighted code figure                           | language model guess drives highlighting only           |
| `diff`        | diff rows with line numbers and intraline marks          | unified diff / patch headers with changed lines         |
| `log`         | severity-tinted log figure with err/warn/ok pills        | at least one severity or log-level cue                  |
| `diagram`     | monospace diagram figure, exact character grid preserved | box drawing, tree glyphs, or arrow-only layout          |
| `kv`          | `.aui-kv` definition rows, sections, and comments        | at least two parsed fields, unmatched lines preserved   |
| `checklist`   | `.aui-checklist` task items with done count              | at least two task/glyph items, raw lines preserved      |
| `callout`     | Markdown blockquote / GitHub alert                       | every line is quoted                                    |
| `chart-data`  | chart card or numeric table with auto-chart button       | valid chart spec or numeric CSV grid                    |
| `json`        | JSON-highlighted code figure                             | `JSON.parse` succeeds                                   |
| `trace-noise` | collapsed `<details>` for progress/heartbeat lines       | timestamps, elapsed tokens, spinners, or repeated lines |

## Features and models

`auto-ui-features.ts` (in the `auto-ui` submodule) is the single feature definition imported by
both training and browser inference, so the two can never drift. The 113
language-agnostic shape cues cover: line/size statistics, pipe and separator
density, task boxes and glyph checklists, ordered/bullet ratios, key-value
separators and sections, diff/hunk markers, JSON and chart-spec shape,
quote/indent/comment ratios, timestamp and elapsed-time density, severity words
(English and Chinese), box-drawing, arrows, tree glyphs, structural
punctuation, code keyword ratios, per-language keyword cues (ten code
languages), Markdown markup ratios, and 32 hashed word-frequency buckets. Every
feature is quantized to an integer in `[0, 255]`.

`train/train.mjs` (in the `auto-ui` submodule) fits two softmax gradient-boosted ensembles with Newton
leaf values and balanced class weights, quantizes leaves to a scale of 32, and
calibrates a temperature on holdout data to minimise log loss. The language
model masks the hashed word buckets so it generalizes from syntax cues rather
than memorised vocabulary. Training is deterministic: `train/train.mjs --check` regenerates both artifacts in memory and fails if the
committed TS/JSON files or any quality gate differ.

Training data combines:

| Source                             | Purpose                                                                    |
| ---------------------------------- | -------------------------------------------------------------------------- |
| Synthetic family-split corpus      | covers every block class and all 11 languages with unseen holdout families |
| Relay repo Markdown + source files | real documents, reports, code, tables, diagrams and prose                  |
| Relay live state messages/reports  | real agent narratives, diffs, docs, progress traces from the cluster       |
| Nmem memory sample (260 memories)  | real structured memory documents (tables, diagrams, checklists)            |

`web/auto-ui/harvest.mjs` extracts blocks, assigns labels with explicit fence
tags plus the shared structural validators, deduplicates, splits by source
group, and writes **only quantized feature vectors + labels** to
`train/data/real-features.jsonl.gz` (in the `auto-ui` submodule). Raw text, memory IDs and message IDs
stay in gitignored `.tmp/` for local review. The current dataset holds 2,147
block rows (1,653 train / 414 holdout) and 443 language rows (365 / 78).

Latest measured quality on the committed artifacts:

| Model            | Holdout set        | Accuracy | Macro F1 | Log loss | ECE   |
| ---------------- | ------------------ | -------- | -------- | -------- | ----- |
| block (12-class) | synthetic families | 1.000    | 1.000    | —        | —     |
| block (12-class) | real anonymized    | 0.973    | 0.950    | 0.095    | 0.011 |
| language (11)    | synthetic families | 0.902    | —        | —        | —     |
| language (11)    | real anonymized    | 0.949    | 0.893    | —        | —     |

## Sanitizing noise

`sanitizeAutoUiText` removes invisible noise before any rendering: ANSI CSI/OSC
escape sequences, C0/C1 controls, zero-width and bidi controls, trailing line
spaces, and excess blank lines. Bare carriage returns become newlines so
terminal overwrite segments remain visible. Visible truth is preserved; only
non-content bytes disappear. Trace-noise blocks and mixed progress lines are
folded into a closed `<details>` element with the full raw text inside, so
operators can expand them when needed.

## Abnormal Markdown repair

Malformed fences used to split the document on every ```` ``` ```` run, so an
inline mention such as ```` ```relay-wait、```relay-contract ```` in prose
opened fake code blocks and swallowed the rest of a task prompt (#64512).

The renderer now parses fences line-by-line and repairs abnormal patterns
before classification:

- real fences must open and close on standalone lines (```` ``` ```` or `~~~`,
  matched fence length);
- inline triple-backtick mentions become inline code chips, with consecutive
  mentions (```` ```relay-wait、```relay-contract ````) split into two chips;
- unclosed standalone code fences stay structured code blocks, while unclosed
  `text` / unknown fences whose content classifies as prose are downgraded to
  Markdown instead of swallowing the message;
- flattened legacy `relay-contract` blocks are healed only when checklist
  syntax is present, so prose mentions never render as fake contract cards.

## Rich primitives and interactions

| Primitive          | Rendering and interaction                                                         |
| ------------------ | --------------------------------------------------------------------------------- |
| ordered steps      | `.md-steps` numbered circles for multi-item task lists                            |
| directive chips    | inline `relay-*` tokens render as `.md-directive-chip` tokens with data attribute |
| checklist          | progress bar, done/total chip, and a Hide done / Show done toggle                 |
| table              | alignment-aware table with auto Chart toggle                                      |
| chart              | expression switcher: Bar / Line / Area / H-Bar / Stacked / Donut + Table + JSON   |
| code / diff / log  | copy button, language badge, tinted diff lines, severity pills                    |
| diagram / kv       | lossless monospace diagram or key-value card                                      |
| trace-noise        | collapsed `<details>` with raw text preserved                                     |
| interactive chrome | sortable Markdown tables (`aria-sort` indicators), Copy table as Markdown,        |
|                    | code Wrap toggle, clickable `#task` refs, directive-chip copy, and checklist      |
|                    | done toggles                                                                      |
| composer           | Markdown toolbar (B/I/code/block/heading/list/checklist/quote) with ⌘B/I/K keys,  |
|                    | byte counter, and live WYSIWYG preview rendered through the same pipeline         |

## Apple HIG visual system and renderer completeness

All Auto-UI and FE surfaces share one Apple HIG-aligned design layer in
`web/style.css`: SF system font stack and SF Mono, system blue/green/orange/red
semantic fills, 4pt spacing rhythm, 22/28px controls, capsule badges,
`focus-visible` rings, reduced-motion support, and neutral inset-grouped cards.
Every Auto-UI label has its own lossless surface: prose, table, code, diff,
log, diagram, kv, checklist, **callout card**, **collapsible JSON tree**,
chart-data, and folded trace-noise. Relay message kinds also render through
dedicated bodies: task cards, message bubbles, review requests, review
escalations, control/status strips, compact probes, and live progress panels.

## Intelligent UI charts

Chart specs accept `type: bar | line | area | hbar | donut | stat` (plus aliases
`pie`, `barh`) and `stacked: true` for cumulative bars. Every chart card exposes
its applicable expression modes as a switcher, keeps shared X-column hover
tooltips, and supports Table and JSON views:

| Expression | Best for                    | Notes                                         |
| ---------- | --------------------------- | --------------------------------------------- |
| Bar        | grouped comparisons         | grouped series or unit-split subplots         |
| Stacked    | composition across groups   | cumulative totals with per-series tooltips    |
| Line       | ordered time series         | all visible curves revealed per X column      |
| Area       | magnitude + trend           | translucent band under each curve             |
| H-Bar      | long labels and rankings    | full untruncated labels on the left           |
| Donut      | parts of a whole (1 series) | slice share, center total, legend percentages |
| Stat       | headline KPIs               | delta chip + sparkline + min-max range        |

Auto-detected Markdown tables choose `line` for temporal/index labels, `donut`
for share/percent distributions summing to ~100, `hbar` for long or numerous
labels, and `bar` otherwise; mixed units and >20x scale skew automatically split
into independent-scale subplots. As with all Auto-UI blocks, unsupported kinds
fall back safely and generated SVGs are healed/linted for zero clipping, zero
label overlap, and zero rotated X labels.

## Phase timeline and multi-lane bars

`relay-phases` payloads render as a `.phase-timeline` card with one row per concurrent lane.

- Lane assignment is deterministic: top-level phases take the first lane free before their start, then re-pack in display-lane priority so serial phases return to L1.
- Display lanes are ordered so the earliest lane (longest on a start tie) is L1.
- Bars use exact time geometry: horizontal padding lives on the inner label span, not the bar. Bars under 5% width render as a 2px minimum marker and hide their inline label, so padding never inflates them into neighbors.
- Narrow phase bars rely on the hover/focus card and the phase list instead of an inline label; their hover target is a transparent track-relative hit span clamped to the midpoint between neighbors, and each list row exposes the same card.
- An "All phases" `<details>` list carries every id, lane, span, wall time, exit, and parent, with full-value tooltips for truncated ids and parents.
- The span timeline and distributed execution flow share the bar contract (inner label padding; narrow bars hide inline labels below 2% width versus 5% in the phase card), and their bars stay keyboard-focusable and expose the full label through `aria-label` and native `title`.

Auto-UI routing recognizes a phase-timeline JSON payload in a plain `text`/untagged fence or a standalone bare-prose line block, not only an explicit `relay-phases` fence.

- It routes to the same renderer instead of the JSON tree, including in mixed prose segments.
- Detection is strict: every key and value must match the relay-phases schema, so unrelated JSON keeps its lossless JSON tree.

## Structured report previews

`reportPreviewText()` unwraps `{"v":1,...}` report envelopes so raw JSON never appears in previews.

- Mission queue, task board, and command palette previews show the report narrative.
- Plain text passes through untouched, and non-report JSON falls back to raw text.
- Sidebars therefore show narrative text instead of raw JSON.

## Integration

`web/src/lib/markdown.ts` calls the block classifier in two places:

| Input                             | Route                                                                                                            |
| --------------------------------- | ---------------------------------------------------------------------------------------------------------------- |
| Unlabeled or `text` fenced blocks | Receipt check, phase-timeline detection, then classifier; explicit `relay-*` directives stay protocol-handled    |
| Free prose segments               | Sanitize, route bare phase payloads, classify whole segment, then per-block for mixed prose + structured content |

Explicit language tags (`diff`, `lint`, `rust`, `json`, etc.) keep their
existing syntax-highlighted code path; the block model routes ambiguous and
plain text, and the language model replaces the old regex language heuristic
for unlabeled code. Validators reject malformed candidates (single-line
key-value, broken JSON, inconsistent tables) so the fallback renders the
original content instead of a broken card.

## Commands

```bash
git submodule update --init --recursive   # fetch shared auto-ui at web/src/lib/auto-ui
make web-build         # compile TypeScript and refresh committed web/dist
make web-test          # includes auto-ui runtime, holdout accuracy, and reproducibility gates
make web-build-check   # fail if web/dist does not match web/src
make docs-check        # Markdown layout gate
make auto-ui-build     # install/build the auto-ui submodule (npm ci && npm run build)
make auto-ui-train     # retrain inside the auto-ui submodule; bump pointer after committing
make auto-ui-check     # verify committed models are reproducible and pass gates
make auto-ui-harvest   # Relay-specific collector -> auto-ui feature rows
```

Training guide for other UI libraries: `TRAINING.md` in the `auto-ui` repo.

## Boundaries

- The classifiers are routers, not parsers. They never rewrite block text.
- Real-world drift should be measured by refreshing the nmem/relay harvest and
  retraining in the shared `auto-ui` repo (`TRAINING.md`), then bumping the
  submodule pointer and running the web gates.
- Diagram rendering preserves the exact character grid; vectorization of ASCII
  diagrams is a separate, lossless-geometry problem and is not part of this
  layer.
