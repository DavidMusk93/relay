//! Preamble assembly, revision seeding, and prompt construction for `relay-loop`.

use std::fs;

use crate::{Config, sha256};

pub(crate) fn full_preamble(cfg: &Config) -> String {
    let p = cfg.preamble.trim();
    let h = cfg.nmem_hint.trim();
    match (p.is_empty(), h.is_empty()) {
        (true, true) => String::new(),
        (false, true) => p.to_string(),
        (true, false) => h.to_string(),
        (false, false) => format!("{}\n{}", p, h),
    }
}

pub(crate) fn build_agy_prompt(cfg: &Config, prompt: &str) -> String {
    let pre = full_preamble(cfg);
    if pre.is_empty() { prompt.to_string() } else { format!("{}\n\n{}", pre, prompt) }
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
