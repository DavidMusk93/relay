/**
 * TypeScript mirror of `web/src/lib/auto-ui/rust/src/visual.rs` (41ebce2).
 *
 * Shared visual primitives for structured, layered, WYSIWYG rendering:
 *   - Calm low-saturation gradient ramps (`progress`, `timeseries`, `alert`)
 *   - Bounded gradient progress & sparkline cells
 *   - Semantic tone classifier (`neutral`, `info`, `positive`, `warning`, `critical`)
 *     and low-saturation accent + paper palette
 */

export type GradientKind = 'progress' | 'timeseries' | 'alert';

export interface GradientCell {
  glyph: string;
  t: number;
  filled: boolean;
}

export type Tone = 'neutral' | 'info' | 'positive' | 'warning' | 'critical';

export interface ToneColors {
  accentLight: string;
  accentDark: string;
  paperLight: string;
  paperDark: string;
}

const GRADIENT_STOPS: Record<GradientKind, ReadonlyArray<[number, [number, number, number]]>> = {
  progress: [
    [0.0, [0x7f, 0xa8, 0xc9]],
    [0.55, [0x4f, 0x94, 0xcc]],
    [1.0, [0x00, 0x71, 0xe3]],
  ],
  timeseries: [
    [0.0, [0x9a, 0x9e, 0xa6]],
    [0.5, [0x6c, 0x9f, 0xc4]],
    [1.0, [0x00, 0x71, 0xe3]],
  ],
  alert: [
    [0.0, [0xd9, 0xa0, 0x66]],
    [0.55, [0xcf, 0x7a, 0x6a]],
    [1.0, [0xc2, 0x4a, 0x4a]],
  ],
};

export const TONE_COLORS: Record<Tone, ToneColors> = {
  neutral: {
    accentLight: '#1d1d1f',
    accentDark: '#f5f5f7',
    paperLight: '#f9fafa',
    paperDark: '#28282b',
  },
  info: {
    accentLight: '#3b6ea8',
    accentDark: '#80aadc',
    paperLight: '#e8edf3',
    paperDark: '#212a36',
  },
  positive: {
    accentLight: '#177f76',
    accentDark: '#6cbeb5',
    paperLight: '#edf6f4',
    paperDark: '#20302e',
  },
  warning: {
    accentLight: '#a9651f',
    accentDark: '#d9a066',
    paperLight: '#f8f1e7',
    paperDark: '#332b22',
  },
  critical: {
    accentLight: '#b42318',
    accentDark: '#e58b84',
    paperLight: '#fbeeef',
    paperDark: '#3a2426',
  },
};

/** Clamp to [0, 1]; NaN and infinities map to 0. */
export function clampUnit(value: number): number {
  if (!Number.isFinite(value)) return 0;
  return Math.max(0, Math.min(1, value));
}

function lerpByte(a: number, b: number, t: number): number {
  return Math.max(0, Math.min(255, Math.round(a + (b - a) * t)));
}

/** Interpolate a semantic gradient stop at `t`. */
export function gradientRgb(kind: GradientKind, t: number): [number, number, number] {
  const ct = clampUnit(t);
  const stops = GRADIENT_STOPS[kind];
  for (let i = 0; i < stops.length - 1; i++) {
    const [t0, c0] = stops[i];
    const [t1, c1] = stops[i + 1];
    if (ct <= t1) {
      const span = Math.max(t1 - t0, 1e-6);
      const local = Math.max(0, Math.min(1, (ct - t0) / span));
      return [
        lerpByte(c0[0], c1[0], local),
        lerpByte(c0[1], c1[1], local),
        lerpByte(c0[2], c1[2], local),
      ];
    }
  }
  const last = stops[stops.length - 1];
  return last ? [last[1][0], last[1][1], last[1][2]] : [0, 0, 0];
}

/** Interpolate a semantic gradient stop as `#rrggbb`. */
export function gradientHex(kind: GradientKind, t: number): string {
  const [r, g, b] = gradientRgb(kind, t);
  const hx = (n: number) => n.toString(16).padStart(2, '0');
  return `#${hx(r)}${hx(g)}${hx(b)}`;
}

/** Interpolate a semantic gradient stop as `rgba(r,g,b,a.aaa)`. */
export function gradientRgba(kind: GradientKind, t: number, alpha: number): string {
  const [r, g, b] = gradientRgb(kind, t);
  return `rgba(${r},${g},${b},${clampUnit(alpha).toFixed(3)})`;
}

/** Fixed-width gradient progress bar cells. */
export function progressCells(ratio: number, width: number): GradientCell[] {
  const w = Math.max(1, Math.min(64, Math.floor(width) || 1));
  const r = clampUnit(ratio);
  const filled = Math.min(w, Math.round(r * w));
  const out: GradientCell[] = [];
  for (let i = 0; i < w; i++) {
    const t = w <= 1 ? r : i / (w - 1);
    out.push({ glyph: i < filled ? '█' : '░', t, filled: i < filled });
  }
  return out;
}

