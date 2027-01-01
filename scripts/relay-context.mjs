#!/usr/bin/env node
/**
 * Relay Local Context Engine (SQLite + FTS5, Obelisk-compatible).
 *
 * Indexes Relay mailbox messages, agent-to-agent dialogues, and reports into a
 * local SQLite + FTS5 store (`.tmp/relay-context.sqlite`), infers emergent
 * agent dependency & role-affinity graphs from interaction history, federates
 * search with Obelisk (`~/.obelisk/obelisk.sqlite`) when installed, and
 * generates heuristic discussion sparks for idle agents.
 *
 * Zero external dependencies — uses Node 22 built-in `node:sqlite`.
 *
 * Usage:
 *   node scripts/relay-context.mjs sync [--input state.json] [--db path]
 *   node scripts/relay-context.mjs search "<query>" [--limit 10] [--json]
 *   node scripts/relay-context.mjs graph [--json]
 *   node scripts/relay-context.mjs thread <rootId> [--json]
 *   node scripts/relay-context.mjs spark [--json]
 */

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import https from 'node:https';
import { DatabaseSync } from 'node:sqlite';

const REPO_ROOT = path.resolve(path.dirname(new URL(import.meta.url).pathname), '..');
const DEFAULT_DB = process.env.RELAY_CONTEXT_DB || path.join(REPO_ROOT, '.tmp', 'relay-context.sqlite');
const OBELISK_DB = process.env.OBELISK_DB || path.join(os.homedir(), '.obelisk', 'obelisk.sqlite');
const SERVERS = (process.env.RELAY_SERVER || 'https://127.0.0.1:8791/team')
  .split(',')
  .map((s) => s.trim().replace(/\/+$/, ''))
  .filter(Boolean);
const CA_PATH = process.env.RELAY_CA || '/etc/relay/pki/ca.crt';
const CERT_PATH = process.env.RELAY_CERT || '/etc/relay/pki/ops.crt';
const KEY_PATH = process.env.RELAY_KEY || '/etc/relay/pki/ops.key';

const HUMAN_OR_SYSTEM = new Set(['lead', 'ops', 'system', 'ctl', '']);

function parseArgs(argv) {
  const args = { cmd: '', positional: [], flags: {} };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (!args.cmd && !a.startsWith('-')) {
      args.cmd = a;
      continue;
    }
    if (a.startsWith('--')) {
      const k = a.slice(2);
      const nxt = argv[i + 1];
      if (nxt && !nxt.startsWith('--')) {
        args.flags[k] = nxt;
        i++;
      } else {
        args.flags[k] = true;
      }
    } else {
      args.positional.push(a);
    }
  }
  return args;
}

function openDb(dbPath) {
  fs.mkdirSync(path.dirname(dbPath), { recursive: true });
  const db = new DatabaseSync(dbPath);
  db.exec(`
    PRAGMA journal_mode = WAL;
    PRAGMA busy_timeout = 5000;
    CREATE TABLE IF NOT EXISTS messages (
      id INTEGER PRIMARY KEY,
      root_id INTEGER NOT NULL,
      reply_to INTEGER NOT NULL,
      ts INTEGER NOT NULL,
      kind TEXT NOT NULL,
      state TEXT NOT NULL,
      from_agent TEXT NOT NULL,
      to_agents TEXT NOT NULL,
      move TEXT NOT NULL,
      topic TEXT NOT NULL,
      body TEXT NOT NULL,
      body_text TEXT NOT NULL
    );
    CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
      body_text,
      from_agent,
      to_agents,
      topic,
      kind,
      tokenize='unicode61'
    );
    CREATE TABLE IF NOT EXISTS agent_edges (
      from_agent TEXT NOT NULL,
      to_agent TEXT NOT NULL,
      dialogue_count INTEGER NOT NULL DEFAULT 0,
      delegation_count INTEGER NOT NULL DEFAULT 0,
      review_count INTEGER NOT NULL DEFAULT 0,
      total_weight INTEGER NOT NULL DEFAULT 0,
      last_ts INTEGER NOT NULL DEFAULT 0,
      sample_topics TEXT NOT NULL DEFAULT '',
      PRIMARY KEY (from_agent, to_agent)
    );
    CREATE TABLE IF NOT EXISTS agent_roles (
      agent TEXT PRIMARY KEY,
      in_degree INTEGER NOT NULL DEFAULT 0,
      out_degree INTEGER NOT NULL DEFAULT 0,
      dialogue_ratio REAL NOT NULL DEFAULT 0,
      reciprocity REAL NOT NULL DEFAULT 0,
      inferred_role TEXT NOT NULL DEFAULT 'collaborator',
      top_peers TEXT NOT NULL DEFAULT ''
    );
    CREATE TABLE IF NOT EXISTS meta (
      key TEXT PRIMARY KEY,
      value TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS topic_ledger (
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      topic TEXT NOT NULL,
      ts INTEGER NOT NULL,
      agent TEXT NOT NULL,
      entry_kind TEXT NOT NULL,
      branch TEXT NOT NULL DEFAULT '',
      commit_sha TEXT NOT NULL DEFAULT '',
      summary TEXT NOT NULL,
      outcome TEXT NOT NULL DEFAULT '',
      ref_msg_id INTEGER NOT NULL DEFAULT 0,
      parent_ids TEXT NOT NULL DEFAULT '',
      supersedes_id INTEGER NOT NULL DEFAULT 0,
      spec_ref TEXT NOT NULL DEFAULT '',
      metrics_json TEXT NOT NULL DEFAULT '{}'
    );
    CREATE INDEX IF NOT EXISTS idx_topic_ledger_topic ON topic_ledger(topic, ts DESC);
  `);
  const cols = new Set(db.prepare('PRAGMA table_info(topic_ledger)').all().map((c) => c.name));
  if (!cols.has('parent_ids')) db.exec("ALTER TABLE topic_ledger ADD COLUMN parent_ids TEXT NOT NULL DEFAULT ''");
  if (!cols.has('supersedes_id')) db.exec('ALTER TABLE topic_ledger ADD COLUMN supersedes_id INTEGER NOT NULL DEFAULT 0');
  if (!cols.has('spec_ref')) db.exec("ALTER TABLE topic_ledger ADD COLUMN spec_ref TEXT NOT NULL DEFAULT ''");
  if (!cols.has('metrics_json')) db.exec("ALTER TABLE topic_ledger ADD COLUMN metrics_json TEXT NOT NULL DEFAULT '{}'");
  return db;
}

