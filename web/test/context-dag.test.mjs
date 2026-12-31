import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { recordTopicEntry, buildOptimizationDag, runAutoStudy } from '../../scripts/relay-context.mjs';

test('topic_ledger records TLA/design decision evolution and auto-study renders flat optimization DAG', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'relay-dag-'));
  const dbPath = path.join(dir, 'ctx.sqlite');
  const db = new DatabaseSync(dbPath);
  try {
    db.exec(`
      CREATE TABLE messages (id INTEGER PRIMARY KEY, root_id INTEGER, reply_to INTEGER, ts INTEGER, kind TEXT, state TEXT, from_agent TEXT, to_agents TEXT, move TEXT, topic TEXT, body TEXT, body_text TEXT);
      CREATE VIRTUAL TABLE messages_fts USING fts5(body_text, from_agent, to_agents, topic, kind, tokenize='unicode61');
      CREATE TABLE topic_ledger (
        id INTEGER PRIMARY KEY AUTOINCREMENT, topic TEXT NOT NULL, ts INTEGER NOT NULL,
        agent TEXT NOT NULL, entry_kind TEXT NOT NULL, branch TEXT NOT NULL DEFAULT '',
        commit_sha TEXT NOT NULL DEFAULT '', summary TEXT NOT NULL, outcome TEXT NOT NULL DEFAULT '',
        ref_msg_id INTEGER NOT NULL DEFAULT 0, parent_ids TEXT NOT NULL DEFAULT '',
        supersedes_id INTEGER NOT NULL DEFAULT 0, spec_ref TEXT NOT NULL DEFAULT '',
        metrics_json TEXT NOT NULL DEFAULT '{}'
      );
    `);

    const n1 = recordTopicEntry(db, {
      topic: 'cdn-jitter', agent: 'flowkit', kind: 'plan', branch: 'exp-cdn-jitter',
      summary: 'Initial auto-plan for CDN CPU/Mem stabilization',
    });
    const n2 = recordTopicEntry(db, {
      topic: 'cdn-jitter', agent: 'opencode', kind: 'tla_update', branch: 'exp-cdn-jitter',
      parentIds: [n1.id], specRef: 'specs/cdn_buffer.ts',
      summary: 'Add backpressure invariant to TLA+ spec',
    });
    const n3 = recordTopicEntry(db, {
      topic: 'cdn-jitter', agent: 'se', kind: 'design_update', branch: 'exp-cdn-jitter',
      parentIds: [n2.id], supersedesId: n2.id, specRef: 'docs/designs/cdn-pool.md',
      metrics: { cpu_p99_delta: -0.22, rss_gib: 18.4 }, outcome: 'converged',
      summary: 'Switch to bounded zero-copy ring pool',
    });

    const study = runAutoStudy(db, 'cdn-jitter');
    assert.equal(study.ledger_entries, 3);
    assert.equal(study.decision_evolutions, 2);
    assert.equal(study.dag.nodes.length, 3);
    assert.ok(study.dag.edges.some((e) => e.from === n2.id && e.to === n3.id && e.relation === 'supersedes'));
    assert.ok(study.dag.ascii.includes('tla_update'));
    assert.ok(study.dag.ascii.includes('design_update'));
    assert.ok(study.dag.ascii.includes(`supersedes=#${n2.id}`));

    const dagDirect = buildOptimizationDag(db.prepare('SELECT * FROM topic_ledger ORDER BY id ASC').all());
    assert.equal(dagDirect.nodes[2].metrics.cpu_p99_delta, -0.22);
  } finally {
    db.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
