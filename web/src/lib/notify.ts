import { reportParts, parseReport } from './report.js';
import { isRoutingLine, isInternalNoiseMessage } from './view.js';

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

export type NotifySuppressionReason =
  | 'cold-start'
  | 'visible'
  | 'duplicate'
  | 'routing'
  | 'status'
  | 'stale'
  | 'content'
  | 'cooldown'
  | 'superseded'
  | 'burst';

export type NotifySuppression = {
  id: number;
  from: string;
  targetId: number;
  reason: NotifySuppressionReason;
};

export type NotifyPlanResult = {
  toDeliver: NotifyCandidate[];
  nextHighWater: number;
  suppressed: NotifySuppression[];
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
 *    so a re-published report with a fresh message ID is still one event. A
 *    content claim expires after `contentClaimTtlMs` (>= 2 x cooldown), so a
 *    genuine later repeat of the same headline is not suppressed forever.
 * 5. No recency cutoff on an established watermark: a report above the
 *    browser's watermark was never seen, so sleeping or suspending the tab
 *    must not expire it (the old 5-minute cutoff silently dropped deliveries
 *    that arrived while the machine was asleep, #85876). Cold start already
 *    consumes history without notifying.
 * 6. Value gate (`reportSignal`): an explicit no-change status report and an
 *    internal-noise report (L1 fast review, todo-confirmation review,
 *    scheduler task, relay-wait/routing line) never notify. A report without
 *    an explicit no-change marker is fail-open (delivery), so an analytical
 *    answer, review finding or decision request is never dropped for lacking
 *    a commit keyword; failures, timeouts and human-decision escalations always
 *    notify. Suppression must not become a tombstone: a skipped report takes
 *    no claim, so the next genuine report on that thread still fires, and the
 *    watermark still advances past it (checked by
 *    `web/spec/notify_value_gate.ts` and `web/spec/event_attention.ts`).
 */

/** One notification per thread per away-window; the OS notification itself is
 * replaced in place by tag, so a cooldown is what stops the "ping per report"
 * repetition the operator reported. */
export const NOTIFY_JOB_COOLDOWN_MS = 10 * 60 * 1000;

/**
 * Content claims are a hint, not a tombstone. Two reports can legitimately open
 * with the same words (`Status: done`), and a thread can repeat a headline later
 * in the day, so a claim must age out instead of suppressing that thread and
 * content prefix forever. The window is never shorter than two cooldown windows
 * so it always covers the cooldown doubling. */
export const NOTIFY_CONTENT_TTL_MS = 20 * 60 * 1000;

/** Content-claim lifetime for a given cooldown: at least `2 x cooldown`. */
export function contentClaimTtlMs(jobCooldownMs?: number): number {
  const cooldown = Number(jobCooldownMs) > 0 ? Number(jobCooldownMs) : NOTIFY_JOB_COOLDOWN_MS;
  return Math.max(NOTIFY_CONTENT_TTL_MS, cooldown * 2);
}

/** Whether a stored content claim is still inside its live window. */
export function contentClaimLive(claimedAt: number, now: number, jobCooldownMs?: number): boolean {
  const ts = Number(claimedAt) || 0;
  if (!(ts > 0)) return false;
  // A claim stamped in the future (clock skew) is treated as live, so skew can
  // only ever suppress a popup, never resurrect a delivered one.
  return now - ts < contentClaimTtlMs(jobCooldownMs);
}

/**
 * Drop expired claims from the persisted dedup map, then bound its size.
 * Message-id claims stay until they are evicted by size: a Raft id is unique, so
 * replaying it is always a duplicate, while content and job claims carry a
 * window and must be released when it ends.
 */
export function prunePersistedClaims(
  persisted: Record<string, number>,
  now: number,
  opts?: { jobCooldownMs?: number; maxEntries?: number },
): Record<string, number> {
  const jobCooldownMs = opts?.jobCooldownMs ?? NOTIFY_JOB_COOLDOWN_MS;
  const maxEntries = Number(opts?.maxEntries) > 0 ? Number(opts!.maxEntries) : 240;
  const ttl = contentClaimTtlMs(jobCooldownMs);
  const live: [string, number][] = [];
  for (const key of Object.keys(persisted || {})) {
    const ts = Number(persisted[key] || 0);
    if (!(ts > 0)) continue;
    if (key.startsWith('c:')) { if (!contentClaimLive(ts, now, jobCooldownMs)) continue; }
    else if (key.startsWith('job:')) { if (now - ts >= ttl) continue; }
    live.push([key, ts]);
  }
  live.sort((a, b) => a[1] - b[1]);
  const survivors = live.length > maxEntries ? live.slice(live.length - maxEntries) : live;
  const next: Record<string, number> = {};
  for (const [key, ts] of survivors) next[key] = ts;
  return next;
}

/** Stable OS notification identity: one slot per task, replaced on update. */
export function notificationTag(targetId: number): string {
  return 'relay-job-' + targetId;
}

/**
 * Resolve per-subtask notification identity for a Raft completion event.
 * Parallel sibling subtasks (e.g. #114097, #114098, #114099) share `root_id`
 * (#103753) but have distinct `reply_to` task IDs. Keying OS `tag` and
 * `jobKey` on `taskId = reply_to || root_id || msg_id` prevents sibling
 * completions from overwriting each other or colliding on cooldown, while
 * `rootId` preserves thread-level unread accounting.
 */
export function raftEventNotificationTarget(ev: RaftCompletionEvent): {
  taskId: number;
  rootId: number;
  tag: string;
  jobKey: string;
} {
  const taskId = Number(ev && (ev.reply_to || ev.root_id || ev.msg_id)) || 0;
  const rootId = Number(ev && (ev.root_id || ev.reply_to || ev.msg_id)) || 0;
  const from = String((ev && ev.from) || '');
  return {
    taskId,
    rootId,
    tag: notificationTag(taskId),
    jobKey: `${from}:${taskId}`,
  };
}

/**
 * Whether a Raft completion event suppressed from OS notification delivery
 * should still surface an in-app completion toast so it is never silently missed.
 * - `blocked` (OS alerts off / permission denied): always toast.
 * - `visible` (tab focused): toast unless the operator is already focused on
 *   this exact task or its parent thread.
 * - `duplicate` / `status` / `stale` / `read`: never toast.
 */
export function shouldToastInAppCompletion(
  reason: 'visible' | 'blocked' | 'duplicate' | 'status' | 'stale' | 'read',
  taskId: number,
  rootId: number,
  focusRoot: number,
): boolean {
  if (reason === 'blocked') return true;
  if (reason === 'visible') {
    const f = Number(focusRoot) || 0;
    if (!f) return true;
    return f !== Number(taskId) && f !== Number(rootId);
  }
  return false;
}

/**
 * Whether the operator is actually in front of Relay right now.
 * `document.hidden` alone is not presence: a desktop browser window that sits
 * behind another application or on a second monitor still reports the tab as
 * visible, so treating it as "operator is watching" swallowed every background
 * report (#85876). Presence requires a visible tab that also owns keyboard
 * focus; hidden or unfocused tabs are the "away" case and notify.
 */
export function operatorPresent(hidden: boolean, hasFocus: boolean): boolean {
  return !hidden && !!hasFocus;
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
    /** Optional explicit cutoff; omitted/0 means an established watermark
     *  never expires an unseen report (sleep/suspension safe). */
    maxAgeMs?: number;
    jobCooldownMs?: number;
    maxBurst?: number;
    notifiedIds: Set<number>;
    notifiedJobs: Map<string, number>;
    /** In-memory content claims: contentKey -> claim timestamp (ms). */
    notifiedContent?: Map<string, number>;
    persisted: Record<string, number>;
    isVisible?: boolean;
  },
): NotifyPlanResult {
  const jobCooldownMs = opts.jobCooldownMs ?? NOTIFY_JOB_COOLDOWN_MS;
  const maxBurst = opts.maxBurst ?? 3;
  const notifiedContent = opts.notifiedContent ?? new Map<string, number>();
  // Structure only: the watermark is computed over every real report, so a
  // suppressed one is consumed rather than left for a later poll to replay.
  const reports = (msgs || [])
    .filter(m => m && (m.kind === 'report' || m.kind === 'review_escalation')
      && m.from && m.from !== 'lead' && Number(m.id || 0) > 0)
    .sort((a, b) => Number(a.id) - Number(b.id));

  const suppressed: NotifySuppression[] = [];
  const note = (rep: any, reason: NotifySuppressionReason) => {
    suppressed.push({
      id: Number(rep.id || 0),
      from: String(rep.from || ''),
      targetId: Number(rep.reply_to || rep.id || 0),
      reason,
    });
  };

  if (!reports.length) {
    return { toDeliver: [], nextHighWater: opts.highWater, suppressed };
  }

  const maxSeen = Number(reports[reports.length - 1].id || 0);
  if (opts.highWater < 0) {
    for (const rep of reports) note(rep, 'cold-start');
    return { toDeliver: [], nextHighWater: maxSeen, suppressed };
  }

  const nextHighWater = Math.max(opts.highWater, maxSeen);
  // Only a tab the operator is actually looking at consumes silently. The
  // caller decides presence with `operatorPresent(hidden, hasFocus)`: a visible
  // but unfocused window is still "away" and must notify.
  if (opts.isVisible) {
    for (const rep of reports) if (Number(rep.id || 0) > opts.highWater) note(rep, 'visible');
    return { toDeliver: [], nextHighWater, suppressed };
  }

  const maxAgeMs = Number(opts.maxAgeMs) > 0 ? Number(opts.maxAgeMs) : 0;
  const seenInBatch = new Set<number>();
  const seenContent = new Set<string>();
  const eligible: NotifyCandidate[] = [];

  for (const rep of reports) {
    const id = Number(rep.id || 0);
    if (id <= opts.highWater || seenInBatch.has(id)) continue;
    seenInBatch.add(id);
    if (opts.notifiedIds.has(id) || opts.persisted[String(id)]) { note(rep, 'duplicate'); continue; }
    if (isRoutingLine(rep)) { note(rep, 'routing'); continue; }
    // Value gate: a routing line or a status-only report is consumed here,
    // before any claim is taken, so it can neither wake the operator nor spend
    // the thread's cooldown window on something with nothing to say.
    if (reportSignal(rep.body) === 'status') { note(rep, 'status'); continue; }
    const ts = Number(rep.ts || 0);
    if (!(ts > 0) || (maxAgeMs > 0 && opts.now - ts > maxAgeMs)) { note(rep, 'stale'); continue; }
    const targetId = Number(rep.reply_to || id);
    const contentKey = notificationContentKey(String(rep.from), targetId, String(rep.body ?? ''));
    if (
      seenContent.has(contentKey) ||
      contentClaimLive(notifiedContent.get(contentKey) || 0, opts.now, jobCooldownMs) ||
      contentClaimLive(opts.persisted['c:' + contentKey], opts.now, jobCooldownMs)
    ) { note(rep, 'content'); continue; }
    seenContent.add(contentKey);
    const jobKey = `${rep.from}:${targetId}`;
    const lastJobTs = Math.max(
      opts.notifiedJobs.get(jobKey) || 0,
      Number(opts.persisted['job:' + jobKey] || 0),
    );
    if (lastJobTs > 0 && opts.now - lastJobTs < jobCooldownMs) { note(rep, 'cooldown'); continue; }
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
  const superseded = eligible.filter(item => latestByJob.get(item.jobKey) !== item.id);
  for (const item of superseded) note(item, 'superseded');
  const deduped = eligible.filter(item => latestByJob.get(item.jobKey) === item.id);
  const cut = deduped.length > maxBurst ? deduped.length - maxBurst : 0;
  for (const item of deduped.slice(0, cut)) note(item, 'burst');
  const toDeliver = cut ? deduped.slice(cut) : deduped;
  return { toDeliver, nextHighWater, suppressed };
}

/** Why a report is or is not worth waking the operator with. */
export type ReportSignal = 'failure' | 'delivery' | 'status';

/**
 * Bodies that explicitly state the report changed nothing. Checked before the
 * delivery markers on purpose: a verification report usually cites the commits
 * it did not author ("verified on origin/main <sha>, no new code change"), so
 * the sha must not be read as a delta.
 */
const STATUS_ONLY_MARKERS: RegExp[] = [
  /no new code change/i,
  /no code changes?\b/i,
  /nothing (?:has )?changed/i,
  /no changes? (?:were |was )?made/i,
  /did not (?:change|modify|push|commit|dispatch)/i,
  /\bnot dispatched\b/i,
  /false escalation/i,
  /本轮(?:无|没有|未)[^。；\n]{0,14}(?:改动|变更|提交|修改|推送|派发|产品|源码|重启|改写|部署)/,
  /本轮只(?:做|是|为)/,
  /我?只做了只读(?:核验|复核|检查|读回)/,
  /未修改源码/,
  /未产生新提交/,
  /不重复实现/,
  /无需(?:重派|改动|修改|新增提交)/,
  /没有遗漏/,
  /误判升级/,
  /暂无可合成/,
  /\b0\/\d+\s*子任务结算/,
  /无(?:新增|新的)?(?:代码)?改动/,
  /未(?:新增|创建)(?:任何)?(?:提交|代码|worker|端口)/,
  /重复批准/,
];

/**
 * Markers that only mean "nothing changed" when there is no delivery marker.
 * `仍为 unknown` can appear in a real delivery ("MR merged; one counter still
 * unknown") and must not suppress it, while a report whose whole conclusion is
 * an unchanged unknown is a status line.
 */
const WEAK_STATUS_MARKERS: RegExp[] = [
  /(?:仍|保持|依然)(?:为|是)?\s*`?unknown`?/i,
  /全部\s*`?unknown`/i,
  /状态未变|仍(?:缺|未变)/,
];

/**
 * Human-decision / blocker markers: an approval or authorization request is
 * the opposite of a status line. It always reaches the operator even when the
 * report also says it changed no code.
 */
const DECISION_MARKERS: RegExp[] = [
  /human decision required/i,
  /human-authorization/i,
  /\brelay-approve\b/,
  /\brelay-blocker\b/,
  /需要(?:操作员|人工|你)?(?:决定|授权|确认|批准)/,
  /等待(?:操作员|人工|你)(?:决定|授权|确认|批准)/,
  /未获授权|尚未获得[^。\n]{0,24}授权/i,
  /waiting (?:on|for) (?:the )?(?:operator|approval)/i,
];

/** Markers that something shipped: a commit, a merge, a deploy, a fixed bug. */
const DELIVERY_MARKERS: RegExp[] = [
  /\b[0-9a-f]{7,40}\b/, // commit sha, tree/digest
  /\b(?:pushed|merged|deployed|committed|released|shipped)\b/i,
  /\bMR\s*!\d+/i,
  /\bPR\s*#\d+/i,
  /\/pull\/\d+/,
  /已(?:推送|合并|合入|部署|提交|实现|修复|落地|上线|完成|就绪|交付|通过)/,
  /(?:完成|就绪|通过验证)/,
  /新增(?:测试|用例)|测试通过|tests? (?:pass|green)/i,
  /\brelay-chart\b/,
  /VERDICT:\s*(?:FAIL|PASS)/i,
];

/**
 * The conclusion zone of a report: its chip plus the head of the narrative.
 * Reports in this board lead with the conclusion, so a "this round changed
 * nothing" statement is read there — not from a stray `unknown` inside a table
 * three paragraphs down, which would otherwise suppress a real delivery.
 */
function reportText(body: unknown): { full: string; head: string } {
  const parts = reportParts(body);
  const chip = String(parts.chip || '');
  const narrative = String(parts.narrative || '');
  const full = `${chip}\n${narrative}`.trim() || String(body ?? '');
  const head = `${chip}\n${narrative.slice(0, 240)}`.trim() || full;
  return { full, head };
}

/**
 * Classify a report body. `failure` is taken from the structured status the
 * runner sets (a timeout, an error, an operator stop) so a *new* block still
 * wakes the operator, while prose that merely restates an old block does not.
 *
 * Fail-open: only an explicit no-change/status marker or internal noise is
 * `status`. A substantive report with no commit keyword (an analytical answer,
 * a review finding, a question) is `delivery`, never silently dropped as a
 * status line. This is the fix for #106023 / #102014, which the old
 * default-to-status gate swallowed.
 */
export function reportSignal(body: unknown): ReportSignal {
  const parsed = parseReport(body);
  const status = String((parsed && parsed.status) || '').toLowerCase();
  if (status === 'error' || status === 'stopped' || status === 'timeout') return 'failure';
  const { full, head } = reportText(body);
  if (DECISION_MARKERS.some(re => re.test(head))) return 'failure';
  if (isInternalNoiseMessage({ kind: 'report', body: full })) return 'status';
  if (STATUS_ONLY_MARKERS.some(re => re.test(head))) return 'status';
  if (DELIVERY_MARKERS.some(re => re.test(full))) return 'delivery';
  if (WEAK_STATUS_MARKERS.some(re => re.test(head))) return 'status';
  const compact = head.replace(/\s+/g, ' ').trim();
  if (!compact || /^(?:done|ok|ack|received|已收到|收到|status:?\s*ok)\.?$/i.test(compact)) return 'status';
  return 'delivery';
}

export type RaftCompletionEvent = {
  seq: number;
  msg_id: number;
  reply_to?: number;
  root_id?: number;
  from: string;
  kind?: string;
  status?: string;
  summary?: string;
  ts?: number;
};

export type RaftEventSyncPlan = {
  nextClientCursor: number;
  toNotify: RaftCompletionEvent[];
  suppressed: { ev: RaftCompletionEvent; reason: 'visible' | 'blocked' | 'duplicate' | 'status' | 'stale' | 'read' }[];
  unreadRootIds: number[];
  /** Only explicit operator acknowledgement may advance cluster-wide /events/ack. */
  shouldServerAck: false;
};

const READ_ONLY_ACK_RE = /(?:已收到并登记|已只读复核|只读复核完成|仅登记回执|已登记.*回执|read-only\s+(?:ack|verification\s+only)|ack\s+only|receipt\s+acknowledged)/i;
const ACTIONABLE_ALERT_RE = /\b(?:fail(?:ed|ure)?|error|blocked|timeout|panic|crash|oom|approve|approval|reject(?:ed)?)\b|阻塞|失败|报错|异常|需.*审批/i;

/** True when a completion summary is a pure read-only ack / receipt registration with no failure or blocker. */
export function isReadOnlyAckSummary(summary: string): boolean {
  const s = String(summary || '').trim();
  if (!s) return false;
  return READ_ONLY_ACK_RE.test(s) && !ACTIONABLE_ALERT_RE.test(s);
}

/** Why a Raft completion event is or is not worth waking the operator with. */
export function raftEventSignal(ev: RaftCompletionEvent): ReportSignal {
  const kind = String(ev && ev.kind || 'report');
  const status = String(ev && ev.status || '').toLowerCase();
  const summary = String(ev && ev.summary || '');
  if (kind === 'review_escalation') return 'failure';
  // Operator-stopped turns with an empty summary (e.g. #138073 after clicking Stop)
  // are intentional cancellations, not actionable failures to push back at the operator.
  if (status === 'stopped' && !summary.trim()) return 'status';
  if (status === 'error' || status === 'stopped' || status === 'timeout' || status === 'decision') return 'failure';
  // The event summary is the narrative preview; it can only be suppressed by
  // an explicit no-change marker, a pure read-only ack, or a recognised
  // internal-noise shape, never by the absence of a commit keyword (fail-open).
  if (isInternalNoiseMessage({ kind: 'report', body: summary })) return 'status';
  if (isReadOnlyAckSummary(summary)) return 'status';
  const sig = reportSignal(summary);
  return sig === 'status' ? 'status' : sig;
}

/**
 * Plan per-client consumption of Raft completion events without destroying
 * unacknowledged events for other tabs or devices.
 *
 * Invariants:
 * 1. Events are processed in strictly ascending `seq` order.
 * 2. Each client advances only its own `clientCursor`; background polls,
 *    visible tabs, and blocked notification permissions NEVER advance the
 *    cluster-wide Raft `event_ack_seq` (`shouldServerAck` is always `false`).
 * 3. Events that cannot be pushed as OS notifications (visible tab or blocked
 *    permission) still emit their `root_id`/`reply_to` in `unreadRootIds` so
 *    in-app indicators surface them instead of dropping them silently.
 * 4. Internal noise and explicit no-change status events are consumed silently
 *    (suppressed reason `status`), never delivered and never added to
 *    `unreadRootIds`; `review_escalation` (human decision required) always
 *    passes the gate.
 */
export function planRaftEventSync(
  events: RaftCompletionEvent[],
  opts: {
    clientCursor: number;
    present: boolean;
    alertsOn: boolean;
    permissionGranted: boolean;
    notifiedIds: Set<number>;
    now?: number;
    maxAgeMs?: number;
    readMarks?: Record<string | number, number>;
  },
): RaftEventSyncPlan {
  const sorted = (Array.isArray(events) ? events : [])
    .filter(ev => ev && Number(ev.seq) > (Number(opts.clientCursor) || 0))
    .slice()
    .sort((a, b) => Number(a.seq) - Number(b.seq));

  let nextClientCursor = Number(opts.clientCursor) || 0;
  const toNotify: RaftCompletionEvent[] = [];
  const suppressed: { ev: RaftCompletionEvent; reason: 'visible' | 'blocked' | 'duplicate' | 'status' | 'stale' | 'read' }[] = [];
  const unreadSet = new Set<number>();
  const nowMs = Number(opts.now || 0);
  const maxAgeMs = Number(opts.maxAgeMs || 0);
  const readMarks = opts.readMarks || null;

  for (const ev of sorted) {
    const seq = Number(ev.seq) || 0;
    if (seq > nextClientCursor) nextClientCursor = seq;
    const rootId = Number(ev.root_id || ev.reply_to || ev.msg_id) || 0;
    if (raftEventSignal(ev) === 'status') {
      suppressed.push({ ev, reason: 'status' });
      continue;
    }
    const isEscalation = String(ev.kind || '') === 'review_escalation';
    const evTs = Number(ev.ts || 0);
    if (!isEscalation && nowMs > 0 && maxAgeMs > 0 && evTs > 0 && (nowMs - evTs) > maxAgeMs) {
      suppressed.push({ ev, reason: 'stale' });
      continue;
    }
    if (readMarks && rootId > 0) {
      const rm = Number(readMarks[rootId] || readMarks[String(rootId)] || 0);
      if (rm >= seq) {
        suppressed.push({ ev, reason: 'read' });
        continue;
      }
    }
    if (rootId > 0) unreadSet.add(rootId);
    if (opts.notifiedIds.has(Number(ev.msg_id))) {
      suppressed.push({ ev, reason: 'duplicate' });
      continue;
    }
    if (opts.present) {
      suppressed.push({ ev, reason: 'visible' });
      continue;
    }
    if (!opts.alertsOn || !opts.permissionGranted) {
      suppressed.push({ ev, reason: 'blocked' });
      continue;
    }
    toNotify.push(ev);
  }

  return {
    nextClientCursor,
    toNotify,
    suppressed,
    unreadRootIds: [...unreadSet],
    shouldServerAck: false,
  };
}

/**
 * Compute the highest contiguous Raft event `seq` safe to commit to
 * `clientEventCursor`. If any event in the batch threw a transient delivery
 * error (`failedSeqs`), the cursor stops before the earliest failed sequence
 * so the event is retried rather than permanently lost.
 */
export function computeCommittedEventCursor(
  events: readonly RaftCompletionEvent[],
  currentCursor: number,
  failedSeqs: ReadonlySet<number>,
): number {
  let cursor = Number(currentCursor) || 0;
  const sorted = (Array.isArray(events) ? events : [])
    .filter(ev => ev && Number(ev.seq) > cursor)
    .slice()
    .sort((a, b) => Number(a.seq) - Number(b.seq));
  for (const ev of sorted) {
    const seq = Number(ev.seq) || 0;
    if (failedSeqs.has(seq)) break;
    if (seq > cursor) cursor = seq;
  }
  return cursor;
}
