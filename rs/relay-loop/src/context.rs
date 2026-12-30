//! Execution-layer context management and lightweight `context-fit` classifier.
//!
//! Enforces the asymmetric cost principle ("creating fresh context is cheap;
//! reusing the wrong context is very expensive") modeled in
//! `web/spec/context_fit.ts`:
//!   1. Hard incompatibility rules unconditionally veto reuse (review tasks,
//!      workdir/repo change, specialized topic-bucket switch such as
//!      `knowledge` vs `seed_rollout`, expired TTL, or failed prior turn).
//!   2. A zero-dependency logistic small model scores semantic/entity fit
//!      between the incoming task and the slot's stored `ContextRecord`.
//!   3. Only high-confidence matches (`prob >= REUSE_THRESHOLD`) reuse the
//!      existing session; everything else starts fresh with a clean context.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

pub(crate) const MAX_CONTEXT_TTL_SECS: u64 = 7200;
pub(crate) const REUSE_THRESHOLD: f64 = 0.80;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ContextAction {
    Reuse,
    Fresh,
}

#[derive(Debug, Clone)]
pub(crate) struct ContextDecision {
    pub(crate) action: ContextAction,
    pub(crate) prob: f64,
    pub(crate) reason: &'static str,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ContextRecord {
    pub(crate) workdir: String,
    pub(crate) task_kind: String,
    pub(crate) topic_bucket: String,
    pub(crate) last_active_ts: u64,
    pub(crate) turn_count: u32,
    pub(crate) last_succeeded: bool,
    pub(crate) keywords: Vec<String>,
    pub(crate) entities: Vec<String>,
}

/// Classify a task prompt into a coarse operational topic bucket so cross-topic
/// reuse on a long-lived thread (e.g., `knowledge` editing `nmem-draft.md`
/// bleeding into a `seed_rollout` task like #95849/#95874) is vetoed immediately.
pub(crate) fn classify_topic_bucket(prompt: &str) -> &'static str {
    let low = prompt.to_ascii_lowercase();
    if low.contains("seed_rollout")
        || low.contains("种子节点")
        || low.contains("consume id")
        || low.contains("seed job")
    {
        return "seed_rollout";
    }
    if low.contains(":knowledge")
        || low.contains("nmem-draft")
        || low.contains("沉淀到 nmem")
        || low.contains("nmem-lint")
        || low.contains("flowkit harness")
    {
        return "knowledge";
    }
    if low.contains("context_drift")
        || low.contains("原始需求")
        || low.contains("逐条回归对比")
    {
        return "context_drift";
    }
    if low.contains("pre-merge")
        || low.contains("ci/mr")
        || low.contains("mr !")
        || low.contains(":ci_mr")
    {
        return "ci_mr";
    }
    if low.contains("baton-e2e")
        || low.contains("本地 e2e")
        || low.contains(":e2e")
        || low.contains("回放验证")
    {
        return "e2e";
    }
    if low.contains("permission")
        || low.contains("权限阻塞")
        || low.contains("403")
    {
        return "permission";
    }
    "general"
}

fn is_stopword(w: &str) -> bool {
    matches!(
        w,
        "the" | "and" | "for" | "with" | "from" | "that" | "this" | "into" | "have" | "will"
            | "your" | "task" | "report" | "relay" | "status" | "true" | "false" | "none"
    )
}

/// Extract normalized keywords (ASCII words >= 3 chars and CJK 2-grams) plus
/// high-signal identifiers (numeric IDs >= 4 digits, file paths/names).
pub(crate) fn extract_signature(text: &str) -> (Vec<String>, Vec<String>) {
    let mut kw_set: HashSet<String> = HashSet::new();
    let mut ent_set: HashSet<String> = HashSet::new();

    for raw in text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '`' | '，' | '。' | '；' | '（' | '）' | '：')) {
        let tok = raw.trim_matches(|c: char| matches!(c, '.' | ':' | '!' | '?' | '#' | '@' | '*' | '-' | '_'));
        if tok.is_empty() {
            continue;
        }
        let low = tok.to_ascii_lowercase();
        // High-signal entity: 4+ digit ID (task/job/MR/host) or filename with extension.
        if low.len() >= 4 && low.chars().all(|c| c.is_ascii_digit()) {
            ent_set.insert(low.clone());
        } else if (low.contains('.') || low.contains('/'))
            && low.len() >= 4
            && low.len() <= 64
            && low.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '/' | '_' | '-'))
        {
            ent_set.insert(low.clone());
        }
        if low.len() >= 3 && low.len() <= 32 && low.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') && !is_stopword(&low) {
            kw_set.insert(low);
        }
    }

    // CJK character bigrams for Chinese task prompts.
    let cjk: Vec<char> = text
        .chars()
        .filter(|&c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
        .collect();
    for win in cjk.windows(2) {
        let mut s = String::with_capacity(6);
        s.push(win[0]);
        s.push(win[1]);
        kw_set.insert(s);
    }

    let mut keywords: Vec<String> = kw_set.into_iter().collect();
    keywords.sort();
    keywords.truncate(64);
    let mut entities: Vec<String> = ent_set.into_iter().collect();
    entities.sort();
    entities.truncate(32);
    (keywords, entities)
}

