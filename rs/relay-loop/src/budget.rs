//! Hierarchical session, task, and thread token budget tracking for `relay-loop`.
//!
//! Safety invariants are verified by:
//! - `web/spec/session_budget.ts` (per-session rotation & compaction fallback)
//! - `web/spec/budget_tree.ts` (thread/task ceilings & wrap-up dispatch gate)

use std::fs;

use crate::{Config, clear_session_id, prompt::seed_path, runner::{cache_hit_pct, human_tokens}};

/// Wrap-up threshold as a percentage of `thread_token_cap` (matches `web/spec/budget_tree.ts`).
pub(crate) const THREAD_WRAP_UP_PCT: u64 = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BudgetState {
    Allow,
    WrapUp,
    Exhausted,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ThreadUsage {
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    pub turns: u64,
    pub cost_microusd: u64,
}

/// `turns_last tokens_last` for this thread's bound session.
pub(crate) fn budget_path(cfg: &Config, key: &str) -> String {
    format!("{}/{}.{}.budget", cfg.session_dir, cfg.name, key)
}

pub(crate) fn read_budget(cfg: &Config, key: &str) -> (u64, u64) {
    let Ok(raw) = fs::read_to_string(budget_path(cfg, key)) else { return (0, 0) };
    let mut it = raw.split_whitespace().filter_map(|v| v.parse::<u64>().ok());
    (it.next().unwrap_or(0), it.next().unwrap_or(0))
}

pub(crate) fn write_budget(cfg: &Config, key: &str, turns: u64, last_tokens: u64) {
    let _ = fs::create_dir_all(&cfg.session_dir);
    let _ = fs::write(budget_path(cfg, key), format!("{} {}\n", turns, last_tokens));
}

pub(crate) fn rotation_due(turns: u64, last_tokens: u64, max_turns: u64, max_tokens: u64) -> bool {
    (max_turns > 0 && turns >= max_turns) || (max_tokens > 0 && last_tokens >= max_tokens)
}

pub(crate) fn rotate_session(cfg: &Config, key: &str) {
    clear_session_id(cfg, key);
    let _ = fs::remove_file(seed_path(cfg, key));
    let _ = fs::remove_file(budget_path(cfg, key));
}

/// Cumulative thread-level usage file shared across turns for the same thread key.
pub(crate) fn thread_budget_path(cfg: &Config, key: &str) -> String {
    format!("{}/{}.{}.thread_budget", cfg.session_dir, cfg.name, key)
}

pub(crate) fn read_thread_usage(cfg: &Config, key: &str) -> ThreadUsage {
    let Ok(raw) = fs::read_to_string(thread_budget_path(cfg, key)) else {
        return ThreadUsage::default();
    };
    let mut it = raw.split_whitespace().filter_map(|v| v.parse::<u64>().ok());
    ThreadUsage {
        input_tokens: it.next().unwrap_or(0),
        cached_tokens: it.next().unwrap_or(0),
        output_tokens: it.next().unwrap_or(0),
        turns: it.next().unwrap_or(0),
        cost_microusd: it.next().unwrap_or(0),
    }
}

pub(crate) fn record_thread_usage(
    cfg: &Config,
    key: &str,
    input_tokens: u64,
    cached_tokens: u64,
    output_tokens: u64,
    cost_usd: f64,
) -> ThreadUsage {
    let mut u = read_thread_usage(cfg, key);
    u.input_tokens = u.input_tokens.saturating_add(input_tokens);
    u.cached_tokens = u.cached_tokens.saturating_add(cached_tokens.min(input_tokens));
    u.output_tokens = u.output_tokens.saturating_add(output_tokens);
    u.turns = u.turns.saturating_add(1);
    let add_micro = if cost_usd > 0.0 { (cost_usd * 1_000_000.0).round() as u64 } else { 0 };
    u.cost_microusd = u.cost_microusd.saturating_add(add_micro);
    if !cfg.session_dir.is_empty() {
        let _ = fs::create_dir_all(&cfg.session_dir);
        let _ = fs::write(
            thread_budget_path(cfg, key),
            format!(
                "{} {} {} {} {}\n",
                u.input_tokens, u.cached_tokens, u.output_tokens, u.turns, u.cost_microusd
            ),
        );
    }
    u
}

/// Evaluate hierarchical thread/task token budget (mirrors `web/spec/budget_tree.ts`).
pub(crate) fn evaluate_budget(
    thread_spent: u64,
    task_spent: u64,
    thread_cap: u64,
    task_cap: u64,
) -> BudgetState {
    if thread_cap > 0 && thread_spent >= thread_cap {
        return BudgetState::Exhausted;
    }
    let warn_threshold = if thread_cap > 0 {
        (thread_cap.saturating_mul(THREAD_WRAP_UP_PCT) + 99) / 100
    } else {
        0
    };
    if (warn_threshold > 0 && thread_spent >= warn_threshold)
        || (task_cap > 0 && task_spent >= task_cap)
    {
        return BudgetState::WrapUp;
    }
    BudgetState::Allow
}

/// Dispatch is permitted only when the thread budget is strictly below the wrap-up threshold.
pub(crate) fn can_dispatch(thread_spent: u64, thread_cap: u64) -> bool {
    evaluate_budget(thread_spent, 0, thread_cap, 0) == BudgetState::Allow
}

/// Compact one-line telemetry note for reports (tokens, cache hit %, cap progress).
pub(crate) fn usage_telemetry_note(u: &ThreadUsage, thread_cap: u64) -> Option<String> {
    if u.input_tokens == 0 && u.output_tokens == 0 {
        return None;
    }
    let pct = cache_hit_pct(u.input_tokens, u.cached_tokens);
    let mut s = format!(
        "tokens: thread_in={} cache={}% out={} turns={}",
        human_tokens(u.input_tokens),
        pct,
        human_tokens(u.output_tokens),
        u.turns,
    );
    if thread_cap > 0 {
        let used_pct = (u.input_tokens.saturating_mul(100)) / thread_cap.max(1);
        s.push_str(&format!(" cap={}%({})", used_pct, human_tokens(thread_cap)));
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluate_budget_matches_tla_spec_thresholds() {
        assert_eq!(evaluate_budget(0, 0, 0, 0), BudgetState::Allow);
        assert_eq!(evaluate_budget(400_000, 100_000, 600_000, 300_000), BudgetState::Allow);
        assert!(can_dispatch(400_000, 600_000));
        // 80% of 600k = 480k -> WrapUp, dispatch blocked
        assert_eq!(evaluate_budget(480_000, 100_000, 600_000, 300_000), BudgetState::WrapUp);
        assert!(!can_dispatch(480_000, 600_000));
        // Task cap reached -> WrapUp
        assert_eq!(evaluate_budget(300_000, 300_000, 600_000, 300_000), BudgetState::WrapUp);
        // Thread cap reached -> Exhausted
        assert_eq!(evaluate_budget(600_000, 100_000, 600_000, 300_000), BudgetState::Exhausted);
        assert!(!can_dispatch(600_000, 600_000));
    }

    #[test]
    fn thread_usage_persists_and_formats_cache_telemetry() {
        let dir = format!("/tmp/relay-budget-test-{}", std::process::id());
        let _ = fs::remove_dir_all(&dir);
        let mut cfg = Config::default();
        cfg.name = "agent-a".into();
        cfg.session_dir = dir.clone();

        let u1 = record_thread_usage(&cfg, "t42", 100_000, 80_000, 2_000, 0.0125);
        assert_eq!(u1.input_tokens, 100_000);
        assert_eq!(u1.cached_tokens, 80_000);
        assert_eq!(u1.turns, 1);

        let u2 = record_thread_usage(&cfg, "t42", 50_000, 40_000, 1_000, 0.005);
        assert_eq!(u2.input_tokens, 150_000);
        assert_eq!(u2.cached_tokens, 120_000);
        assert_eq!(u2.output_tokens, 3_000);
        assert_eq!(u2.turns, 2);

        let note = usage_telemetry_note(&u2, 600_000).unwrap();
        assert!(note.contains("cache=80%"), "note={}", note);
        assert!(note.contains("cap=25%"), "note={}", note);
        let _ = fs::remove_dir_all(&dir);
    }
}
