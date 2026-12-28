// Build step: tsc emits the modules; the page shell and its stylesheet are
// copied next to them so `dist/` is the whole web root, with deterministic
// content-hash query strings on HTML and module imports so neither browsers nor
// CDN edges can mix stale and fresh ES modules after a deploy.
import { createHash } from 'node:crypto';
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, posix } from 'node:path';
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

const libDir = join(dist, 'lib');
function walkJs(dir, prefix = '') {
  const out = [];
  for (const entry of readdirSync(join(dir, prefix), { withFileTypes: true })) {
    const rel = prefix ? `${prefix}/${entry.name}` : entry.name;
    if (entry.isDirectory()) out.push(...walkJs(dir, rel));
    else if (entry.name.endsWith('.js')) out.push(rel);
  }
  return out;
}
const libFiles = walkJs(libDir).sort();
const libHash = new Map(libFiles.map((name) => [name, hashOf(join(libDir, name))]));

// Version every relative ./lib/*.js import from app.js and every relative
// ./...js import between dist/lib modules (including nested auto-ui/*) so
// CDN/browser caches cannot serve a mismatched module after a deploy.
let appJs = readFileSync(join(dist, 'app.js'), 'utf8');
for (const mod of libFiles) {
  const v = libHash.get(mod);
  appJs = appJs.replaceAll(`'./lib/${mod}'`, `'./lib/${mod}?v=${v}'`);
  appJs = appJs.replaceAll(`"./lib/${mod}"`, `"./lib/${mod}?v=${v}"`);
}
writeFileSync(join(dist, 'app.js'), appJs);

for (const name of libFiles) {
  const p = join(libDir, name);
  let js = readFileSync(p, 'utf8');
  js = js.replace(/(['"])(\.{1,2}\/[A-Za-z0-9_./-]+\.js)\1/g, (m, q, spec) => {
    const dep = posix.normalize(posix.join(posix.dirname(name), spec));
    const v = libHash.get(dep);
    return v ? `${q}${spec}?v=${v}${q}` : m;
  });
  const markedV = hashOf(join(vendorDst, 'marked.esm.js'));
  js = js.replaceAll(`'../vendor/marked.esm.js'`, `'../vendor/marked.esm.js?v=${markedV}'`);
  js = js.replaceAll(`"../vendor/marked.esm.js"`, `"../vendor/marked.esm.js?v=${markedV}"`);
  writeFileSync(p, js);
}

const cssV = hashOf(join(dist, 'style.css'));
const appV = hashOf(join(dist, 'app.js'));
const html = readFileSync(join(root, 'index.html'), 'utf8')
  .replace('href="style.css"', `href="style.css?v=${cssV}"`)
  .replace('src="app.js"', `src="app.js?v=${appV}"`);
writeFileSync(join(dist, 'index.html'), html);
console.log(`web: built dist/ (style.css?v=${cssV}, app.js?v=${appV})`);
