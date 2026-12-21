---
id: "0009"
title: "Intelligent UI interactive charts: compact sizing, multi-series crosshair hover, and auto-detection"
status: done
priority: P1
area: [web, ux, intelligent-ui]
created: 2026-12-21
target_gain: "Zero-dependency inline SVG charts with compact content-driven layout, per-unit subplots, shared X-axis crosshair tooltips, and automatic table-to-chart triggers"
---

## Requirements & Taste
1. **Modular & zero-dependency**: Implement Intelligent UI as a standalone module (`web/src/lib/charts.ts`) with inline SVG + accessible table/JSON views.
2. **Proactive + automatic**:
   - Agent guidance emits fenced ` ```relay-chart ` JSON blocks for comparisons, benchmarks, and trends.
   - FE auto-detects numeric Markdown comparison tables (`tableToChartSpec()`) and offers a one-click `Chart` toggle.
3. **Compact, content-driven layout (never stretch to fill screen)**:
   - Chart width tracks actual data density (`labels.length`, `series.length`, label length), never a hardcoded wide `viewBox` or `min-width: 520px` rule.
   - Mixed-unit bar charts split into side-by-side per-unit subplots (`flex-wrap: wrap`) instead of flattening small units (e.g. `ms`) under large units (e.g. `MB`) or stacking vertically into empty height.
   - Trend lines fit the actual data range (non-zero baseline) so small variations remain legible.
   - Stat deltas use semantic coloring (`down` = ok/green, `up` = warn/amber).
4. **First-principles hover interaction**:
   - Hovering any X-axis column (bar group or line slice) draws a shared vertical crosshair / group highlight and reveals **every visible curve/series simultaneously** in one floating popover (color swatch, series name, right-aligned monospace value), clamped inside card bounds.
   - Never rely on hitting a 3px dot or a static footer-only readout.

## Implementation Details
- `web/src/lib/charts.ts`:
  - `parseChartSpec()` validates `bar`/`line`/`stat` specs, escapes hostile strings, and preserves per-series `unit`.
  - `renderSingleBarSvg()` / `renderLineSvg()` compute dynamic `W` and emit `width="${W}" height="${H}" style="max-width:${W}px"` with `H=180`.
  - `renderBarSvg()` splits mixed units into `.rc-subplots` while preserving original palette indices.
  - Shared X-axis hit columns (`.rc-bar-col` + `.rc-col-hl`, `.rc-x-col` + `.rc-crosshair`) carry `data-rc-tip`, `data-rc-lbl`, and `data-rc-items` JSON arrays.
- `web/src/app.ts`:
  - Delegated `mouseover` / `mousemove` / `mouseout` handlers drive `.rc-float-tip` with edge clamping and clean reset on leave.
  - Delegated click handlers handle `Chart`/`Table`/`JSON` mode switching, legend series toggling, and auto-detected table expansion.
- `web/style.css`:
  - `.rc-card` uses `position: relative; width: fit-content; max-width: 100%` with no forced `min-width`.
  - `.rc-subplots` lays out side-by-side with `flex-wrap: wrap`.
  - `.rc-col-hit { cursor: crosshair }`, `.rc-crosshair`, `.rc-col-hl`, and `.rc-float-tip` styling using defined `:root` tokens.
- `web/scripts/copy-static.mjs`:
  - Content-hashes `./lib/charts.js?v=<hash>` in both `dist/app.js` and `dist/lib/markdown.js`.

## Verification
- `web/test/charts.test.mjs` covers spec validation, XSS escaping, legend filtering, auto table detection, mixed-unit subplots, dynamic compact `viewBox` width + `max-width`, series `unit` preservation, shared X-column hover attributes, and `.rc-float-tip`.
- `web` test suite: `42/42` pass (including `css-integrity.test.mjs`).
- Live deploys verified on 3/3 nodes (`73caa68`, `f88a849`, `a4c8e30`, `c4caa46`, `83787f3`, `050656f`, `4e20e5c`).
