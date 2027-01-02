//! Preamble assembly, progressive rule scoping, context compilation, and
//! revision seeding for `relay-loop`.

use std::fs;

use crate::{Config, sha256};

/// Stable, cache-pinned core charter (~860 bytes) shared across all task kinds.
/// Keeping this prefix invariant maximizes provider prompt-cache hit rates.
pub(crate) const COMPACT_CORE_PREAMBLE: &str = "\
Core rules: \
(1) Owner-first autonomous execution: no one will answer routine questions mid-run (use `relay-approve` only for destructive deletes or external messages) — own your task end-to-end (self-review diff, run all required lint/build/test/tla-ts/e2e/deploy+verify gates, fix every defect yourself, and summarize concisely). NEVER rely on an external review bounce or yield cycle. \
(2) Ground in task facts & avoid duplicate work: prefer the task's and repository's own facts (dates, versions, paths, data, receipts) over assumptions; before proposing or coding fixes, check `nmem` -> `relay-history` -> git log / open MRs so you never duplicate in-flight or recently pushed undeployed teammate fixes. Search order: nmem -> relay-history -> codebase-memory-mcp -> rg/grep. \
(3) Prefer applets (code-lint, md-lint, mr-lint, nmem-lint, mr-deliver) and `tla-ts` (`tla <spec.ts>`) for state machines; spill outputs >10 KB to `.tmp/`; launch background servers with `nohup CMD > .tmp/NAME.log 2>&1 &`. \
(4) Wait policy: finish in-turn with bounded condition waits so KV cache stays hot; avoid `relay-wait` / slot yields except for genuine long external wall-clock waits (>10m) with `interval>=60` and a self-contained `checkpoint:`; never chain yield-resume loops. \
(5) 9 Working principles: First principles, Feynman, Occam's razor, Pyramid, Pareto (act locally; ask before destructive delete/external message), Minimal viable step, Cross-validation, Ablation, Compounding.";

const EXECUTOR_ADDENDUM: &str = "\
Execution rules: you are the single accountable owner end-to-end (code + self-review + tests + MR/deploy in isolated worktree); \
do not wait for review bounces or yield mid-task; track external/remote acceptance in `relay-contract`; \
emit `relay-approve` only for prod mutations, operator halts, or external access grants; \
bind human-only gates with `relay-blocker`; report Relay framework bugs via `relay-feedback`.";

const REVIEWER_ADDENDUM: &str = "\
Review rules: read-only verdict in one round from the provided diff and deterministic receipts; \
never emit `relay-dispatch`; conclude with explicit `VERDICT: PASS` or `VERDICT: FAIL` plus concrete blockers.";

const REVIEWER_TASK_ADDENDUM: &str = "\
Reviewer task rules: audit requirements and reports read-only (do not edit product code directly); \
emit a `relay-contract` checklist and fan out `relay-dispatch` blocks to the owning idle specialists for every uncovered finding.";

const EXPLORE_ADDENDUM: &str = "\
Explore rules: stay strictly within the branch micro-budget; test one clear hypothesis (prototype or `tla-ts` model); \
for performance analysis, collect profile evidence first (do not write code prematurely), deduplicate against in-flight/recent teammate fixes via `relay-history`/`nmem`/git log, and output an enumerated table sorted by profile-grounded expected speedup with explicit trade-offs so the operator can select items (e.g. `fix 2, 3`); \
report measurable metrics, trade-offs, and verification receipts so the oracle can compare branches.";

