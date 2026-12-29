import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const appPath = path.resolve(__dirname, '..', 'src', 'app.ts');
const app = fs.readFileSync(appPath, 'utf8');

test('Signal toggle init calls paintSignalToggle only after hiddenSignalThreads is declared', () => {
  // app.ts is a single module evaluated top to bottom: the toggle init at the
  // top level calls paintSignalToggle(), which reads hiddenSignalThreads. A
  // `let` declared later leaves the variable in the temporal dead zone and
  // throws a module-eval ReferenceError that blanks the whole workspace.
  const decl = app.indexOf('let hiddenSignalThreads');
  const callMatch = /^[ \t]*paintSignalToggle\(\);[ \t]*$/m.exec(app);
  assert.ok(decl > 0, 'hiddenSignalThreads declaration must exist');
  assert.ok(callMatch, 'paintSignalToggle() call must exist');
  assert.ok(decl < callMatch.index, 'hiddenSignalThreads must be declared before the paintSignalToggle() call');
});
