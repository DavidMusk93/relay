# Auto-UI: a trained block classifier for arbitrary Markdown

`auto-ui` is Relay's rendering router for agent output and human input. A tiny
quantized decision-tree ensemble (40 integer features, 12 classes, ~13 KB of
source) classifies each text block into a UI primitive — prose, table, code,
diff, log, diagram, key-value, checklist, callout, chart-data, JSON, or
trace-noise — and the renderer dispatches to a lossless component. When the
model is unsure or a structural validator cannot prove the source survives
intact, rendering falls back to plain Markdown or an escaped code figure. No
block is ever dropped or stretched into an ugly layout.

The training path follows the same pattern as small browser ML extractors such
as Webxtract: measure per-block layout cues, train tiny decision trees on
labeled blocks, quantize thresholds and leaves to integers, ship the model as
source, and run inference on CPU with zero dependencies.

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
                 | 40 features -> 336 trees |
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
```

```text
  offline        +--------------------------+
                 | web/auto-ui/corpus.mjs   |
                 | synthetic + real blocks  |
                 +--------------------------+
                              | labeled blocks
                              v
                 +--------------------------+
                 | train.mjs                |
                 | gradient-boosted trees   |
                 | integer quantization     |
                 +--------------------------+
                              | generated artifact
                              v
                 +--------------------------+
                 | auto-ui-model.ts         |
                 | committed, reproducible  |
                 +--------------------------+
```

## Block taxonomy

| Label         | Renderer                                                 | Source validation                                       |
| ------------- | -------------------------------------------------------- | ------------------------------------------------------- |
| `prose`       | existing Markdown pipeline                               | Markdown AST                                            |
| `table`       | `.md-table` with alignment and auto-chart button         | header + separator + consistent pipe rows               |
| `code`        | syntax-highlighted code figure                           | language guess only drives highlighting                 |
| `diff`        | diff rows with line numbers and intraline marks          | unified diff / patch headers with changed lines         |
| `log`         | severity-tinted log figure with err/warn/ok pills        | at least one severity or log-level cue                  |
| `diagram`     | monospace diagram figure, exact character grid preserved | box drawing, tree glyphs, or arrow-only layout          |
| `kv`          | `.aui-kv` definition rows, sections, and comments        | at least two parsed fields, unmatched lines preserved   |
| `checklist`   | `.aui-checklist` task items with done count              | at least two task/glyph items, raw lines preserved      |
| `callout`     | Markdown blockquote / GitHub alert                       | every line is quoted                                    |
| `chart-data`  | chart card or numeric table with auto-chart button       | valid chart spec or numeric CSV grid                    |
| `json`        | JSON-highlighted code figure                             | `JSON.parse` succeeds                                   |
| `trace-noise` | collapsed `<details>` for progress/heartbeat lines       | timestamps, elapsed tokens, spinners, or repeated lines |

## Features and model

`web/src/lib/auto-ui-features.ts` is the single feature definition imported by
both training and browser inference, so the two can never drift. Features are
language-agnostic shape cues: line/size statistics, pipe and separator density,
task boxes, ordered/bullet ratios, key-value separators, diff and hunk markers,
JSON shape, quote/indent/comment ratios, timestamp and elapsed-time density,
severity words (English and Chinese), box-drawing and arrow density, code
punctuation, duplicate lines, progress glyphs, chart-spec keys, and Markdown
markup ratio. Every feature is quantized to an integer in `[0, 255]`.

`web/auto-ui/train.mjs` fits a 12-class softmax gradient-boosted ensemble of
depth-3 trees (28 rounds) with Newton leaf values, quantizes leaves to a scale
of 32, and writes `web/src/lib/auto-ui-model.ts`. Training is deterministic:
`node web/auto-ui/train.mjs --check` regenerates the artifact in memory and
fails if the committed file or any quality gate differs.

`web/auto-ui/corpus.mjs` generates train and holdout splits separated by layout
family. Holdout templates never appear in training — patch envelopes, pytest
and go-test logs, Chinese compact logs, env and ini key-value blocks, glyph
checklists, Unicode diagrams, compact chart JSON, numeric CSV series, bracket
timestamps — so the holdout score measures generalization to unseen patterns.
Real labeled blocks can be added under `web/auto-ui/real/*.jsonl` as
`{"text": "...", "label": "..."}` lines and are mixed into training.

## Sanitizing noise

`sanitizeAutoUiText` removes invisible noise before any rendering: ANSI CSI/OSC
escape sequences, C0/C1 controls, zero-width and bidi controls, trailing line
spaces, and excess blank lines. Bare carriage returns become newlines so
terminal overwrite segments remain visible. Visible truth is preserved; only
non-content bytes disappear. Trace-noise blocks and mixed progress lines are
folded into a closed `<details>` element with the full raw text inside, so
operators can expand them when needed.

## Integration

`web/src/lib/markdown.ts` calls the classifier in two places:

| Input                             | Route                                                                                 |
| --------------------------------- | ------------------------------------------------------------------------------------- |
| Unlabeled or `text` fenced blocks | Receipt check, then classifier; explicit `relay-*` directives stay protocol-handled   |
| Free prose segments               | Sanitize, classify whole segment, then per-block for mixed prose + structured content |

Explicit language tags (`diff`, `lint`, `rust`, `json`, etc.) keep their
existing syntax-highlighted code path; the model routes ambiguous and plain
text, where regex heuristics previously grew without bound. Validators reject
malformed candidates (single-line key-value, broken JSON, inconsistent tables)
so the fallback renders the original content instead of a broken card.

## Commands

```bash
make web-build        # compile TypeScript and refresh committed web/dist
make web-test         # includes auto-ui runtime, holdout accuracy, and reproducibility gates
make web-build-check  # fail if web/dist does not match web/src
make docs-check       # Markdown layout gate
make auto-ui-train    # retrain model + metrics from the corpus
make auto-ui-check    # verify committed model is reproducible and passes gates
```

## Boundaries

- The classifier is a router, not a parser. It never rewrites block text.
- Holdout metrics come from the synthetic family-split corpus; real-world drift
  should be measured by adding labeled samples under `web/auto-ui/real/` and
  retraining.
- Diagram rendering preserves the exact character grid; vectorization of ASCII
  diagrams is a separate, lossless-geometry problem and is not part of this
  layer.
