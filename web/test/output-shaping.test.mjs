import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const GOLDEN_PATH = path.resolve(__dirname, '../../tests/fixtures/output_shaping_golden.json');

/**
 * Reference JS mirror of relay-loop's clean_output_text (strip_ansi ->
 * collapse_carriage_returns -> redact_secrets) verified against the shared
 * cross-runtime golden fixture so Rust and JS never drift.
 */
function stripAnsi(s) {
  if (!s.includes('\x1b')) return s;
  let out = '';
  for (let i = 0; i < s.length; ) {
    if (s.charCodeAt(i) === 0x1b) {
      i++;
      if (i >= s.length) break;
      const c = s[i];
      if (c === '[') {
        i++;
        while (i < s.length && !(s.charCodeAt(i) >= 0x40 && s.charCodeAt(i) <= 0x7e)) i++;
        if (i < s.length) i++;
      } else if (c === ']') {
        i++;
        const start = i;
        while (i < s.length && i - start < 512 && s[i] !== '\n') {
          if (s.charCodeAt(i) === 0x07) { i++; break; }
          if (s.charCodeAt(i) === 0x1b && s[i + 1] === '\\') { i += 2; break; }
          i++;
        }
      } else {
        const cp = s.codePointAt(i);
        i += cp > 0xffff ? 2 : 1;
      }
      continue;
    }
    out += s[i++];
  }
  return out;
}

function collapseCarriageReturns(s) {
  if (!s.includes('\r')) return s;
  return s.replace(/\r\n/g, '\n').split('\n').map((line) => {
    const parts = line.split('\r');
    for (let i = parts.length - 1; i >= 0; i--) if (parts[i] !== '') return parts[i];
    return '';
  }).join('\n');
}

function isPlaceholder(val) {
  const v = val.trim();
  if (v.length < 8) return true;
  if (/^\$\{[A-Za-z0-9_]+\}$/.test(v) || /^\$[A-Z0-9_]+$/.test(v)) return true;
  if (v.startsWith('<') && v.endsWith('>')) return true;
  const low = v.toLowerCase();
  return low.startsWith('your_') || low.startsWith('your-') || low.startsWith('process.env.')
    || ['redacted', '[redacted]', 'credentials', 'changeme', 'authentication', 'authorization', 'header', 'scheme', 'token', 'placeholder'].includes(low);
}

function redactSecrets(s) {
  let out = '';
  const delim = (ch) => /\s/.test(ch) || ['"', "'", ',', ';', ')', ']', '}'].includes(ch);
  for (let i = 0; i < s.length; ) {
    const prevOk = i === 0 || !/[A-Za-z0-9]/.test(s[i - 1]);
    let kwLen = 0;
    if (prevOk) {
      if (s.slice(i, i + 6).toLowerCase() === 'bearer') kwLen = 6;
      else if (s.slice(i, i + 5).toLowerCase() === 'token' && out.slice(-32).toLowerCase().includes('authorization')) kwLen = 5;
    }
    if (kwLen > 0) {
      let wsEnd = i + kwLen;
      while (wsEnd < s.length && (s[wsEnd] === ' ' || s[wsEnd] === '\t')) wsEnd++;
      if (wsEnd > i + kwLen) {
        const qLen = (s[wsEnd] === '"' || s[wsEnd] === "'") ? 1 : 0;
        const valStart = wsEnd + qLen;
        const braceEnv = s.slice(valStart, valStart + 2) === '${';
        let valEnd = valStart;
        while (valEnd < s.length && !delim(s[valEnd])) valEnd++;
        if (braceEnv && s[valEnd] === '}') valEnd++;
        const val = s.slice(valStart, valEnd);
        if (!isPlaceholder(val)) {
          out += s.slice(i, valStart) + '[REDACTED]';
          i = valEnd;
          continue;
        }
      }
    }
    out += s[i++];
  }
  return out;
}

test('JS output shaping matches shared cross-runtime golden fixture', () => {
  const fixture = JSON.parse(fs.readFileSync(GOLDEN_PATH, 'utf8'));
  assert.ok(Array.isArray(fixture.cases) && fixture.cases.length >= 6);
  for (const tc of fixture.cases) {
    const actual = redactSecrets(collapseCarriageReturns(stripAnsi(tc.input)));
    assert.equal(actual, tc.expected, `golden fixture mismatch on case ${tc.name}`);
  }
});