fn jaccard(a: &[String], b: &[String]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let sa: HashSet<&str> = a.iter().map(|s| s.as_str()).collect();
    let sb: HashSet<&str> = b.iter().map(|s| s.as_str()).collect();
    let inter = sa.intersection(&sb).count() as f64;
    let union = sa.union(&sb).count() as f64;
    if union <= 0.0 { 0.0 } else { inter / union }
}

/// Heuristic-Learning (HL) Pure-Code Policy for context compatibility
/// ("Beating Neural Nets with Code").
/// Replaces the 5-weight linear logistic regression with explicit non-linear
/// structural gates:
///   1. Disjoint-entity veto: if both turns reference concrete files/PRs/issues
///      and share ZERO entities, never poison context even if generic words and
///      recency are high (a linear model falsely scores >= 0.90 here).
///   2. Strong entity anchor: shared concrete entities (`ent_sim >= 0.45`) with
///      fresh recency allow reuse even on terse continuation prompts.
///   3. Lexical + bucket + recency synergy with explicit turn-fatigue decay.
fn score_context_fit(
    kw_sim: f64,
    ent_sim: f64,
    both_have_entities: bool,
    same_specialized_bucket: bool,
    age_secs: u64,
    turn_count: u32,
) -> f64 {
    if both_have_entities && ent_sim <= 0.0 {
        return (0.15 + 0.20 * kw_sim).min(0.35);
    }
    let recency = (-(age_secs as f64) / 1800.0).exp();
    let turn_freshness = 1.0 / (1.0 + (turn_count as f64) / 10.0);
    if ent_sim >= 0.45 && age_secs <= 1800 && turn_count < 12 {
        return (0.82 + 0.14 * ent_sim + 0.04 * kw_sim).min(0.99);
    }
    if turn_count >= 14 && ent_sim < 0.25 {
        return (0.35 + 0.30 * kw_sim).min(0.65);
    }
    let bucket_bonus = if same_specialized_bucket { 0.22 } else { 0.06 };
    // A moderate shared-keyword continuation in the same workdir/thread
    // (kw_sim ~ 1/3, fresh recency) must stay above REUSE_THRESHOLD so
    // thread-bound sessions resume; a zero-overlap prompt stays below it.
    let score = 0.26
        + 0.72 * kw_sim
        + 0.36 * ent_sim
        + bucket_bonus
        + 0.16 * recency
        + 0.10 * turn_freshness;
    score.clamp(0.0, 0.99)
}

