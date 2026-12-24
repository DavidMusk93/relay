export type NotifyCandidate = {
  id: number;
  targetId: number;
  from: string;
  ts: number;
  body: string;
  jobKey: string;
  contentKey: string;
  tag: string;
};

export type NotifyPlanResult = {
  toDeliver: NotifyCandidate[];
  nextHighWater: number;
};

/**
 * Notifications are a "you were away" signal, not a live ticker:
 *
 * 1. Nothing is delivered while the tab is visible. The operator is already
 *    looking at the board, so a popup only repeats what the feed shows
 *    (this is what made the old policy feel duplicated and unnecessary).
 * 2. Strictly ordered by ascending Raft message ID.
 * 3. One notification per thread (`relay-job-<target>`, replaced in place)
 *    and at most one per thread per `jobCooldownMs` (default 10 min).
 * 4. Same logical report never notifies twice: deduplicated by report ID and
 *    by content identity (`from`, target, 240 normalised body chars hashed),
 *    so a re-published report with a fresh message ID is still one event.
 * 5. Recency cutoff (`maxAgeMs`, default 5 min) so cached or historical
 *    reports hydrated from browser storage never fire.
 */

/** One notification per thread per away-window; the OS notification itself is
 * replaced in place by tag, so a cooldown is what stops the "ping per report"
 * repetition the operator reported. */
export const NOTIFY_JOB_COOLDOWN_MS = 10 * 60 * 1000;

/** Stable OS notification identity: one slot per thread, replaced on update. */
export function notificationTag(targetId: number): string {
  return 'relay-job-' + targetId;
}

/** FNV-1a 32-bit; only used to keep the persisted dedup map small. */
function shortHash(s: string): string {
  let h = 0x811c9dc5;
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  return h.toString(16);
}

/**
 * Content identity of one report: `from` + target thread + a digest of the
 * body head. Whitespace is normalised so a re-serialised report body hashes
 * the same as the original.
 */
export function notificationContentKey(from: string, targetId: number, body: string): string {
  const norm = String(body || '').replace(/\s+/g, ' ').trim().slice(0, 240);
  return `${from}:${targetId}:${shortHash(norm)}`;
}

export function planOrderedNotifications(
  msgs: any[],
  opts: {
    highWater: number;
    now: number;
    maxAgeMs: number;
    jobCooldownMs?: number;
    maxBurst?: number;
    notifiedIds: Set<number>;
    notifiedJobs: Map<string, number>;
    notifiedContent?: Set<string>;
    persisted: Record<string, number>;
    isVisible?: boolean;
  },
): NotifyPlanResult {
  const jobCooldownMs = opts.jobCooldownMs ?? NOTIFY_JOB_COOLDOWN_MS;
  const maxBurst = opts.maxBurst ?? 3;
  const notifiedContent = opts.notifiedContent ?? new Set<string>();
  const reports = (msgs || [])
    .filter(m => m && m.kind === 'report' && m.from && m.from !== 'lead' && Number(m.id || 0) > 0)
    .sort((a, b) => Number(a.id) - Number(b.id));

  if (!reports.length) {
    return { toDeliver: [], nextHighWater: opts.highWater };
  }

  const maxSeen = Number(reports[reports.length - 1].id || 0);
  if (opts.highWater < 0) {
    return { toDeliver: [], nextHighWater: maxSeen };
  }

  const nextHighWater = Math.max(opts.highWater, maxSeen);
  // A visible tab consumes the backlog too: the feed already shows it, and the
  // next hidden poll must not resurrect those reports as fresh push events.
  if (opts.isVisible) {
    return { toDeliver: [], nextHighWater };
  }

  const seenInBatch = new Set<number>();
  const seenContent = new Set<string>();
  const eligible: NotifyCandidate[] = [];

  for (const rep of reports) {
    const id = Number(rep.id || 0);
    if (id <= opts.highWater || seenInBatch.has(id)) continue;
    seenInBatch.add(id);
    if (opts.notifiedIds.has(id) || opts.persisted[String(id)]) continue;
    const ts = Number(rep.ts || 0);
    if (!(ts > 0 && opts.now - ts <= opts.maxAgeMs)) continue;
    const targetId = Number(rep.reply_to || id);
    const contentKey = notificationContentKey(String(rep.from), targetId, String(rep.body ?? ''));
    if (
      seenContent.has(contentKey) ||
      notifiedContent.has(contentKey) ||
      opts.persisted['c:' + contentKey]
    ) continue;
    seenContent.add(contentKey);
    const jobKey = `${rep.from}:${targetId}`;
    const lastJobTs = Math.max(
      opts.notifiedJobs.get(jobKey) || 0,
      Number(opts.persisted['job:' + jobKey] || 0),
    );
    if (lastJobTs > 0 && opts.now - lastJobTs < jobCooldownMs) continue;
    eligible.push({
      id,
      targetId,
      from: String(rep.from),
      ts,
      body: String(rep.body ?? ''),
      jobKey,
      contentKey,
      tag: notificationTag(targetId),
    });
  }

  // Within the same batch, if multiple reports exist for the same jobKey,
  // keep only the newest report for that job while preserving strict ascending ID order.
  const latestByJob = new Map<string, number>();
  for (const item of eligible) {
    latestByJob.set(item.jobKey, item.id);
  }
  const deduped = eligible.filter(item => latestByJob.get(item.jobKey) === item.id);
  const toDeliver = deduped.length > maxBurst ? deduped.slice(deduped.length - maxBurst) : deduped;
  return { toDeliver, nextHighWater };
}
