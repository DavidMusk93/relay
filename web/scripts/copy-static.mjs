// Build step: tsc emits the modules; the page shell and its stylesheet are
// copied next to them so `dist/` is the whole web root, with deterministic
// content-hash query strings on HTML and module imports so neither browsers nor
// CDN edges can mix stale and fresh ES modules after a deploy.
import { createHash } from 'node:crypto';
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const dist = join(root, 'dist');
mkdirSync(dist, { recursive: true });
copyFileSync(join(root, 'style.css'), join(dist, 'style.css'));

const vendorDst = join(dist, 'vendor');
mkdirSync(vendorDst, { recursive: true });
copyFileSync(join(root, 'node_modules', 'marked', 'lib', 'marked.esm.js'), join(vendorDst, 'marked.esm.js'));

const fontsSrc = join(root, 'fonts');
if (existsSync(fontsSrc)) {
  const fontsDst = join(dist, 'fonts');
  mkdirSync(fontsDst, { recursive: true });
  for (const name of readdirSync(fontsSrc)) {
    if (name.endsWith('.woff2')) copyFileSync(join(fontsSrc, name), join(fontsDst, name));
  }
}

const hashOf = (p) => createHash('sha256').update(readFileSync(p)).digest('hex').slice(0, 8);

// Version every ./lib/*.js import inside dist/app.js (and nested ./charts.js
// inside dist/lib/markdown.js) so CDN/browser caches cannot serve a mismatched
// module export after a deploy.
let appJs = readFileSync(join(dist, 'app.js'), 'utf8');
for (const mod of readdirSync(join(dist, 'lib')).filter(f => f.endsWith('.js'))) {
  const v = hashOf(join(dist, 'lib', mod));
  appJs = appJs.replaceAll(`'./lib/${mod}'`, `'./lib/${mod}?v=${v}'`);
  appJs = appJs.replaceAll(`"./lib/${mod}"`, `"./lib/${mod}?v=${v}"`);
}
writeFileSync(join(dist, 'app.js'), appJs);

const mdPath = join(dist, 'lib', 'markdown.js');
let mdJs = readFileSync(mdPath, 'utf8');
const chartsV = hashOf(join(dist, 'lib', 'charts.js'));
const markedV = hashOf(join(vendorDst, 'marked.esm.js'));
mdJs = mdJs.replaceAll(`'./charts.js'`, `'./charts.js?v=${chartsV}'`);
mdJs = mdJs.replaceAll(`"./charts.js"`, `"./charts.js?v=${chartsV}"`);
mdJs = mdJs.replaceAll(`'../vendor/marked.esm.js'`, `'../vendor/marked.esm.js?v=${markedV}'`);
mdJs = mdJs.replaceAll(`"../vendor/marked.esm.js"`, `"../vendor/marked.esm.js?v=${markedV}"`);
writeFileSync(mdPath, mdJs);

const cssV = hashOf(join(dist, 'style.css'));
const appV = hashOf(join(dist, 'app.js'));
const html = readFileSync(join(root, 'index.html'), 'utf8')
  .replace('href="style.css"', `href="style.css?v=${cssV}"`)
  .replace('src="app.js"', `src="app.js?v=${appV}"`);
writeFileSync(join(dist, 'index.html'), html);
console.log(`web: built dist/ (style.css?v=${cssV}, app.js?v=${appV})`);
