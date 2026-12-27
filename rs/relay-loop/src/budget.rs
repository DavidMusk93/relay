//! Session and thread token budget tracking for `relay-loop`.

use std::fs;

use crate::{Config, clear_session_id, prompt::seed_path};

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
