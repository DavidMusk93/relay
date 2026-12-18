// Build step: tsc emits the modules; the page shell and its stylesheet are
// copied next to them so `dist/` is the whole web root.
import { copyFileSync, mkdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
mkdirSync(join(root, 'dist'), { recursive: true });
for (const file of ['index.html', 'style.css']) {
  copyFileSync(join(root, file), join(root, 'dist', file));
}
console.log('web: copied index.html and style.css into dist/');
