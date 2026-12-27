// Lightweight, zero-overhead frontend UX interaction telemetry.
// Persists aggregated counts and a bounded ring buffer of timestamped events
// in localStorage so interaction patterns (desktop vs mobile, navigation hops,
// lazy-load depth, doc/diff/DAG usage) can be analyzed to guide UX iteration.

export interface UxEvent {
  ev: string;
  ts: number;
  vp: 'mobile' | 'desktop';
  meta?: Record<string, string | number | boolean>;
}

export interface UxSnapshot {
  counts: Record<string, number>;
  byVp: { mobile: Record<string, number>; desktop: Record<string, number> };
  recent: UxEvent[];
  updatedAt: number;
}

const STORAGE_KEY = 'relay_ux_telemetry_v1';
const MAX_RECENT = 400;

export class UxTelemetry {
  private snap: UxSnapshot;
  private saveTimer: any = null;

  constructor(initial?: Partial<UxSnapshot> | null) {
    this.snap = {
      counts: { ...(initial?.counts || {}) },
      byVp: {
        mobile: { ...(initial?.byVp?.mobile || {}) },
        desktop: { ...(initial?.byVp?.desktop || {}) },
      },
      recent: Array.isArray(initial?.recent) ? initial!.recent.slice(-MAX_RECENT) : [],
      updatedAt: Number(initial?.updatedAt || Date.now()),
    };
  }

  static load(): UxTelemetry {
    try {
      if (typeof localStorage === 'undefined') return new UxTelemetry();
      const raw = localStorage.getItem(STORAGE_KEY);
      if (!raw) return new UxTelemetry();
      return new UxTelemetry(JSON.parse(raw));
    } catch {
      return new UxTelemetry();
    }
  }

  private viewport(): 'mobile' | 'desktop' {
    try {
      if (typeof window !== 'undefined' && window.innerWidth <= 860) return 'mobile';
    } catch {}
    return 'desktop';
  }

  track(ev: string, meta?: Record<string, string | number | boolean>, vpOverride?: 'mobile' | 'desktop') {
    if (!ev) return;
    const vp = vpOverride || this.viewport();
    this.snap.counts[ev] = (this.snap.counts[ev] || 0) + 1;
    this.snap.byVp[vp][ev] = (this.snap.byVp[vp][ev] || 0) + 1;
    this.snap.recent.push({ ev, ts: Date.now(), vp, ...(meta ? { meta } : {}) });
    if (this.snap.recent.length > MAX_RECENT) {
      this.snap.recent.splice(0, this.snap.recent.length - MAX_RECENT);
    }
    this.snap.updatedAt = Date.now();
    this.scheduleSave();
  }

  private scheduleSave() {
    if (typeof localStorage === 'undefined' || this.saveTimer) return;
    this.saveTimer = setTimeout(() => {
      this.saveTimer = null;
      this.flush();
    }, 800);
  }

  flush() {
    if (this.saveTimer) { clearTimeout(this.saveTimer); this.saveTimer = null; }
    try {
      if (typeof localStorage !== 'undefined') {
        localStorage.setItem(STORAGE_KEY, JSON.stringify(this.snap));
      }
    } catch {}
  }

  summary() {
    const top = Object.entries(this.snap.counts)
      .sort((a, b) => b[1] - a[1])
      .map(([ev, count]) => ({
        ev,
        count,
        desktop: this.snap.byVp.desktop[ev] || 0,
        mobile: this.snap.byVp.mobile[ev] || 0,
      }));
    return {
      totalEvents: Object.values(this.snap.counts).reduce((a, b) => a + b, 0),
      top,
      recentCount: this.snap.recent.length,
      recent: this.snap.recent.slice(-50),
      updatedAt: this.snap.updatedAt,
    };
  }
}

export interface AutoUiRetrainCandidate {
  k: 'b' | 'l';
  pred: string;
  conf: number;
  margin: number;
  reason: 'low_conf' | 'low_margin' | 'validator_reject';
  /** Base64-encoded 113-byte quantized feature vector (zero raw text; directly compatible with real-features.jsonl.gz). */
  x: string;
  ts: number;
}

export interface AutoUiMetricsSnapshot {
  blockTotal: number;
  langTotal: number;
  blockByLabel: Record<string, number>;
  langByLabel: Record<string, number>;
  confBands: { high: number; mid: number; low: number };
  lowMarginCount: number;
  rejectedByLabel: Record<string, number>;
  overrides: Record<string, number>;
  candidates: AutoUiRetrainCandidate[];
  updatedAt: number;
}

const AUTO_UI_STORAGE_KEY = 'relay_auto_ui_metrics_v1';
const MAX_RETRAIN_CANDIDATES = 200;

function encodeFeatureBytes(vec: readonly number[]): string {
  let bin = '';
  for (let i = 0; i < vec.length; i++) {
    bin += String.fromCharCode(Math.max(0, Math.min(255, Math.round(Number(vec[i]) || 0))));
  }
  return typeof btoa === 'function' ? btoa(bin) : '';
}

/**
 * Privacy-safe online model telemetry for Auto-UI.
 * Tracks class distributions, confidence/margin calibration drift, validator
 * rejection rates, user override signals, and anonymized quantized feature
 * vectors for offline retraining without ever persisting raw message text.
 */
export class AutoUiMetrics {
  private snap: AutoUiMetricsSnapshot;
  private saveTimer: any = null;