/// Compact Brendan Gregg style Performance Prompts playbook appended AFTER the
/// cache-pinned preamble only when a task involves CPU/memory/latency/jitter/bench
/// optimization (zero overhead for non-perf tasks; never perturbs KV cache prefix).
pub(crate) const PERF_PROMPT_ADDENDUM: &str = "\
Performance-Prompt protocol (`skill:performance-prompts` + `skill:rl-feedback-delivery` + `skill:auto-bench`): \
(0) Profile first (flamegraph / perf / eBPF / USE metrics / `auto-bench` baseline) BEFORE editing product code. \
(1) Deduplicate against in-flight or undeployed teammate fixes (`relay-history`, `nmem`, `git log`, open MRs). \
(2) Output an enumerated candidate table sorted by profile-grounded expected speedup with explicit trade-offs/risks; iterate on a dedicated experiment branch (one hypothesis per A/B `auto-bench` run) and open a single complete MR only after terminal SOTA convergence. \
(3) Plausible prose without exact root-cause hotspot attribution and reproducible A/B numbers is invalid.";

/// Detect performance/profiling/benchmark tasks so `PERF_PROMPT_ADDENDUM` is
/// injected automatically without bloating routine non-performance prompts.
pub(crate) fn is_perf_prompt_task(prompt: &str) -> bool {
    let low = prompt.to_ascii_lowercase();
    const ASCII_SIGNALS: &[&str] = &[
        "flamegraph",
        "performance-prompts",
        "performance prompts",
        "auto-bench",
        "auto_bench",
        "pareto",
        "jitter",
        "hotspot",
        "speedup",
        "p99",
        "p95",
        "ebpf",
        "cpu/mem",
        "cpu & mem",
        "rss",
        "throughput",
        "latency",
        "benchmark",
        "profiling",
        "perf stat",
        "perf record",
        "selection-cache",
        "selection_cache",
        "sota",
    ];
    if ASCII_SIGNALS.iter().any(|kw| low.contains(kw)) {
        return true;
    }
    const ZH_SIGNALS: &[&str] = &[
        "性能优化",
        "性能分析",
        "火焰图",
        "内存抖动",
        "抖动",
        "热点",
        "基准测试",
        "吞吐",
        "延迟优化",
    ];
    ZH_SIGNALS.iter().any(|kw| prompt.contains(kw))
}

/// Decorate a task prompt with `PERF_PROMPT_ADDENDUM` when it targets
/// performance optimization, keeping the cache-pinned preamble invariant.
pub(crate) fn decorate_task_prompt(prompt: &str) -> String {
    if is_perf_prompt_task(prompt) && !prompt.contains("Performance-Prompt protocol") {
        format!("{}\n\n{}", PERF_PROMPT_ADDENDUM, prompt)
    } else {
        prompt.to_string()
    }
}

/// Build a progressive preamble: stable cache-pinned core + kind/role-scoped addendum.
pub(crate) fn progressive_preamble(cfg: &Config, task_kind: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let custom = cfg.preamble.trim();
    if !custom.is_empty() {
        parts.push(custom);
    }
    parts.push(COMPACT_CORE_PREAMBLE);
    let kind_low = task_kind.trim().to_ascii_lowercase();
    let role_low = cfg.role.trim().to_ascii_lowercase();
    if kind_low == "review" {
        parts.push(REVIEWER_ADDENDUM);
    } else if role_low == "reviewer" {
        parts.push(REVIEWER_TASK_ADDENDUM);
    } else if kind_low == "explore" {
        parts.push(EXPLORE_ADDENDUM);
    } else {
        parts.push(EXECUTOR_ADDENDUM);
    }
    parts.join("\n")
}

pub(crate) fn full_preamble(cfg: &Config) -> String {
    let mut out = if cfg.preamble_profile == "compact" {
        progressive_preamble(cfg, "task")
    } else {
        let p = cfg.preamble.trim();
        let h = cfg.nmem_hint.trim();
        match (p.is_empty(), h.is_empty()) {
            (true, true) => String::new(),
            (false, true) => p.to_string(),
            (true, false) => h.to_string(),
            (false, false) => format!("{}\n{}", p, h),
        }
    };
    if cfg.obelisk {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&crate::obelisk::session_hint(cfg));
    }
    out
}

