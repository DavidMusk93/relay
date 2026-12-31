import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const webRoot = path.resolve(__dirname, '..');
const css = fs.readFileSync(path.join(webRoot, 'style.css'), 'utf8');
const html = fs.readFileSync(path.join(webRoot, 'index.html'), 'utf8');

test('all var(--token) references without fallback are defined in :root', () => {
  const defined = new Set();
  for (const m of css.matchAll(/(--[a-zA-Z0-9_-]+)\s*:/g)) {
    defined.add(m[1]);
  }
  const missing = [];
  for (const m of css.matchAll(/var\(\s*(--[a-zA-Z0-9_-]+)\s*\)/g)) {
    const name = m[1];
    if (!defined.has(name)) missing.push(name);
  }
  assert.deepEqual([...new Set(missing)], [], `Undefined CSS custom properties: ${[...new Set(missing)].join(', ')}`);
});

test('Metrics UI entry is retired from HTML and CSS', () => {
  assert.ok(!/tabMetrics|panelMetrics|data-mtab="metrics"/.test(html), 'retired Metrics UI element left in index.html');
  assert.ok(!/data-mtab="metrics"/.test(css), 'retired Metrics selector left in style.css');
  assert.ok(!/data-qtab="needs"/.test(html), 'retired Needs queue tab left in index.html');
});

test('.mobile-nav grid column count matches buttons in index.html', () => {
  const navBlock = html.match(/<nav class="mobile-nav"[^>]*>([\s\S]*?)<\/nav>/);
  assert.ok(navBlock, 'missing .mobile-nav block in index.html');
  const htmlCount = (navBlock[1].match(/<button\b/g) || []).length;
  const cssMatch = css.match(/\.mobile-nav\s*\{[^}]*grid-template-columns:\s*repeat\((\d+),\s*1fr\)/);
  assert.ok(cssMatch, 'missing .mobile-nav repeat(N, 1fr) in style.css');
  assert.equal(Number(cssMatch[1]), htmlCount, `.mobile-nav has repeat(${cssMatch[1]}, 1fr) but index.html has ${htmlCount} buttons`);
});

test('--feed is never silently clamped back to a narrow fixed pixel width', () => {
  const overrides = [...css.matchAll(/--feed\s*:\s*([^;}\n]+)/g)].map(m => m[1].trim());
  assert.ok(overrides.length >= 1, 'missing --feed definition');
  for (const val of overrides) {
    assert.ok(!/^\d+px$/.test(val), `--feed should not be clamped to fixed narrow px value: ${val}`);
  }
});

test('no retired feedback UI selectors remain in HTML or CSS', () => {
  assert.ok(!/tabFeedback|panelFeedback|data-mtab="feedback"/.test(html), 'retired feedback element left in index.html');
  assert.ok(!/data-mtab="feedback"/.test(css), 'retired feedback selector left in style.css');
});

test('wide markdown tables/code/diff scroll horizontally without nested vertical scroll traps', () => {
  assert.match(css, /\.md-table-scroll\s*\{[^}]*overflow-x:\s*auto/);
  assert.match(css, /\.code pre\s*\{[^}]*overflow-x:\s*auto/);
  assert.match(css, /figure\.code\.diff \.diff-scroll\s*\{[^}]*overflow-x:\s*auto/);
  assert.match(css, /\.md-table th\s*\{[^}]*position:\s*sticky/);
  assert.ok(!/\.trace-note-body\.md-mini\s*\{[^}]*max-height:/.test(css), 'trace notes must not trap vertical scroll');
  assert.ok(!/\.md-details-body\s*\{[^}]*max-height:/.test(css), 'expanded details must not trap vertical scroll');
  assert.ok(!/\.md-table-scroll\s*\{[^}]*max-height:/.test(css), 'tables must not trap vertical scroll');
});