/// Decide whether an incoming task on `(workdir, task_kind, prompt)` may reuse
/// the existing `ContextRecord` or must start a fresh context.
pub(crate) fn evaluate_context_fit(
    existing: Option<&ContextRecord>,
    workdir: &str,
    task_kind: &str,
    prompt: &str,
    now_ts: u64,
) -> ContextDecision {
    if task_kind.eq_ignore_ascii_case("review") {
        return ContextDecision {
            action: ContextAction::Fresh,
            prob: 0.0,
            reason: "review_stateless",
        };
    }
    let Some(rec) = existing else {
        return ContextDecision {
            action: ContextAction::Fresh,
            prob: 0.0,
            reason: "no_prior_context",
        };
    };
    if !rec.workdir.is_empty() && !workdir.is_empty() && rec.workdir != workdir {
        return ContextDecision {
            action: ContextAction::Fresh,
            prob: 0.0,
            reason: "workdir_mismatch",
        };
    }
    if !rec.last_succeeded {
        return ContextDecision {
            action: ContextAction::Fresh,
            prob: 0.0,
            reason: "prior_turn_failed",
        };
    }
    let age_secs = now_ts.saturating_sub(rec.last_active_ts);
    if age_secs > MAX_CONTEXT_TTL_SECS {
        return ContextDecision {
            action: ContextAction::Fresh,
            prob: 0.0,
            reason: "ttl_expired",
        };
    }
    let new_bucket = classify_topic_bucket(prompt);
    if rec.topic_bucket != "general" && new_bucket != "general" && rec.topic_bucket != new_bucket {
        return ContextDecision {
            action: ContextAction::Fresh,
            prob: 0.0,
            reason: "topic_bucket_mismatch",
        };
    }

    let (kw, ent) = extract_signature(prompt);
    let kw_sim = jaccard(&rec.keywords, &kw);
    let ent_sim = jaccard(&rec.entities, &ent);
    let both_have_entities = !rec.entities.is_empty() && !ent.is_empty();
    let same_spec = rec.topic_bucket != "general" && rec.topic_bucket == new_bucket;
    let prob = score_context_fit(kw_sim, ent_sim, both_have_entities, same_spec, age_secs, rec.turn_count);
    if prob >= REUSE_THRESHOLD {
        ContextDecision {
            action: ContextAction::Reuse,
            prob,
            reason: "high_fit",
        }
    } else {
        ContextDecision {
            action: ContextAction::Fresh,
            prob,
            reason: "low_fit_score",
        }
    }
}

pub(crate) fn context_meta_path(session_dir: &str, agent_name: &str, session_key: &str) -> String {
    format!("{}/{}.{}.ctx", session_dir, agent_name, session_key)
}

pub(crate) fn read_context_record(path: &str) -> Option<ContextRecord> {
    let raw = fs::read_to_string(path).ok()?;
    let mut rec = ContextRecord::default();
    for line in raw.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        match k {
            "workdir" => rec.workdir = v.to_string(),
            "task_kind" => rec.task_kind = v.to_string(),
            "topic_bucket" => rec.topic_bucket = v.to_string(),
            "last_active_ts" => rec.last_active_ts = v.parse().unwrap_or(0),
            "turn_count" => rec.turn_count = v.parse().unwrap_or(0),
            "last_succeeded" => rec.last_succeeded = v == "1",
            "keywords" => {
                rec.keywords = v.split(',').filter(|s| !s.is_empty()).map(|s| s.to_string()).collect();
            }
            "entities" => {
                rec.entities = v.split(',').filter(|s| !s.is_empty()).map(|s| s.to_string()).collect();
            }
            _ => {}
        }
    }
    if rec.last_active_ts == 0 { None } else { Some(rec) }
}

pub(crate) fn write_context_record(path: &str, rec: &ContextRecord) {
    if let Some(parent) = Path::new(path).parent() {
        let _ = fs::create_dir_all(parent);
    }
    let body = format!(
        "workdir={}\ntask_kind={}\ntopic_bucket={}\nlast_active_ts={}\nturn_count={}\nlast_succeeded={}\nkeywords={}\nentities={}\n",
        rec.workdir.replace('\n', " "),
        rec.task_kind.replace('\n', " "),
        rec.topic_bucket.replace('\n', " "),
        rec.last_active_ts,
        rec.turn_count,
        if rec.last_succeeded { "1" } else { "0" },
        rec.keywords.join(","),
        rec.entities.join(","),
    );
    let _ = fs::write(path, body);
}

pub(crate) fn clear_context_record(path: &str) {
    let _ = fs::remove_file(path);
}

/// Build an updated `ContextRecord` after a turn completes.
pub(crate) fn build_next_record(
    prev: Option<&ContextRecord>,
    reused: bool,
    workdir: &str,
    task_kind: &str,
    prompt: &str,
    now_ts: u64,
    succeeded: bool,
) -> ContextRecord {
    let (kw, ent) = extract_signature(prompt);
    let bucket = classify_topic_bucket(prompt).to_string();
    let turns = if reused {
        prev.map(|p| p.turn_count.saturating_add(1)).unwrap_or(1)
    } else {
        1
    };
    ContextRecord {
        workdir: workdir.to_string(),
        task_kind: task_kind.to_string(),
        topic_bucket: bucket,
        last_active_ts: now_ts,
        turn_count: turns,
        last_succeeded: succeeded,
        keywords: kw,
        entities: ent,
    }
}
