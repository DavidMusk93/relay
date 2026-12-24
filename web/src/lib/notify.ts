export type NotifyCandidate = {
  id: number;
  targetId: number;
  from: string;
  ts: number;
  body: string;
  jobKey: string;
};

export type NotifyPlanResult = {
  toDeliver: NotifyCandidate[];
  nextHighWater: number;
};

/**
 * Pure deterministic planner for desktop report notifications:
 * 1. Strictly orders candidates by Raft message ID ascending (monotonic order).
 * 2. Deduplicates by report ID (never re-notifies <= highWater or already-notified IDs).
 * 3. Deduplicates by jobKey (`from:targetId`) both against recent history (60s window)
 *    and within the same batch (retaining the latest report for a job while preserving order).
 * 4. Enforces recency cutoff (`maxAgeMs`, default 5m) so cached/historical reports never fire.
 */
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
    persisted: Record<string, number>;
    activeFocusRoot?: number;
    isVisible?: boolean;
  },
): NotifyPlanResult {
  const jobCooldownMs = opts.jobCooldownMs ?? 60_000;
  const maxBurst = opts.maxBurst ?? 3;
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
  const seenInBatch = new Set<number>();
  const eligible: NotifyCandidate[] = [];

  for (const rep of reports) {
    const id = Number(rep.id || 0);
    if (id <= opts.highWater || seenInBatch.has(id)) continue;
    seenInBatch.add(id);
    if (opts.notifiedIds.has(id) || opts.persisted[String(id)]) continue;
    const ts = Number(rep.ts || 0);
    if (!(ts > 0 && opts.now - ts <= opts.maxAgeMs)) continue;
    const targetId = Number(rep.reply_to || id);
    if (opts.isVisible && opts.activeFocusRoot === targetId) continue;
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