test('selected active/needs queue items override live/needs styling unmistakably', () => {
  assert.match(css, /\.qr-item\.live\.sel/, 'must explicitly style .qr-item.live.sel above .live');
  assert.match(css, /\.qr-item\.needs\.sel/, 'must explicitly style .qr-item.needs.sel above .needs');
  assert.match(css, /\.qr-chip\.time\.tone-fresh/, 'must define ClipVault honey warmth recency chip');
  assert.match(css, /\.qr-chip\.vol\.vol-l/, 'must define ClipVault tool-blue volume chip');
  assert.match(css, /\.qr-chip\.freq\.heat-3/, 'must define interaction-frequency heat intensity chips');
});

test('run recorder uses light-harmonized palette in :root and unconstrained height when expanded', () => {
  const rootBlock = css.match(/:root\s*\{([\s\S]*?)\n\s*\}/);
  assert.ok(rootBlock, 'missing :root block');
  const recMatch = rootBlock[1].match(/--rec:\s*(#[0-9a-fA-F]{3,6})/);
  assert.ok(recMatch, 'missing --rec in :root');
  // Light-mode --rec must not be pitch dark (#0x/#1x/#2x)
  assert.ok(!/^#[0-3]/i.test(recMatch[1]), `light-mode --rec should harmonize with warm light FE, got ${recMatch[1]}`);
  assert.match(css, /\.run\.open\s+\.run-body\s*\{\s*max-height:\s*calc\(100dvh\s*-\s*140px\);/, '.run.open .run-body must cap max-height to viewport height (<= 1 screen)');
  assert.ok(!/\.run\.open\s+\.run-body\s*\{\s*max-height:\s*none;/.test(css), '.run.open .run-body must never expand infinitely');
  assert.ok(!/\.run-body\s*\{\s*max-height:\s*340px;/.test(css), '.run-body must not stay hardcoded to 340px');
});

test('boundary-adaptive text containers do not impose narrow fixed ch/px ceilings', () => {
  assert.ok(!/\.sem-act\s*\{[^}]*max-width:\s*\d+ch/.test(css), '.sem-act must adapt to container width instead of fixed ch');
  assert.ok(!/\.probe-row\s+\.probe-text\s*\{[^}]*max-width:\s*\d+ch/.test(css), '.probe-text must adapt to container width instead of fixed ch');
  assert.match(css, /\.body-shell\s*\{[^}]*clamp\(/, '.body-shell queue rail should scale fluidly with viewport');
  assert.match(css, /\.qr-text\s*\{[^}]*-webkit-line-clamp:\s*2/, '.qr-text should use adaptive 2-line clamp');
});

test('mobile task view prevents queue card vertical collapse, focus-bar squishing, and DAG misalignment', () => {
  assert.match(css, /\.qr-item\s*\{[^}]*flex:\s*0 0 auto/, '.qr-item must not flex-shrink vertically in mobile Queue list');
  assert.match(css, /\.reply\.is-live\s*\{\s*margin:\s*2px 0;/, '.reply.is-live must remove negative horizontal margins on mobile');
  assert.match(css, /\.focus-bar\s*\{[^}]*flex-wrap:\s*wrap/, '.focus-bar must wrap cleanly on mobile');
  assert.match(css, /\.dg-card,\.dg-card\.role-cur\{flex:0 0 auto;width:fit-content/, 'mobile DAG cards must stay fit-content so SVG bus edges stay aligned');
});

test('desktop typography scales fluidly with viewport width via clamp() tokens', () => {
  assert.match(css, /--fs-body:\s*clamp\(/, 'must define fluid --fs-body clamp token');
  assert.match(css, /--fs-code:\s*clamp\(/, 'must define fluid --fs-code clamp token');
  assert.match(css, /\.reply-body\s*\{\s*font-size:\s*var\(--fs-body\)/, '.reply-body must use fluid --fs-body');
});

test('todo cards enforce uniform 1-row meta + 2-line header + 2-line content with tactile lift motion', () => {
  assert.match(css, /\.todo-top\s*\{[^}]*flex-wrap:\s*nowrap/, '.todo-top meta bar must stay single-row nowrap');
  assert.match(css, /\.todo-title\s*\{[^}]*-webkit-line-clamp:\s*2/, '.todo-title header must clamp to max 2 lines');
  assert.match(css, /\.todo-ev\s*\{[^}]*-webkit-line-clamp:\s*2/, '.todo-ev content must clamp to max 2 lines');
  assert.match(css, /\.todo-card:hover\s*\{[^}]*translateY\(/, '.todo-card:hover should provide lively tactile lift');
  assert.doesNotMatch(css, /\.todo-hover-pop\b/, 'retired awkward .todo-hover-pop should stay removed');
});

test('mobile shell hides bottom nav in focus/keyboard, collapses composer tools, and defines touch target token', () => {
  assert.match(css, /--tap-min:\s*\d+px/, 'must define --tap-min touch target token');
  assert.match(css, /body\.focused \.mobile-nav[\s\S]*display:\s*none/, 'mobile focus view must hide bottom nav to reclaim reading height');
  assert.match(css, /\.composer:not\(\.tools-open\)\s+\.composer-tools\s*\{\s*display:\s*none/, 'mobile composer must collapse markdown toolbar by default');
  assert.match(html, /id="fmtToggleBtn"/, 'index.html must include mobile formatting toolbar toggle');
  assert.match(html, /id="sessionBar"/, 'index.html must include persistent session context bar');
  assert.match(html, /id="navPrevBtn"/, 'index.html must include global prev navigation button');
  assert.match(html, /id="navNextBtn"/, 'index.html must include global next navigation button');
});

test('typography follows cuvii rhythm: 68ch prose measure, heading proximity, and flat read-only status pills', () => {
  assert.match(css, /--measure:\s*68ch/, 'prose measure should sit in the 45-70ch comfort band');
  assert.match(css, /margin-top:\s*1\.5em;\s*\n\s*margin-bottom:\s*0\.38em/, 'headings should bind tightly to following text via proximity');
  assert.match(css, /span\.status-pill\s*\{[^}]*background:\s*transparent/, 'read-only status indicators must visually separate from interactive buttons');
});

test('summary key/value grids size the label column to content instead of a fixed empty gutter', () => {
  assert.doesNotMatch(css, /\.receipt-row\s*\{[^}]*grid-template-columns:\s*\d+px\s+minmax\(0,\s*1fr\)/, 'receipt label column must not be a fixed pixel width');
  assert.match(css, /\.receipt-row\s*\{[^}]*grid-template-columns:\s*fit-content\(/, 'receipt label column must fit content');
  assert.match(css, /\.aui-kv-row\s*\{[^}]*grid-template-columns:\s*fit-content\(/, 'auto-ui kv label column must fit content');
  assert.doesNotMatch(css, /\.aui-kv-row\s*\{[^}]*grid-template-columns:\s*minmax\(\d+px/, 'auto-ui kv label column must not reserve a fixed minimum gutter');
});

test('note tag pills are never folded behind a Details disclosure', () => {
  const app = fs.readFileSync(path.join(webRoot, 'src', 'app.ts'), 'utf8');
  assert.doesNotMatch(app, /meta-details/, 'report note pills must render inline without <details>');
  assert.doesNotMatch(css, /\.meta-details/, 'retired meta-details CSS should be removed');
});

test('composer is collapsed by default, expands on intent, and exposes per-agent history controls', () => {
  assert.match(html, /id="composerMini"/, 'index.html must include the collapsed composer trigger');
  assert.match(html, /id="histPrevBtn"/, 'index.html must include a previous-input button');
  assert.match(html, /id="histNextBtn"/, 'index.html must include a next-input button');
  assert.match(html, /id="composerCollapseBtn"/, 'index.html must include a composer collapse control');
  assert.match(css, /\.composer:not\(\.expanded\)\s*>\s*:not\(\.composer-mini\)\s*\{\s*display:\s*none/, 'collapsed composer must hide the full input shell');
  assert.match(css, /\.composer:not\(\.expanded\)\s+\.composer-mini\s*\{\s*display:\s*flex/, 'collapsed composer must show the compact trigger');
  const app = fs.readFileSync(path.join(webRoot, 'src', 'app.ts'), 'utf8');
  assert.match(app, /stepComposerHistoryNav\('up'\)/, 'arrow-up must recall previous input');
  assert.match(app, /stepComposerHistoryNav\('down'\)/, 'arrow-down must step forward through input history');
});

test('composer image input keeps the HIG control language and previews attachments in place', () => {
  assert.match(html, /id="attachBtn"/, 'index.html must include the composer image attach button');
  assert.match(html, /id="imageInput"[^>]*accept="image\/png,image\/jpeg,image\/webp,image\/gif"/, 'file input must restrict the raster image MIME allowlist');
  assert.match(html, /id="attachStrip"/, 'index.html must include the pending image strip');
  assert.match(css, /\.attach-btn\s*\{[^}]*height:\s*26px/, 'attach button must match the 26px composer control height');
  assert.match(css, /\.attach-chip\s*\{[^}]*border-radius:\s*10px/, 'pending thumbnails must match the 10px media radius');
  assert.match(css, /\.attach-strip\[hidden\]\s*\{[^}]*display:\s*none/, 'empty attachment strip must stay hidden');
  assert.match(css, /\.md-img-pending\s*\{[^}]*background:\s*var\(--hig-fill\)/, 'truncated image placeholder must use HIG fill tokens');
  const app = fs.readFileSync(path.join(webRoot, 'src', 'app.ts'), 'utf8');
  assert.match(app, /clipboardImageFiles\(ev\.clipboardData\)/, 'composer paste must accept clipboard images');
  assert.match(app, /addImageFiles\(files\)/, 'composer drop and picker must share the same admission path');
});

test('markdown headings keep inline text and code in normal flow instead of flex-shrinking them', () => {
  const mdHead = css.match(/\.md-h\s*\{([^}]*)\}/);
  assert.ok(mdHead, 'missing .md-h heading rule');
  assert.doesNotMatch(mdHead[1], /display:\s*flex/, '.md-h must not be a flex container: headings with inline code get squeezed into narrow columns on mobile');
  assert.match(mdHead[1], /display:\s*block/, '.md-h should keep block flow so headings wrap naturally');
  const anchor = css.match(/\.md-h-anchor\s*\{([^}]*)\}/);
  assert.ok(anchor, 'missing .md-h-anchor rule');
  assert.match(anchor[1], /display:\s*inline-block/, '.md-h-anchor should flow inline after the heading text');
});

test('key/value table label tracks are shared across rows so the left column aligns consistently', () => {
  for (const [name, container, row] of [
    ['receipt', '.receipt-dl', '.receipt-row'],
    ['auto-ui kv', '.aui-kv', '.aui-kv-row'],
    ['report notes', '.note-kv', '.note-kv-row'],
  ]) {
    const containerRe = new RegExp(container.replace('.', '\\.') + '\\s*\\{[^}]*display:\\s*grid[^}]*grid-template-columns:\\s*fit-content\\(');
    const rowRe = new RegExp(row.replace('.', '\\.') + '\\s*\\{[^}]*grid-template-columns:\\s*subgrid');
    assert.match(css.replace(/\n\s*/g, ' '), containerRe, `${name} container must own the shared content-flow grid tracks`);
    assert.match(css.replace(/\n\s*/g, ' '), rowRe, `${name} rows must inherit the shared tracks via subgrid`);
  }
});

test('mobile roster unlocks the viewport height and keeps agent card details', () => {
  const mobile = css.slice(css.indexOf('@media (max-width: 860px)'), css.indexOf('@media (max-width: 560px)'));
  assert.match(mobile, /body\[data-mtab="agents"\]\s+#app\s*\{[^}]*height:\s*auto/, 'mobile roster must let the document scroll instead of locking #app to 100dvh');
  assert.match(mobile, /body\[data-mtab="agents"\]\s+\.insp\s*\{[^}]*overflow:\s*visible/, 'mobile roster panel must not trap the list in a fixed-height inner scroller');
  assert.match(mobile, /\.insp\s*\{[^}]*backdrop-filter:\s*none/, 'mobile roster panel must drop backdrop-filter (iOS scroll + repaint cost)');
  assert.doesNotMatch(css, /^\s*\.entry-head\s+\.id\s*\{\s*display:\s*none/m, 'roster card header status/slot details must not be hidden on mobile');
  assert.match(css, /\.entry\s+\.entry-head\s+\.id\s*\{\s*display:\s*none/, 'only feed entry metadata IDs hide on mobile');
});