pub(crate) fn build_agy_prompt(cfg: &Config, prompt: &str) -> String {
    let pre = full_preamble(cfg);
    let body = decorate_task_prompt(prompt);
    if pre.is_empty() { body } else { format!("{}\n\n{}", pre, body) }
}

/// Deterministic context compiler: packs high-signal headers (`diff_hash`,
/// deterministic receipts) first and budgets remaining bytes for narrative body.
pub(crate) fn compile_context_packet(
    title: &str,
    diff_hash: Option<&str>,
    receipts: &[String],
    body: &str,
    max_bytes: usize,
) -> String {
    let mut header = String::new();
    if !title.trim().is_empty() {
        header.push_str(title.trim());
        header.push('\n');
    }
    if let Some(h) = diff_hash.filter(|s| !s.trim().is_empty()) {
        header.push_str("diff_hash=");
        header.push_str(h.trim());
        header.push('\n');
    }
    if !receipts.is_empty() {
        header.push_str("receipts:\n");
        for r in receipts {
            let line = r.trim();
            if !line.is_empty() {
                header.push_str("- ");
                header.push_str(line);
                header.push('\n');
            }
        }
    }
    let body_trimmed = body.trim();
    if body_trimmed.is_empty() {
        return header.trim_end().to_string();
    }
    if max_bytes == 0 || header.len() + 1 + body_trimmed.len() <= max_bytes {
        if header.is_empty() {
            return body_trimmed.to_string();
        }
        return format!("{}\n{}", header.trim_end(), body_trimmed);
    }
    let marker = "\n...[context trimmed to budget]";
    let avail = max_bytes.saturating_sub(header.len() + 1 + marker.len());
    if avail == 0 {
        return header.trim_end().to_string();
    }
    let mut end = avail.min(body_trimmed.len());
    while end > 0 && !body_trimmed.is_char_boundary(end) {
        end -= 1;
    }
    if header.is_empty() {
        format!("{}{}", &body_trimmed[..end], marker)
    } else {
        format!("{}\n{}{}", header.trim_end(), &body_trimmed[..end], marker)
    }
}

/// Marker proving which team-preamble *revision* already entered this
/// session's context: the file holds the sha256 of the injected text.
pub(crate) fn seed_path(cfg: &Config, key: &str) -> String {
    format!("{}/{}.{}.seeded", cfg.session_dir, cfg.name, key)
}

/// Fingerprint of everything Relay injects as team context: the harness
/// `preamble`, any `preamble_file` body folded into it, and the `nmem_hint`.
pub(crate) fn preamble_hash(cfg: &Config) -> String {
    sha256::hex(full_preamble(cfg).as_bytes())
}

/// The revision recorded by a seed marker, or `None` when the marker is absent
/// or carries a legacy `1\n` flag that says nothing about the rule content.
pub(crate) fn seeded_revision(cfg: &Config, key: &str) -> Option<String> {
    let raw = fs::read_to_string(seed_path(cfg, key)).ok()?;
    let marker = raw.trim();
    if marker.is_empty() || marker == "1" || marker == "0" { return None; }
    Some(marker.to_string())
}

/// Preambles are injected on the first turn of a session and again whenever the
/// rule text changes, so an already seeded session never keeps running on stale
/// rules. `every` re-injects on each turn, `never` suppresses injection.
pub(crate) fn preamble_due(cfg: &Config, key: &str) -> bool {
    let pre = full_preamble(cfg);
    if pre.trim().is_empty() { return false; }
    match cfg.preamble_mode.as_str() {
        "never" => false,
        "every" => true,
        _ => match seeded_revision(cfg, key) {
            Some(marker) => marker != preamble_hash(cfg),
            None => true,
        },
    }
}

/// Short form of a preamble digest for logs and reports.
pub(crate) fn short_revision(revision: &str) -> String {
    revision.chars().take(12).collect()
}