function extractBodyText(body) {
  const s = String(body || '').trim();
  if (s.startsWith('{')) {
    try {
      const j = JSON.parse(s);
      if (typeof j.narrative === 'string' && j.narrative.trim()) return j.narrative.trim();
    } catch {
      const m = /"narrative"\s*:\s*"((?:[^"\\]|\\.)*)/.exec(s);
      if (m) {
        return m[1]
          .replace(/\\n/g, '\n')
          .replace(/\\t/g, '\t')
          .replace(/\\"/g, '"')
          .replace(/\\\\/g, '\\');
      }
    }
  }
  return s;
}

export function parseDiscussMeta(body, kind) {
  const s = String(body || '');
  const m = /\[relay-discuss\s+([^\]]+)\]/i.exec(s);
  if (m) {
    const attrs = m[1];
    const topicM = /topic=([^\s\]]+)/i.exec(attrs);
    const moveM = /move=([a-z_]+)/i.exec(attrs);
    const turnM = /turn=(\d+)(?:\/(\d+))?/i.exec(attrs);
    return {
      isDialogue: true,
      topic: topicM ? topicM[1].replace(/[_-]+/g, ' ') : '',
      move: moveM ? moveM[1].toLowerCase() : 'propose',
      turn: turnM ? Number(turnM[1]) : 1,
      maxTurns: turnM && turnM[2] ? Number(turnM[2]) : 6,
    };
  }
  if (kind === 'review') return { isDialogue: false, topic: '', move: 'challenge', turn: 0, maxTurns: 0 };
  if (kind === 'report') return { isDialogue: false, topic: '', move: 'report', turn: 0, maxTurns: 0 };
  if (kind === 'msg') {
    if (/delegated subtask #\d+ finished|^@\S+\s+\[relay-wait settled\b|\[relay-wait settled for #/i.test(s)) {
      return { isDialogue: false, topic: '', move: 'handoff', turn: 0, maxTurns: 0 };
    }
    const low = s.toLowerCase();
    if (/\?$|？|how|why|what if|是否|为什么/.test(low)) {
      return { isDialogue: true, topic: '', move: 'question', turn: 0, maxTurns: 0 };
    }
    return { isDialogue: true, topic: '', move: 'build_on', turn: 0, maxTurns: 0 };
  }
  return { isDialogue: false, topic: '', move: 'handoff', turn: 0, maxTurns: 0 };
}

function cleanAgent(a) {
  return String(a || '').trim().replace(/^@/, '').toLowerCase();
}

function extractTopicKeywords(text) {
  const stop = new Set([
    'the', 'and', 'for', 'with', 'that', 'this', 'from', 'have', 'been', 'will',
    'are', 'was', 'were', 'not', 'but', 'all', 'can', 'into', 'out', 'use',
    'when', 'three', 'two', 'one', 'after', 'before', 'about', 'only', 'also',
    'status', 'report', 'task', 'done', 'true', 'false', 'null', 'http', 'https',
    'main', 'origin', 'relay', 'todo', 'scheduler', 'priority', 'ref',
    'delegated', 'subtask', 'finished', 'continue', 'review', 'passed', 'tests',
  ]);
  const tokens = String(text || '')
    .toLowerCase()
    .replace(/```[\s\S]*?```/g, ' ')
    .match(/[a-z][a-z0-9_-]{3,24}/g) || [];
  const counts = new Map();
  for (const t of tokens) {
    if (stop.has(t) || /^\d+$/.test(t)) continue;
    counts.set(t, (counts.get(t) || 0) + 1);
  }
  return [...counts.entries()]
    .sort((a, b) => b[1] - a[1])
    .slice(0, 5)
    .map(([k]) => k);
}

