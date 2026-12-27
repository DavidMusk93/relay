//! Diverge-then-converge `relay-explore` branch-race protocol for `relay-loop`.
//!
//! Safety invariants are verified by `web/spec/branch_race.ts`:
//! - At most `MAX_EXPLORE_BRANCHES` (3) parallel hypotheses.
//! - Each branch is capped to a micro-budget (default 30K tokens, clamped 5K..60K).
//! - Deterministic oracle scoring promotes at most one winner; all losers are reaped.

pub(crate) const MAX_EXPLORE_BRANCHES: usize = 3;
pub(crate) const DEFAULT_BRANCH_TOKEN_CAP: u64 = 30_000;
pub(crate) const MIN_BRANCH_TOKEN_CAP: u64 = 5_000;
pub(crate) const MAX_BRANCH_TOKEN_CAP: u64 = 60_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExploreSpec {
    pub oracle: String,
    pub branch_token_cap: u64,
    pub hypotheses: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct BranchOutcome {
    pub id: String,
    pub hypothesis: String,
    pub oracle_passed: bool,
    pub score: i64,
    pub tokens_used: u64,
    pub diff_lines: usize,
}

/// Parse fenced ```relay-explore blocks from an agent's output.
pub(crate) fn parse_explore_specs(output: &str) -> Vec<ExploreSpec> {
    let mut specs = Vec::new();
    let mut in_block = false;
    let mut oracle = String::new();
    let mut cap = DEFAULT_BRANCH_TOKEN_CAP;
    let mut hypotheses: Vec<String> = Vec::new();

    for raw in output.lines() {
        let trimmed = raw.trim();
        if !in_block {
            if trimmed == "```relay-explore" {
                in_block = true;
                oracle.clear();
                cap = DEFAULT_BRANCH_TOKEN_CAP;
                hypotheses.clear();
            }
            continue;
        }
        if trimmed.starts_with("```") {
            in_block = false;
            if !hypotheses.is_empty() {
                hypotheses.truncate(MAX_EXPLORE_BRANCHES);
                specs.push(ExploreSpec {
                    oracle: oracle.clone(),
                    branch_token_cap: cap.clamp(MIN_BRANCH_TOKEN_CAP, MAX_BRANCH_TOKEN_CAP),
                    hypotheses: hypotheses.clone(),
                });
            }
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("oracle:") {
            oracle = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("budget_tokens:") {
            if let Ok(n) = v.trim().parse::<u64>() {
                cap = n;
            }
        } else if let Some(v) = trimmed.strip_prefix("hypothesis:").or_else(|| trimmed.strip_prefix("- ")) {
            let h = v.trim();
            if !h.is_empty() && hypotheses.len() < MAX_EXPLORE_BRANCHES {
                hypotheses.push(h.to_string());
            }
        }
    }
    specs
}

/// Deterministically select at most one winning branch from scored outcomes.
/// Requires `oracle_passed == true` and `tokens_used <= cap`; tie-breaks by
/// higher score, then fewer tokens, then smaller diff.
#[allow(dead_code)]
pub(crate) fn select_winner(outcomes: &[BranchOutcome], branch_cap: u64) -> Option<usize> {
    outcomes
        .iter()
        .enumerate()
        .filter(|(_, o)| o.oracle_passed && o.tokens_used <= branch_cap)
        .max_by(|(_, a), (_, b)| {
            a.score
                .cmp(&b.score)
                .then_with(|| b.tokens_used.cmp(&a.tokens_used))
                .then_with(|| b.diff_lines.cmp(&a.diff_lines))
        })
        .map(|(idx, _)| idx)
}

/// Render a compact Markdown comparison table for `auto-ui`.
#[allow(dead_code)]
pub(crate) fn render_race_table(outcomes: &[BranchOutcome], winner_idx: Option<usize>) -> String {
    let mut out = String::from("| Branch | Oracle | Score | Tokens | Diff | Verdict |\n| --- | --- | --- | --- | --- | --- |\n");
    for (i, o) in outcomes.iter().enumerate() {
        let verdict = if winner_idx == Some(i) { "PROMOTED" } else { "KILLED" };
        let oracle = if o.oracle_passed { "pass" } else { "fail" };
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} |\n",
            o.id, oracle, o.score, o.tokens_used, o.diff_lines, verdict
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_clamps_relay_explore_block() {
        let raw = "\
Proposal:
```relay-explore
oracle: make test && make spec-check
budget_tokens: 100000
hypothesis: cache-pinned prefix
hypothesis: GBDT complexity router
hypothesis: speculative prefetch
hypothesis: fourth branch should be dropped
```
";
        let specs = parse_explore_specs(raw);
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].hypotheses.len(), MAX_EXPLORE_BRANCHES);
        assert_eq!(specs[0].branch_token_cap, MAX_BRANCH_TOKEN_CAP);
        assert_eq!(specs[0].oracle, "make test && make spec-check");
    }

    #[test]
    fn oracle_selects_at_most_one_winner_and_kills_overbudget_or_failed() {
        let outcomes = vec![
            BranchOutcome { id: "b1".into(), hypothesis: "A".into(), oracle_passed: false, score: 99, tokens_used: 10_000, diff_lines: 20 },
            BranchOutcome { id: "b2".into(), hypothesis: "B".into(), oracle_passed: true, score: 85, tokens_used: 35_000, diff_lines: 10 },
            BranchOutcome { id: "b3".into(), hypothesis: "C".into(), oracle_passed: true, score: 80, tokens_used: 18_000, diff_lines: 40 },
        ];
        // b1 failed oracle, b2 exceeded 30K cap -> b3 wins
        let winner = select_winner(&outcomes, 30_000);
        assert_eq!(winner, Some(2));
        let table = render_race_table(&outcomes, winner);
        assert!(table.contains("| b3 | pass | 80 | 18000 | 40 | PROMOTED |"));
        assert!(table.contains("| b1 | fail | 99 | 10000 | 20 | KILLED |"));
        assert!(table.contains("| b2 | pass | 85 | 35000 | 10 | KILLED |"));
    }
}
