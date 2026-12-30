#!/usr/bin/env node
// Evaluate Relay's canonical Auto-Todo module for one task/report pair.
// The Relay loop calls this after a clean report so the same Todo rules that
// drive the web Attention bar also gate task completion.
//
// Usage: node scripts/todo-eval.mjs [path/to/web/dist/lib/todo.js] < input.json
// Input:  {"messages": [...], "live_progress": [...]}
// Output: {"ok": true, "todos": [...]}
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const moduleArg = process.argv[2] || path.join(here, '..', 'web', 'dist', 'lib', 'todo.js');
const modulePath = path.resolve(moduleArg);

const mod = await import(pathToFileURL(modulePath).href);
if (typeof mod.extractAutoTodos !== 'function' || typeof mod.mergeTrackedTodos !== 'function') {
  console.error(`todo-eval: ${modulePath} does not export extractAutoTodos/mergeTrackedTodos`);
  process.exit(2);
}

const rawInput = fs.readFileSync(0, 'utf8');
let input;
try {
  input = JSON.parse(rawInput || '{}');
} catch (err) {
  console.error(`todo-eval: invalid JSON input: ${err?.message || err}`);
  process.exit(2);
}
const rawMessages = Array.isArray(input.messages) ? input.messages : [];
const liveProgress = Array.isArray(input.live_progress) ? input.live_progress : [];
const windowFrom = Number(input.window_from || 0);
const messages = (windowFrom > 0 && typeof mod.selectTodoMessages === 'function')
  ? mod.selectTodoMessages(rawMessages, liveProgress, windowFrom)
  : rawMessages;
const extracted = mod.extractAutoTodos(messages, liveProgress, new Set());
const merged = mod.mergeTrackedTodos(extracted, {}, messages, liveProgress, new Set());
const todos = merged
  .filter(t => t && t.lifecycle !== 'done')
  .map(t => ({
    id: t.id,
    rootId: t.rootId,
    refMsgId: t.refMsgId,
    category: t.category,
    label: t.label,
    priority: t.priority,
    agent: t.agent,
    title: t.title,
    evidence: t.evidence,
    suggestedPrompt: t.suggestedPrompt,
    lifecycle: t.lifecycle || 'open',
    dispatchedTaskId: t.dispatchedTaskId || 0,
    ts: t.ts || 0,
  }));
process.stdout.write(JSON.stringify({ ok: true, todos }) + '\n');