function fetchLiveStateOnce(serverBase, limit = 200) {
  return new Promise((resolve, reject) => {
    const u = new URL(`${serverBase}/v1/state?limit=${limit}`);
    let settled = false;
    let timer = null;
    const done = (err, val) => {
      if (settled) return;
      settled = true;
      if (timer) clearTimeout(timer);
      if (err) reject(err);
      else resolve(val);
    };
    const req = https.request(
      {
        hostname: u.hostname,
        port: u.port || 443,
        path: u.pathname + u.search,
        method: 'GET',
        timeout: 8000,
        ca: fs.readFileSync(CA_PATH),
        cert: fs.readFileSync(CERT_PATH),
        key: fs.readFileSync(KEY_PATH),
        rejectUnauthorized: false,
      },
      (res) => {
        const chunks = [];
        res.on('data', (c) => chunks.push(c));
        res.on('end', () => {
          const raw = Buffer.concat(chunks).toString('utf8');
          if (res.statusCode && res.statusCode >= 400) {
            return done(new Error(`HTTP ${res.statusCode}: ${raw.slice(0, 200)}`));
          }
          try {
            done(null, JSON.parse(raw));
          } catch (e) {
            done(e);
          }
        });
        res.on('error', (e) => done(e));
      },
    );
    timer = setTimeout(() => {
      const err = new Error(`wall-clock timeout contacting ${serverBase}`);
      req.destroy(err);
      done(err);
    }, 8000);
    req.on('timeout', () => {
      const err = new Error(`socket timeout contacting ${serverBase}`);
      req.destroy(err);
      done(err);
    });
    req.on('error', (e) => done(e));
    req.end();
  });
}

async function fetchLiveState(limit = 200) {
  let lastErr;
  for (const s of SERVERS) {
    try {
      return await fetchLiveStateOnce(s, limit);
    } catch (e) {
      lastErr = e;
    }
  }
  throw lastErr || new Error('no RELAY_SERVER endpoints configured');
}

export function syncMessagesIntoDb(db, messages) {
  const list = Array.isArray(messages) ? messages : [];
  const byId = new Map();
  for (const m of list) {
    if (m && Number(m.id) > 0) byId.set(Number(m.id), m);
  }
  const rootOf = (m) => {
    let cur = m;
    let guard = 0;
    while (cur && Number(cur.reply_to) > 0 && byId.has(Number(cur.reply_to)) && guard++ < 24) {
      cur = byId.get(Number(cur.reply_to));
    }
    return Number(cur?.id || m?.reply_to || m?.id || 0);
  };

  const upsertMsg = db.prepare(`
    INSERT INTO messages (id, root_id, reply_to, ts, kind, state, from_agent, to_agents, move, topic, body, body_text)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
    ON CONFLICT(id) DO UPDATE SET
      root_id=excluded.root_id,
      state=excluded.state,
      move=excluded.move,
      topic=excluded.topic,
      body=excluded.body,
      body_text=excluded.body_text
  `);
  const delFts = db.prepare('DELETE FROM messages_fts WHERE rowid = ?');
  const insFts = db.prepare('INSERT INTO messages_fts (rowid, body_text, from_agent, to_agents, topic, kind) VALUES (?, ?, ?, ?, ?, ?)');

  let synced = 0;
  db.exec('BEGIN');
  try {
    for (const m of list) {
      const id = Number(m?.id || 0);
      if (!id) continue;
      const kind = String(m.kind || 'msg');
      if (kind === 'progress' || kind === 'control') continue;
      const replyTo = Number(m.reply_to || 0);
      const rootId = rootOf(m);
      const ts = Number(m.ts || 0);
      const state = String(m.state || 'done');
      const fromAgent = cleanAgent(m.from);
      const toList = (Array.isArray(m.to) ? m.to : []).map(cleanAgent).filter(Boolean);
      const body = String(m.body || '');
      const bodyText = extractBodyText(body);
      const meta = parseDiscussMeta(body, kind);
      const topic = meta.topic || extractTopicKeywords(bodyText).slice(0, 3).join(',');
      upsertMsg.run(id, rootId, replyTo, ts, kind, state, fromAgent, toList.join(','), meta.move, topic, body, bodyText);
      delFts.run(id);
      insFts.run(id, bodyText, fromAgent, toList.join(' '), topic, kind);
      synced++;
    }
    recomputeGraph(db);
    db.prepare('INSERT OR REPLACE INTO meta (key, value) VALUES (?, ?)').run('last_sync_ms', String(Date.now()));
    db.exec('COMMIT');
  } catch (e) {
    db.exec('ROLLBACK');
    throw e;
  }
  return { synced };
}

