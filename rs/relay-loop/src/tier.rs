//! Receipt-gated monotonic model tier routing for `relay-loop`.
//!
//! Safety invariants are verified by `web/spec/tier_escalation.ts`:
//! - Tier transitions are monotonic (`Tier0 -> Tier1 -> Tier2`), never downgrading.
//! - Escalation to `Tier2Strong` requires a non-empty deterministic failure receipt.

use crate::Config;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[allow(dead_code)]
pub(crate) enum ModelTier {
    Tier0Deterministic = 0,
    Tier1Fast = 1,
    Tier2Strong = 2,
}

impl ModelTier {
    pub(crate) fn label(self) -> &'static str {
        match self {
            ModelTier::Tier0Deterministic => "tier0",
            ModelTier::Tier1Fast => "tier1-fast",
            ModelTier::Tier2Strong => "tier2-strong",
        }
    }
}

/// Choose the initial LLM tier and effective model name for a task.
/// When `tier_fast_model` is unset, preserves the harness's default `model`.
pub(crate) fn select_initial_tier(cfg: &Config, task_kind: &str, body: &str) -> (ModelTier, String) {
    let fast = cfg.tier_fast_model.trim();
    let strong = if !cfg.tier_strong_model.trim().is_empty() {
        cfg.tier_strong_model.trim()
    } else {
        cfg.model.trim()
    };
    if fast.is_empty() {
        return (ModelTier::Tier2Strong, strong.to_string());
    }
    let kind = task_kind.trim().to_ascii_lowercase();
    let low = body.to_ascii_lowercase();
    let needs_strong = kind == "review"
        || cfg.role == "reviewer"
        || low.contains("raft")
        || low.contains("tla")
        || low.contains("security")
        || low.contains("architecture")
        || low.contains("concurrency")
        || low.contains("deadlock")
        || body.len() > 6000;
    if needs_strong {
        (ModelTier::Tier2Strong, strong.to_string())
    } else {
        (ModelTier::Tier1Fast, fast.to_string())
    }
}

/// Monotonic escalation from Tier-1 to Tier-2 gated by a deterministic failure receipt.
pub(crate) fn escalate_on_receipt(
    current: ModelTier,
    failure_receipt: &str,
    cfg: &Config,
) -> Option<(ModelTier, String)> {
    if !cfg.tier_auto_escalate || current != ModelTier::Tier1Fast {
        return None;
    }
    if failure_receipt.trim().is_empty() {
        return None;
    }
    let strong = if !cfg.tier_strong_model.trim().is_empty() {
        cfg.tier_strong_model.trim()
    } else {
        cfg.model.trim()
    };
    if strong.is_empty() || strong == cfg.tier_fast_model.trim() {
        return None;
    }
    Some((ModelTier::Tier2Strong, strong.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routine_task_starts_at_tier1_and_escalates_only_with_receipt() {
        let mut cfg = Config::default();
        cfg.tier_fast_model = "gemini-flash".into();
        cfg.tier_strong_model = "gemini-pro".into();
        cfg.tier_auto_escalate = true;

        let (tier, model) = select_initial_tier(&cfg, "task", "update README typo");
        assert_eq!(tier, ModelTier::Tier1Fast);
        assert_eq!(model, "gemini-flash");

        // Blind escalation without receipt is rejected.
        assert_eq!(escalate_on_receipt(tier, "   ", &cfg), None);

        // Receipt-gated escalation promotes monotonically to Tier-2.
        let promoted = escalate_on_receipt(tier, "cargo test failed: 1 error", &cfg);
        assert_eq!(promoted, Some((ModelTier::Tier2Strong, "gemini-pro".into())));

        // Tier-2 never escalates further or downgrades.
        assert_eq!(escalate_on_receipt(ModelTier::Tier2Strong, "still failed", &cfg), None);
    }

    #[test]
    fn complex_or_review_tasks_start_directly_at_tier2() {
        let mut cfg = Config::default();
        cfg.tier_fast_model = "gemini-flash".into();
        cfg.tier_strong_model = "gemini-pro".into();

        let (t_rev, m_rev) = select_initial_tier(&cfg, "review", "check diff");
        assert_eq!(t_rev, ModelTier::Tier2Strong);
        assert_eq!(m_rev, "gemini-pro");

        let (t_raft, _) = select_initial_tier(&cfg, "task", "fix Raft PreVote race");
        assert_eq!(t_raft, ModelTier::Tier2Strong);
    }
}