pub(crate) fn mark_seeded(cfg: &Config, key: &str, revision: &str) {
    let _ = fs::create_dir_all(&cfg.session_dir);
    let _ = fs::write(seed_path(cfg, key), format!("{}\n", revision));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_profile_cuts_default_preamble_by_over_60_percent() {
        let full_cfg = Config::default();
        let mut compact_cfg = Config::default();
        compact_cfg.preamble_profile = "compact".into();

        let full_len = full_preamble(&full_cfg).len();
        let compact = full_preamble(&compact_cfg);
        assert!(
            compact.len() * 100 <= full_len * 40,
            "expected >=60% reduction: full={} compact={}",
            full_len,
            compact.len()
        );
        assert!(compact.contains("nmem"));
        assert!(compact.contains("tla-ts"));
        assert!(compact.contains("mr-deliver"));
        assert!(compact.contains("nmem-lint"));
    }

    #[test]
    fn obelisk_hint_is_opt_in_and_included_in_preamble_hash() {
        let mut cfg = Config::default();
        cfg.preamble = "Rule".into();
        assert!(!full_preamble(&cfg).contains("Obelisk session evidence"));
        let before = preamble_hash(&cfg);
        cfg.obelisk = true;
        let text = full_preamble(&cfg);
        assert!(text.contains("Obelisk session evidence"), "{text}");
        assert!(text.contains("--local --search"), "{text}");
        assert_ne!(before, preamble_hash(&cfg));
    }

    #[test]
    fn progressive_preamble_scopes_addenda_by_kind_and_role() {
        let cfg = Config::default();
        let rev = progressive_preamble(&cfg, "review");
        assert!(rev.contains("VERDICT: PASS"));
        assert!(!rev.contains("relay-contract"));

        let exp = progressive_preamble(&cfg, "explore");
        assert!(exp.contains("micro-budget"));
        assert!(!exp.contains("VERDICT: PASS"));

        let task = progressive_preamble(&cfg, "task");
        assert!(task.contains("relay-contract"));
        assert!(!task.contains("micro-budget"));
    }

    #[test]
    fn context_compiler_preserves_diff_hash_and_receipts_under_tight_budget() {
        let receipts = vec![
            "tla-ts: 494 distinct states, 0 errors".to_string(),
            "cargo test: 205 passed".to_string(),
        ];
        let big_body = "x".repeat(4000);
        let out = compile_context_packet(
            "Task #42",
            Some("abc123def456"),
            &receipts,
            &big_body,
            300,
        );
        assert!(out.len() <= 300, "len={}", out.len());
        assert!(out.contains("diff_hash=abc123def456"));
        assert!(out.contains("tla-ts: 494 distinct states, 0 errors"));
        assert!(out.contains("...[context trimmed to budget]"));
    }

    #[test]
    fn perf_prompt_detector_scopes_playbook_to_perf_tasks_without_perturbing_preamble() {
        let cfg = Config::default();
        let routine = "Fix a typo in README.md and run md-lint check";
        assert!(!is_perf_prompt_task(routine));
        assert_eq!(decorate_task_prompt(routine), routine);

        let perf_en = "Investigate CDN CPU/Mem jitter and run auto-bench Pareto SOTA on dedicated branch";
        assert!(is_perf_prompt_task(perf_en));
        let dec_en = decorate_task_prompt(perf_en);
        assert!(dec_en.starts_with(PERF_PROMPT_ADDENDUM));
        assert!(dec_en.ends_with(perf_en));
        // Idempotent: calling twice does not double-inject.
        assert_eq!(decorate_task_prompt(&dec_en), dec_en);

        let perf_zh = "分析热点火焰图，优化延迟并做内存抖动基准测试";
        assert!(is_perf_prompt_task(perf_zh));

        // Cache-pinned preamble prefix stays byte-identical before the perf addendum.
        let full = build_agy_prompt(&cfg, perf_en);
        let pre = full_preamble(&cfg);
        assert!(full.starts_with(&pre));
        assert!(full.contains(PERF_PROMPT_ADDENDUM));
    }
}