function recomputeGraph(db) {
  const rows = db.prepare('SELECT id, root_id, reply_to, ts, kind, from_agent, to_agents, move, topic FROM messages ORDER BY id ASC').all();
  const byId = new Map(rows.map((r) => [Number(r.id), r]));
  const edges = new Map();
  const agents = new Set();

  const bumpEdge = (from, to, kind, move, ts, topic) => {
    if (!from || !to || from === to) return;
    if (HUMAN_OR_SYSTEM.has(from) || HUMAN_OR_SYSTEM.has(to)) return;
    if (to.startsWith('#') || from.startsWith('#')) return;
    agents.add(from);
    agents.add(to);
    const key = `${from}->${to}`;
    const e = edges.get(key) || {
      from, to, dialogue: 0, delegation: 0, review: 0, lastTs: 0, topics: new Set(),
    };
    if (kind === 'review') e.review++;
    else if (kind === 'task') e.delegation++;
    else if (move !== 'handoff') e.dialogue++;
    else e.delegation++;
    if (ts > e.lastTs) e.lastTs = ts;
    for (const kw of String(topic || '').split(',').filter(Boolean).slice(0, 3)) {
      if (e.topics.size < 6) e.topics.add(kw);
    }
    edges.set(key, e);
  };

  for (const r of rows) {
    const from = cleanAgent(r.from_agent);
    const targets = String(r.to_agents || '').split(',').map(cleanAgent).filter((t) => t && !t.startsWith('#'));
    for (const to of targets) {
      bumpEdge(from, to, r.kind, r.move, Number(r.ts || 0), r.topic);
    }
    // Also infer reply-to peer edge when replying to another agent's message/report
    if (Number(r.reply_to) > 0) {
      const parent = byId.get(Number(r.reply_to));
      if (parent) {
        const pFrom = cleanAgent(parent.from_agent);
        if (pFrom && pFrom !== from && !targets.includes(pFrom)) {
          bumpEdge(from, pFrom, r.kind, r.move, Number(r.ts || 0), r.topic);
        }
      }
    }
  }

  db.exec('DELETE FROM agent_edges; DELETE FROM agent_roles;');
  const insEdge = db.prepare(`
    INSERT INTO agent_edges (from_agent, to_agent, dialogue_count, delegation_count, review_count, total_weight, last_ts, sample_topics)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?)
  `);
  for (const e of edges.values()) {
    const weight = e.dialogue * 3 + e.review * 2 + e.delegation * 2;
    insEdge.run(e.from, e.to, e.dialogue, e.delegation, e.review, weight, e.lastTs, [...e.topics].join(','));
  }

  const insRole = db.prepare(`
    INSERT INTO agent_roles (agent, in_degree, out_degree, dialogue_ratio, reciprocity, inferred_role, top_peers)
    VALUES (?, ?, ?, ?, ?, ?, ?)
  `);
  for (const ag of agents) {
    const outEdges = [...edges.values()].filter((e) => e.from === ag);
    const inEdges = [...edges.values()].filter((e) => e.to === ag);
    const outDeg = outEdges.length;
    const inDeg = inEdges.length;
    const totalOut = outEdges.reduce((s, e) => s + e.dialogue + e.delegation + e.review, 0);
    const dlgOut = outEdges.reduce((s, e) => s + e.dialogue, 0);
    const revOut = outEdges.reduce((s, e) => s + e.review, 0);
    const peerSet = new Set([...outEdges.map((e) => e.to), ...inEdges.map((e) => e.from)]);
    const mutual = [...peerSet].filter((p) => edges.has(`${ag}->${p}`) && edges.has(`${p}->${ag}`)).length;
    const reciprocity = peerSet.size ? Number((mutual / peerSet.size).toFixed(2)) : 0;
    const dialogueRatio = totalOut ? Number((dlgOut / totalOut).toFixed(2)) : 0;
    let role = 'collaborator';
    if (outDeg >= 3 && inDeg >= 2) role = 'hub / synthesizer';
    else if (revOut > 0 && revOut >= dlgOut) role = 'challenger / reviewer';
    else if (dialogueRatio >= 0.5 && outDeg >= 1) role = 'catalyst / dialogue';
    else if (inDeg > outDeg) role = 'specialist / responder';
    else if (outDeg > inDeg) role = 'orchestrator / initiator';

    const peerWeights = new Map();
    for (const e of outEdges) peerWeights.set(e.to, (peerWeights.get(e.to) || 0) + e.dialogue * 3 + e.delegation * 2 + e.review * 2);
    for (const e of inEdges) peerWeights.set(e.from, (peerWeights.get(e.from) || 0) + e.dialogue * 3 + e.delegation * 2 + e.review * 2);
    const topPeers = [...peerWeights.entries()].sort((a, b) => b[1] - a[1]).slice(0, 3).map(([p]) => p).join(',');
    insRole.run(ag, inDeg, outDeg, dialogueRatio, reciprocity, role, topPeers);
  }
}

