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