const SPARK_GLYPHS = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/** Resample arbitrary numeric values into fixed-width sparkline cells. */
export function sparklineCells(values: readonly number[], width: number): GradientCell[] {
  const finite = values.filter(v => Number.isFinite(v));
  if (!finite.length) return [];
  const w = Math.max(1, Math.min(64, Math.floor(width) || 1));
  let min = Infinity;
  let max = -Infinity;
  for (const v of finite) {
    if (v < min) min = v;
    if (v > max) max = v;
  }
  const range = max - min;
  const out: GradientCell[] = [];
  for (let i = 0; i < w; i++) {
    const start = Math.floor((i * finite.length) / w);
    const end = Math.min(finite.length, Math.max(start + 1, Math.floor(((i + 1) * finite.length) / w)));
    let sum = 0;
    let cnt = 0;
    for (let j = start; j < end; j++) { sum += finite[j]; cnt++; }
    const val = cnt > 0 ? sum / cnt : finite[finite.length - 1];
    const level = Math.abs(range) <= 1e-12 ? 0.5 : clampUnit((val - min) / range);
    const gi = Math.min(SPARK_GLYPHS.length - 1, Math.round(level * (SPARK_GLYPHS.length - 1)));
    const t = w <= 1 ? 0.5 : i / (w - 1);
    out.push({ glyph: SPARK_GLYPHS[gi], t, filled: true });
  }
  return out;
}

/** Compact sparkline string without color metadata. */
export function sparkline(values: readonly number[], width: number): string {
  return sparklineCells(values, width).map(c => c.glyph).join('');
}

const CRITICAL_TERMS = [
  '严重', '致命', '故障', '失败', '报错', '崩溃', '阻塞', '中断',
  '不可用', '丢失', '数据丢失', '坏账',
  'critical', 'fatal', 'failure', 'failed', 'blocked', 'blockage',
  'corrupt', 'outage', 'incident', 'broken', 'panic', 'crash', 'loss',
];

const WARNING_TERMS = [
  '警告', '注意', '待处理', '隐患', '退化', '缓慢', '偏高', '待确认',
  '未完成', '错误', '异常', '风险', '告警', '降级', '回滚', '溢出', '超时',
  'pending', 'warning', 'warn', 'degraded', 'risk', 'slow', 'elevated',
  'todo', 'flaky', 'canary', 'partial', 'error', 'timeout', 'overflow',
];

const POSITIVE_TERMS = [
  '收益', '提升', '改善', '成功', '恢复', '通过', '解决', '正常',
  '优化', '降低', '下降', '减少', '已修复', '变快',
  'gain', 'benefit', 'improved', 'improve', 'success', 'succeeded',
  'completed', 'passed', 'recovered', 'resolved', 'healthy', 'faster',
  'reduced', 'saved', 'win', 'wins',
];

const INFO_TERMS = [
  '方案', '背景', '说明', '详情', '指标', '计划', '变更', '进展', '摘要', '配置',
  'info', 'summary', 'details', 'context', 'plan', 'config', 'note',
];

const NEGATIONS = [
  '无异常', '无错误', '无失败', '无风险', '无告警',
  '没有错误', '没有异常', '没有失败', '未失败', '未报错',
  'no error', 'no errors', 'no failure', 'no failures',
  '0 errors', '0 failures', 'not failed', 'zero errors',
];

function hasAnyTerm(text: string, terms: readonly string[]): boolean {
  for (const term of terms) {
    if (text.includes(term)) return true;
  }
  return false;
}

/**
 * Classify text into a semantic tone (`critical > positive > warning > info > neutral`),
 * stripping explicit negations ("no errors", "无异常") first.
 */
export function classifyTone(text: string): Tone {
  let lowered = String(text || '').toLowerCase();
  for (const neg of NEGATIONS) {
    if (lowered.includes(neg)) lowered = lowered.split(neg).join(' ');
  }
  if (hasAnyTerm(lowered, CRITICAL_TERMS)) return 'critical';
  if (hasAnyTerm(lowered, POSITIVE_TERMS)) return 'positive';
  if (hasAnyTerm(lowered, WARNING_TERMS)) return 'warning';
  if (hasAnyTerm(lowered, INFO_TERMS)) return 'info';
  return 'neutral';
}

/**
 * Parse a compact inline numeric series from a KV value (e.g. `12, 18, 24, 15, 9`
 * or `48.4 -> 53.2 -> 56.5`). Returns null unless 3..24 finite numbers are found
 * with no non-numeric prose mixed in.
 */
export function parseInlineSeries(raw: string): number[] | null {
  const s = String(raw || '').trim().replace(/^\[|\]$/g, '').trim();
  if (!s || s.length > 160) return null;
  const parts = s.split(/\s*(?:,|->|→|\/)\s*/).filter(Boolean);
  if (parts.length < 3 || parts.length > 24) return null;
  const nums: number[] = [];
  for (const p of parts) {
    const m = p.match(/^(-?\d+(?:\.\d+)?)(?:\s*(?:%|ms|s|kb|mb|gb|gib|cores?|qps|rps))?$/i);
    if (!m) return null;
    const v = Number(m[1]);
    if (!Number.isFinite(v)) return null;
    nums.push(v);
  }
  return nums;
}