export function searchContext(db, query, limit = 10) {
  const cleanQ = String(query || '').trim().replace(/["']/g, ' ');
  if (!cleanQ) return { relay: [], obelisk: [] };
  const ftsQuery = cleanQ.split(/\s+/).filter(Boolean).map((t) => `"${t}"`).join(' OR ');
  const relay = db.prepare(`
    SELECT m.id, m.root_id, m.reply_to, m.ts, m.kind, m.from_agent, m.to_agents, m.move, m.topic,
           substr(m.body_text, 1, 240) AS snippet, bm25(messages_fts) AS rank
    FROM messages_fts
    JOIN messages m ON m.id = messages_fts.rowid
    WHERE messages_fts MATCH ?
    ORDER BY rank ASC, m.id DESC
    LIMIT ?
  `).all(ftsQuery, limit);

  // Best-effort federated search against Obelisk (~/.obelisk/obelisk.sqlite) if installed
  const obelisk = [];
  if (fs.existsSync(OBELISK_DB)) {
    try {
      const odb = new DatabaseSync(OBELISK_DB, { readOnly: true });
      const tables = odb.prepare("SELECT name FROM sqlite_master WHERE type='table'").all().map((r) => r.name);
      if (tables.includes('messages_fts') && tables.includes('messages')) {
        const rows = odb.prepare(`
          SELECT rowid AS id, substr(content, 1, 220) AS snippet
          FROM messages_fts WHERE messages_fts MATCH ? LIMIT ?
        `).all(ftsQuery, Math.min(limit, 5));
        for (const r of rows) obelisk.push(r);
      }
      odb.close();
    } catch {
      // Optional federation: never fail Relay context search if Obelisk schema differs
    }
  }
  return { relay, obelisk };
}

export function readGraph(db) {
  const edges = db.prepare('SELECT * FROM agent_edges ORDER BY total_weight DESC, last_ts DESC').all();
  const roles = db.prepare('SELECT * FROM agent_roles ORDER BY (in_degree + out_degree) DESC, agent ASC').all();
  return { edges, roles };
}

export function readThreadContext(db, rootId) {
  const msgs = db.prepare('SELECT id, root_id, reply_to, ts, kind, from_agent, to_agents, move, topic, substr(body_text, 1, 220) AS snippet FROM messages WHERE root_id = ? ORDER BY id ASC').all(Number(rootId));
  const topics = [...new Set(msgs.flatMap((m) => String(m.topic || '').split(',').filter(Boolean)))].slice(0, 6);
  let related = [];
  if (topics.length) {
    const ftsQuery = topics.map((t) => `"${t}"`).join(' OR ');
    related = db.prepare(`
      SELECT DISTINCT m.root_id, m.topic, substr(m.body_text, 1, 140) AS snippet
      FROM messages_fts
      JOIN messages m ON m.id = messages_fts.rowid
      WHERE messages_fts MATCH ? AND m.root_id != ?
      ORDER BY m.id DESC LIMIT 5
    `).all(ftsQuery, Number(rootId));
  }
  return { root_id: Number(rootId), messages: msgs, topics, related_threads: related };
}

export function recordTopicEntry(db, entry) {
  const stmt = db.prepare(`
    INSERT INTO topic_ledger (topic, ts, agent, entry_kind, branch, commit_sha, summary, outcome, ref_msg_id, parent_ids, supersedes_id, spec_ref, metrics_json)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
  `);
  const ts = Number(entry.ts || Date.now());
  const parentIds = Array.isArray(entry.parentIds)
    ? entry.parentIds.map((x) => Number(x)).filter((x) => x > 0).join(',')
    : String(entry.parentIds || '').trim();
  const metricsStr = typeof entry.metrics === 'string'
    ? entry.metrics
    : JSON.stringify(entry.metrics && typeof entry.metrics === 'object' ? entry.metrics : {});
  const res = stmt.run(
    String(entry.topic || 'general').trim(),
    ts,
    cleanAgent(entry.agent || 'ops'),
    String(entry.kind || 'decision').trim(),
    String(entry.branch || '').trim(),
    String(entry.commit || '').trim(),
    String(entry.summary || '').trim(),
    String(entry.outcome || '').trim(),
    Number(entry.refMsgId || 0),
    parentIds,
    Number(entry.supersedesId || 0),
    String(entry.specRef || '').trim(),
    metricsStr,
  );
  return { id: Number(res.lastInsertRowid), topic: entry.topic, ts };
}

export function buildOptimizationDag(ledgerRows) {
  const rows = [...(ledgerRows || [])].sort((a, b) => Number(a.id) - Number(b.id));
  const nodes = rows.map((r) => {
    const parents = String(r.parent_ids || '')
      .split(',')
      .map((s) => Number(s.trim()))
      .filter((n) => Number.isFinite(n) && n > 0);
    const supersedes = Number(r.supersedes_id || 0);
    let metrics = {};
    try {
      metrics = JSON.parse(String(r.metrics_json || '{}'));
    } catch {
      metrics = {};
    }
    return {
      id: Number(r.id),
      topic: r.topic,
      kind: r.entry_kind,
      agent: r.agent,
      branch: r.branch || '',
      commit: r.commit_sha || '',
      spec_ref: r.spec_ref || '',
      outcome: r.outcome || '',
      summary: r.summary || '',
      parents,
      supersedes,
      metrics,
    };
  });
  const idSet = new Set(nodes.map((n) => n.id));
  const edges = [];
  for (let i = 0; i < nodes.length; i++) {
    const n = nodes[i];
    if (n.supersedes > 0 && idSet.has(n.supersedes)) {
      edges.push({ from: n.supersedes, to: n.id, relation: 'supersedes' });
    }
    if (n.parents.length) {
      for (const p of n.parents) {
        if (idSet.has(p)) edges.push({ from: p, to: n.id, relation: 'feeds' });
      }
    } else if (i > 0 && n.supersedes === 0) {
      edges.push({ from: nodes[i - 1].id, to: n.id, relation: 'next' });
    }
  }
  const decisionEvolutions = nodes.filter((n) => n.kind === 'tla_update' || n.kind === 'design_update' || n.supersedes > 0);

  // Render flat boxed ASCII Optimization Flow DAG (md-lint compatible)
  const lines = [];
  for (let i = 0; i < nodes.length; i++) {
    const n = nodes[i];
    const tag = n.supersedes > 0 ? ` supersedes=#${n.supersedes}` : '';
    const ref = n.spec_ref ? ` [${n.spec_ref}]` : '';
    const out = n.outcome ? ` -> ${n.outcome}` : '';
    const label = `#${n.id} [${n.kind}] @${n.agent}${tag}${ref}: ${n.summary.slice(0, 48)}${out}`;
    const w = Math.max(label.length + 2, 40);
    const border = `  +${'-'.repeat(w)}+`;
    lines.push(border);
    lines.push(`  | ${label.padEnd(w - 2)} |`);
    lines.push(border);
    if (i < nodes.length - 1) {
      const mid = ' '.repeat(Math.floor(w / 2) + 2);
      lines.push(`${mid}|`);
      lines.push(`${mid}v`);
    }
  }

  return {
    nodes,
    edges,
    decision_evolution_count: decisionEvolutions.length,
    ascii: lines.join('\n'),
  };
}

export function runAutoStudy(db, topicQuery = '') {
  const cleanQ = String(topicQuery || '').trim();
  let msgs = [];
  if (cleanQ) {
    const ftsQ = cleanQ.replace(/["']/g, ' ').split(/\s+/).filter(Boolean).map(t => `"${t}"`).join(' OR ');
    msgs = db.prepare(`
      SELECT m.id, m.root_id, m.reply_to, m.ts, m.kind, m.state, m.from_agent, m.to_agents, m.move, m.topic, m.body_text
      FROM messages_fts
      JOIN messages m ON m.id = messages_fts.rowid
      WHERE messages_fts MATCH ?
      ORDER BY m.id ASC LIMIT 120
    `).all(ftsQ);
  } else {
    msgs = db.prepare(`
      SELECT id, root_id, reply_to, ts, kind, state, from_agent, to_agents, move, topic, body_text
      FROM messages ORDER BY id DESC LIMIT 120
    `).all().reverse();
  }

  const ledger = cleanQ
    ? db.prepare('SELECT * FROM topic_ledger WHERE topic LIKE ? ORDER BY ts ASC').all(`%${cleanQ}%`)
    : db.prepare('SELECT * FROM topic_ledger ORDER BY ts DESC LIMIT 40').all().reverse();

  const agents = new Set();
  const commits = new Set();
  const mrs = new Set();
  const roots = new Set();
  let taskCount = 0;
  let reportCount = 0;
  let dialogueCount = 0;

  for (const m of msgs) {
    if (m.from_agent && !HUMAN_OR_SYSTEM.has(m.from_agent)) agents.add(m.from_agent);
    if (m.root_id) roots.add(Number(m.root_id));
    if (m.kind === 'task') taskCount++;
    else if (m.kind === 'report') reportCount++;
    else if (m.kind === 'msg' && m.move !== 'handoff') dialogueCount++;
    const txt = String(m.body_text || '');
    for (const cm of txt.matchAll(/\b([0-9a-f]{7,12})\b/g)) {
      if (/[a-f]/.test(cm[1]) && /\d/.test(cm[1])) commits.add(cm[1]);
    }
    for (const mm of txt.matchAll(/(?:MR\s*!|PR\s*#|merge_requests\/)(\d+)/gi)) {
      mrs.add(mm[1]);
    }
  }

  const dialogueRatio = (taskCount + dialogueCount) > 0
    ? Number((dialogueCount / (taskCount + dialogueCount)).toFixed(2))
    : 0;
  const patchSpread = commits.size + mrs.size;
  const diagnosis = patchSpread >= 6 && dialogueCount < 2
    ? 'patch-spraying (many commits/MRs with minimal peer dialogue — switch to dedicated exp/<topic> branch)'
    : dialogueCount >= 2 && ledger.length > 0
      ? 'converging (peer dialogue + topic ledger active)'
      : 'observing (record hypotheses/decisions in topic_ledger for auto-study)';

  const dag = buildOptimizationDag(ledger);
  const fbRows = db.prepare("SELECT id, reply_to, ts, from_agent, body FROM messages WHERE kind = 'feedback' ORDER BY id DESC LIMIT 60").all();
  let fbUp = 0, fbDown = 0;
  const fbComments = [];
  for (const r of fbRows) {
    try {
      const j = JSON.parse(String(r.body || ''));
      if (j.type === 'vote') {
        if (j.vote === 'up') fbUp++;
        else if (j.vote === 'down') fbDown++;
      } else if (j.type === 'comment' && j.text) {
        fbComments.push({ id: r.id, target: Number(j.target || r.reply_to || 0), from: r.from_agent, text: String(j.text) });
      }
    } catch { /* ignore non-JSON feedback */ }
  }

  return {
    topic: cleanQ || 'all-recent',
    messages: msgs.length,
    threads: roots.size,
    agents: [...agents].sort(),
    tasks: taskCount,
    reports: reportCount,
    dialogues: dialogueCount,
    dialogue_ratio: dialogueRatio,
    commits_referenced: commits.size,
    mrs_referenced: mrs.size,
    ledger_entries: ledger.length,
    decision_evolutions: dag.decision_evolution_count,
    human_feedback: { up: fbUp, down: fbDown, comments: fbComments.slice(0, 15) },
    diagnosis,
    dag,
    recent_decisions: ledger.slice(-5).map(l => ({
      id: l.id, topic: l.topic, agent: l.agent, kind: l.entry_kind,
      branch: l.branch, commit: l.commit_sha, spec_ref: l.spec_ref || '',
      supersedes_id: Number(l.supersedes_id || 0), summary: l.summary, outcome: l.outcome,
    })),
  };
}

export function generateSpark(db) {
  const { edges, roles } = readGraph(db);
  const recent = db.prepare(`
    SELECT id, root_id, from_agent, topic, substr(body_text, 1, 160) AS snippet
    FROM messages
    WHERE kind IN ('report', 'msg', 'task') AND topic != ''
    ORDER BY id DESC LIMIT 30
  `).all();

  const agentList = roles.map((r) => r.agent).filter((a) => !HUMAN_OR_SYSTEM.has(a));
  const connected = new Set(edges.map((e) => `${e.from_agent}->${e.to_agent}`));

  // Find an under-connected pair of active agents to spark cross-pollination
  let pair = ['flowkit', 'opencode'];
  outer: for (let i = 0; i < agentList.length; i++) {
    for (let j = i + 1; j < agentList.length; j++) {
      const a = agentList[i];
      const b = agentList[j];
      if (!connected.has(`${a}->${b}`) && !connected.has(`${b}->${a}`)) {
        pair = [a, b];
        break outer;
      }
    }
  }
  if (agentList.length >= 2 && pair[0] === 'flowkit' && pair[1] === 'opencode' && !agentList.includes('flowkit')) {
    pair = [agentList[0], agentList[1]];
  }

  // Pick a recurring theme from recent messages
  const topicCounts = new Map();
  for (const r of recent) {
    for (const kw of String(r.topic || '').split(',').filter(Boolean)) {
      topicCounts.set(kw, (topicCounts.get(kw) || 0) + 1);
    }
  }
  const topTopics = [...topicCounts.entries()].sort((a, b) => b[1] - a[1]).slice(0, 3).map(([k]) => k);
  const theme = topTopics.join('-') || 'system-architecture';
  const prompt = [
    `@${pair[0]} @${pair[1]} [relay-discuss topic=${theme} turn=1/12 move=propose]`,
    `Open-ended peer exploration (no rigid task required): recent threads repeatedly touch \`${topTopics.join('`, `') || 'architecture & reliability'}\`.`,
    `Share one non-obvious bottleneck, blind spot, or cross-repo idea from your vantage point, challenge each other's assumptions, and see if a worthwhile insight or experiment emerges.`,
  ].join('\n');

  return { agents: pair, theme, topics: topTopics, prompt };
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const dbPath = typeof args.flags.db === 'string' ? args.flags.db : DEFAULT_DB;
  const asJson = Boolean(args.flags.json);
  const db = openDb(dbPath);

  try {
    if (args.cmd === 'sync') {
      let state;
      if (typeof args.flags.input === 'string') {
        state = JSON.parse(fs.readFileSync(args.flags.input, 'utf8'));
      } else {
        state = await fetchLiveState(Number(args.flags.limit || 200));
      }
      const res = syncMessagesIntoDb(db, state.messages || []);
      const g = readGraph(db);
      const out = { ok: true, db: dbPath, synced: res.synced, edges: g.edges.length, agents: g.roles.length };
      console.log(asJson ? JSON.stringify(out, null, 2) : `relay-context: synced ${out.synced} messages (${out.agents} agents, ${out.edges} directed edges) -> ${dbPath}`);
    } else if (args.cmd === 'search') {
      const q = args.positional.join(' ');
      const limit = Number(args.flags.limit || 10);
      const res = searchContext(db, q, limit);
      if (asJson) {
        console.log(JSON.stringify(res, null, 2));
      } else {
        console.log(`Relay context hits (${res.relay.length}) for "${q}":`);
        for (const r of res.relay) {
          console.log(`  #${r.id} (root #${r.root_id}) [${r.kind}/${r.move}] @${r.from_agent} -> ${r.to_agents || '-'}: ${String(r.snippet).replace(/\s+/g, ' ').slice(0, 120)}`);
        }
        if (res.obelisk.length) {
          console.log(`Obelisk federated hits (${res.obelisk.length}):`);
          for (const o of res.obelisk) {
            console.log(`  [obelisk #${o.id}] ${String(o.snippet).replace(/\s+/g, ' ').slice(0, 120)}`);
          }
        }
      }
    } else if (args.cmd === 'graph') {
      const g = readGraph(db);
      if (asJson) {
        console.log(JSON.stringify(g, null, 2));
      } else {
        console.log(`Inferred Agent Roles (${g.roles.length}):`);
        for (const r of g.roles) {
          console.log(`  @${r.agent} — ${r.inferred_role} (in=${r.in_degree}, out=${r.out_degree}, dialogue=${r.dialogue_ratio}, reciprocity=${r.reciprocity}, peers=${r.top_peers})`);
        }
        console.log(`\nTop Agent Edges (${g.edges.length}):`);
        for (const e of g.edges.slice(0, 15)) {
          console.log(`  @${e.from_agent} -> @${e.to_agent} [w=${e.total_weight}: dlg=${e.dialogue_count} del=${e.delegation_count} rev=${e.review_count}] topics=${e.sample_topics}`);
        }
      }
    } else if (args.cmd === 'thread') {
      const rid = Number(args.positional[0] || 0);
      const t = readThreadContext(db, rid);
      console.log(JSON.stringify(t, null, 2));
    } else if (args.cmd === 'spark') {
      const sp = generateSpark(db);
      console.log(asJson ? JSON.stringify(sp, null, 2) : sp.prompt);
    } else if (args.cmd === 'record') {
      const summary = args.positional.join(' ').trim();
      if (!summary) {
        console.error('Usage: relay-context.mjs record --topic <slug> [--agent name] [--kind hypothesis|experiment|decision|result] [--branch b] [--commit sha] [--outcome ok|fail] "<summary>"');
        process.exitCode = 2;
      } else {
        const res = recordTopicEntry(db, {
          topic: typeof args.flags.topic === 'string' ? args.flags.topic : 'general',
          agent: typeof args.flags.agent === 'string' ? args.flags.agent : 'ops',
          kind: typeof args.flags.kind === 'string' ? args.flags.kind : 'decision',
          branch: typeof args.flags.branch === 'string' ? args.flags.branch : '',
          commit: typeof args.flags.commit === 'string' ? args.flags.commit : '',
          outcome: typeof args.flags.outcome === 'string' ? args.flags.outcome : '',
          refMsgId: Number(args.flags.ref || 0),
          parentIds: typeof args.flags.parents === 'string' ? args.flags.parents : '',
          supersedesId: Number(args.flags.supersedes || 0),
          specRef: typeof args.flags['spec-ref'] === 'string' ? args.flags['spec-ref'] : '',
          metrics: typeof args.flags.metrics === 'string' ? args.flags.metrics : '{}',
          summary,
        });
        console.log(asJson ? JSON.stringify(res, null, 2) : `relay-context: recorded ledger #${res.id} on topic=${res.topic}`);
      }
    } else if (args.cmd === 'auto-study') {
      const study = runAutoStudy(db, args.positional.join(' '));
      if (asJson) {
        console.log(JSON.stringify(study, null, 2));
      } else {
        console.log(`Auto-Study Report (${study.topic}):`);
        console.log(`  messages=${study.messages} threads=${study.threads} agents=${study.agents.join(',') || '-'}`);
        console.log(`  tasks=${study.tasks} reports=${study.reports} dialogues=${study.dialogues} (dialogue_ratio=${study.dialogue_ratio})`);
        console.log(`  commits=${study.commits_referenced} mrs=${study.mrs_referenced} ledger_entries=${study.ledger_entries} decision_evolutions=${study.decision_evolutions}`);
        if (study.human_feedback) {
          console.log(`  human_feedback: up=${study.human_feedback.up} down=${study.human_feedback.down} comments=${study.human_feedback.comments.length}`);
        }
        console.log(`  diagnosis: ${study.diagnosis}`);
        if (study.dag && study.dag.ascii) {
          console.log('  Optimization Flow DAG:');
          console.log(study.dag.ascii);
        }
      }
    } else {
      console.error('Usage: relay-context.mjs <sync|search|graph|thread|spark|record|auto-study> [options]');
      process.exitCode = 2;
    }
  } finally {
    db.close();
  }
}

if (import.meta.url === `file://${process.argv[1]}`) {
  main().catch((err) => {
    console.error(err?.stack || err);
    process.exitCode = 1;
  });
}