  constructor(initial?: Partial<AutoUiMetricsSnapshot> | null) {
    this.snap = {
      blockTotal: Number(initial?.blockTotal || 0),
      langTotal: Number(initial?.langTotal || 0),
      blockByLabel: { ...(initial?.blockByLabel || {}) },
      langByLabel: { ...(initial?.langByLabel || {}) },
      confBands: {
        high: Number(initial?.confBands?.high || 0),
        mid: Number(initial?.confBands?.mid || 0),
        low: Number(initial?.confBands?.low || 0),
      },
      lowMarginCount: Number(initial?.lowMarginCount || 0),
      rejectedByLabel: { ...(initial?.rejectedByLabel || {}) },
      overrides: { ...(initial?.overrides || {}) },
      candidates: Array.isArray(initial?.candidates) ? initial!.candidates.slice(-MAX_RETRAIN_CANDIDATES) : [],
      updatedAt: Number(initial?.updatedAt || Date.now()),
    };
  }

  static load(): AutoUiMetrics {
    try {
      if (typeof localStorage === 'undefined') return new AutoUiMetrics();
      const raw = localStorage.getItem(AUTO_UI_STORAGE_KEY);
      if (!raw) return new AutoUiMetrics();
      return new AutoUiMetrics(JSON.parse(raw));
    } catch {
      return new AutoUiMetrics();
    }
  }

  private pushCandidate(c: AutoUiRetrainCandidate) {
    if (!c.x) return;
    // Deduplicate identical recent feature vectors to keep the buffer diverse.
    if (this.snap.candidates.some((e) => e.k === c.k && e.x === c.x && e.reason === c.reason)) return;
    this.snap.candidates.push(c);
    if (this.snap.candidates.length > MAX_RETRAIN_CANDIDATES) {
      this.snap.candidates.splice(0, this.snap.candidates.length - MAX_RETRAIN_CANDIDATES);
    }
  }

  recordBlock(pred: { label: string; confidence: number; margin?: number; features?: number[] }, rejected = false) {
    const label = String(pred?.label || 'prose');
    const conf = Number(pred?.confidence || 0);
    const margin = Number(pred?.margin ?? 1);
    this.snap.blockTotal += 1;
    this.snap.blockByLabel[label] = (this.snap.blockByLabel[label] || 0) + 1;
    if (conf >= 0.85) this.snap.confBands.high += 1;
    else if (conf >= 0.6) this.snap.confBands.mid += 1;
    else this.snap.confBands.low += 1;
    if (margin < 0.2) this.snap.lowMarginCount += 1;
    if (rejected) {
      this.snap.rejectedByLabel[label] = (this.snap.rejectedByLabel[label] || 0) + 1;
    }
    if (pred?.features?.length && (rejected || conf < 0.72 || margin < 0.2)) {
      const reason = rejected ? 'validator_reject' : conf < 0.72 ? 'low_conf' : 'low_margin';
      this.pushCandidate({
        k: 'b', pred: label, conf, margin, reason,
        x: encodeFeatureBytes(pred.features), ts: Date.now(),
      });
    }
    this.snap.updatedAt = Date.now();
    this.scheduleSave();
  }

  recordLang(pred: { lang: string; confidence: number; margin?: number; features?: number[] }) {
    const lang = String(pred?.lang || 'text');
    const conf = Number(pred?.confidence || 0);
    const margin = Number(pred?.margin ?? 1);
    this.snap.langTotal += 1;
    this.snap.langByLabel[lang] = (this.snap.langByLabel[lang] || 0) + 1;
    if (pred?.features?.length && (conf < 0.7 || margin < 0.2)) {
      this.pushCandidate({
        k: 'l', pred: lang, conf, margin, reason: conf < 0.7 ? 'low_conf' : 'low_margin',
        x: encodeFeatureBytes(pred.features), ts: Date.now(),
      });
    }
    this.snap.updatedAt = Date.now();
    this.scheduleSave();
  }

  recordOverride(kind: string) {
    if (!kind) return;
    this.snap.overrides[kind] = (this.snap.overrides[kind] || 0) + 1;
    this.snap.updatedAt = Date.now();
    this.scheduleSave();
  }

  private scheduleSave() {
    if (typeof localStorage === 'undefined' || this.saveTimer) return;
    this.saveTimer = setTimeout(() => {
      this.saveTimer = null;
      this.flush();
    }, 1000);
  }

  flush() {
    if (this.saveTimer) { clearTimeout(this.saveTimer); this.saveTimer = null; }
    try {
      if (typeof localStorage !== 'undefined') {
        localStorage.setItem(AUTO_UI_STORAGE_KEY, JSON.stringify(this.snap));
      }
    } catch {}
  }

  summary() {
    const rejectedTotal = Object.values(this.snap.rejectedByLabel).reduce((a, b) => a + b, 0);
    return {
      blockTotal: this.snap.blockTotal,
      langTotal: this.snap.langTotal,
      blockByLabel: { ...this.snap.blockByLabel },
      langByLabel: { ...this.snap.langByLabel },
      confBands: { ...this.snap.confBands },
      lowMarginRate: this.snap.blockTotal ? Math.round((this.snap.lowMarginCount / this.snap.blockTotal) * 10000) / 10000 : 0,
      validatorRejectRate: this.snap.blockTotal ? Math.round((rejectedTotal / this.snap.blockTotal) * 10000) / 10000 : 0,
      rejectedByLabel: { ...this.snap.rejectedByLabel },
      overrides: { ...this.snap.overrides },
      retrainCandidateCount: this.snap.candidates.length,
      updatedAt: this.snap.updatedAt,
    };
  }

  /** Export anonymized retraining candidates as JSONL (compatible with web/auto-ui/train.mjs). */
  exportJsonl(): string {
    return this.snap.candidates.map((c) => JSON.stringify(c)).join('\n');
  }
}
