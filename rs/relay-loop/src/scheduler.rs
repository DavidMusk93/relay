//! Independent TLA+-verified Dispatch & Load-Balancing Scheduler (`web/spec/dispatch_scheduler.ts`).
//!
//! Computes real-time cluster slot utilization from local harness specs + live `/v1/pulse`,
//! injects a Live Squad Capacity Board into orchestrating prompts, and runs least-loaded
//! capability-aware scheduling across every `relay-dispatch` batch so idle specialists
//! (`@gw`, `@velox`, `@e2e`, `@se`, `@fd`, `@flowkit`, `@opencode`) are saturated in parallel
//! instead of piling tasks onto one busy agent.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct AgentProfile {
    pub name: String,
    pub concurrency: usize,
    pub running: usize,
    pub queued: usize,
    pub draining: bool,
    pub tier: String, // "sota" | "standard" | "specialist"
    pub domains: Vec<String>,
    pub summary: String,
}

impl AgentProfile {
    pub fn idle_slots(&self) -> usize {
        if self.draining {
            return 0;
        }
        self.concurrency.saturating_sub(self.running)
    }

    pub fn is_idle(&self) -> bool {
        !self.draining && self.idle_slots() > 0 && self.queued == 0
    }
}

#[derive(Debug, Clone)]
pub struct SquadSnapshot {
    pub agents: Vec<AgentProfile>,
}

#[derive(Debug, Clone)]
pub struct ScheduledTarget {
    pub original_to: String,
    pub assigned_to: String,
    pub rerouted: bool,
    pub reason: String,
}

/// Infer capability domains for an agent from its name and harness metadata.
pub fn infer_agent_domains(name: &str, role_hint: &str) -> (Vec<String>, String) {
    let low = format!("{} {}", name, role_hint).to_lowercase();
    let mut domains: Vec<String> = Vec::new();
    let mut push = |d: &str| {
        if !domains.iter().any(|x| x == d) {
            domains.push(d.to_string());
        }
    };
    match name {
        "gw" => {
            push("gateway");
            push("routing");
            return (domains, "Gateway, SQL/rate routing, query-pattern switches, MR".into());
        }
        "velox" => {
            push("velox");
            push("native_perf");
            return (domains, "Velox C++, rowCache, footer digest, native perf".into());
        }
        "fd" => {
            push("fringedb");
            push("java");
            return (domains, "FringeDB Java, cache admission, storage engine".into());
        }
        "se" => {
            push("tiview_obs");
            push("cube_sql");
            push("online_obs");
            return (domains, "TiView, Cube DDL/SQL, online lag/metrics obs".into());
        }
        "e2e" => {
            push("e2e");
            push("benchmark");
            return (domains, "Baton E2E, local replay, regression benchmarks".into());
        }
        "flowkit" => {
            push("harness_nmem");
            push("generalist");
            return (domains, "Flowkit harness, nmem, tla-ts specs, cross-repo glue".into());
        }
        "opencode" => {
            push("audit_verify");
            push("generalist");
            return (domains, "Fast verification, CI/lint checks, read-only audits".into());
        }
        "gpt" => {
            push("sota_review");
            return (domains, "SOTA architecture review & parallel fan-out dispatch".into());
        }
        "opendesign" => {
            push("relay");
            push("relay_self_iter");
            return (domains, "Relay BE/FE, Raft, relay-loop, self-iteration & regression".into());
        }
        _ => {}
    }
    if low.contains("gateway") || low.contains("gw") { push("gateway"); }
    if low.contains("velox") || low.contains("c++") { push("velox"); }
    if low.contains("fringedb") || low.contains("java") { push("fringedb"); }
    if low.contains("tiview") || low.contains("cube") || low.contains("obs") { push("tiview_obs"); }
    if low.contains("e2e") || low.contains("baton") { push("e2e"); }
    if low.contains("harness") || low.contains("nmem") { push("harness_nmem"); }
    if low.contains("relay") || low.contains("self-iteration") { push("relay"); }
    drop(push);
    if domains.is_empty() { domains.push("generalist".to_string()); }
    (domains, role_hint.trim().to_string())
}

/// Detect domain tags from a dispatch task body.
pub fn detect_task_domains(body: &str) -> Vec<&'static str> {
    let low = body.to_lowercase();
    let mut out: Vec<&'static str> = Vec::new();
    let mut push = |d: &'static str| {
        if !out.contains(&d) { out.push(d); }
    };
    if low.contains("gateway") || low.contains("网关") || low.contains("自动路由")
        || low.contains("派生速率") || low.contains("query pattern") || low.contains("mr !16")
        || low.contains("quantile") || low.contains("countif")
    {
        push("gateway");
    }
    if low.contains("velox") || low.contains("footer digest") || low.contains("velox_stream")
        || low.contains("!1407") || low.contains("c++") || low.contains("连续区间物化")
    {
        push("velox");
    }
    if low.contains("fringedb") || low.contains("rowcache") || low.contains("java_ut")
        || low.contains("dual reader") || low.contains("双 reader") || low.contains("kll")
    {
        push("fringedb");
    }
    if low.contains("tiview") || low.contains("cube") || low.contains("种子节点")
        || low.contains("lag") || low.contains("线上") || low.contains("consume id")
        || low.contains("ddl") || low.contains("producer")
    {
        push("tiview_obs");
    }
    if low.contains("e2e") || low.contains("baton") || low.contains("回放")
        || low.contains("benchmark") || low.contains("性能复测") || low.contains("压测")
    {
        push("e2e");
    }
    if low.contains("nmem") || low.contains("harness") || low.contains("flowkit")
        || low.contains("tla-ts") || low.contains("复盘") || low.contains("沉淀")
    {
        push("harness_nmem");
    }
    if low.contains("lint") || low.contains("ci 状态") || low.contains("pre-merge")
        || low.contains("巡检") || low.contains("只读") || low.contains("verify")
    {
        push("audit_verify");
    }
    if low.contains("relayd") || low.contains("relay-loop") || low.contains("relay fe")
        || low.contains("relay be") || low.contains("mailbox.c") || low.contains("raft_core")
        || low.contains("raft_runtime") || low.contains("notify.ts") || low.contains("auto-ui")
        || low.contains("completion event") || low.contains("self-iteration")
        || low.contains("/v1/metrics") || low.contains("opendesign")
    {
        push("relay");
    }
    out
}

/// Load agent slot capacities from a harness directory (e.g. `/etc/relay-agents/harness`).
pub fn load_profiles_from_harness_dir(dir: &Path) -> Vec<AgentProfile> {
    let mut profiles: Vec<AgentProfile> = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else { return profiles; };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("harness") { continue; }
        let Ok(raw) = fs::read_to_string(&path) else { continue; };
        let mut name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        let mut concurrency: usize = 1;
        let mut tier = "standard".to_string();
        let mut role = String::new();
        for line in raw.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') { continue; }
            if let Some((k, v)) = l.split_once('=') {
                let k = k.trim();
                let v = v.trim().trim_matches('"');
                match k {
                    "name" => if !v.is_empty() { name = v.to_string(); },
                    "concurrency" => if let Ok(n) = v.parse::<usize>() { concurrency = n.max(1); },
                    "agent_tier" | "agent-tier" => if !v.is_empty() { tier = v.to_string(); },
                    "tools_hint" | "tools-hint" | "role" => if role.is_empty() { role = v.to_string(); },
                    _ => {}
                }
            }
        }
        if name.is_empty() { continue; }
        let (domains, summary) = infer_agent_domains(&name, &role);
        profiles.push(AgentProfile {
            name,
            concurrency,
            running: 0,
            queued: 0,
            draining: false,
            tier,
            domains,
            summary,
        });
    }
    profiles.sort_by(|a, b| a.name.cmp(&b.name));
    profiles
}

/// Apply live running/queued counts and draining state parsed from `/v1/pulse` or local markers.
pub fn apply_live_counts(
    profiles: &mut [AgentProfile],
    running_counts: &HashMap<String, usize>,
    queued_counts: &HashMap<String, usize>,
    draining_agents: &HashSet<String>,
) {
    for p in profiles.iter_mut() {
        p.running = *running_counts.get(&p.name).unwrap_or(&0);
        p.queued = *queued_counts.get(&p.name).unwrap_or(&0);
        p.draining = draining_agents.contains(&p.name);
    }
}

/// Score a candidate agent for a dispatch task (mirrors `web/spec/dispatch_scheduler.ts`).
/// Higher score wins. Returns `None` if ineligible.
pub fn score_candidate(
    cand: &AgentProfile,
    requested: &str,
    domains: &[&str],
    self_name: &str,
) -> Option<i32> {
    if cand.name == self_name {
        return None;
    }
    // Never auto-spillover standard worker tasks onto expensive SOTA (`agent_tier == "sota"`)
    // unless the caller explicitly targeted that SOTA agent.
    if cand.tier == "sota" && cand.name != requested {
        return None;
    }

    let is_requested = cand.name == requested;
    let domain_match = domains.iter().any(|d| cand.domains.iter().any(|cd| cd == d));
    let is_generalist = cand.domains.iter().any(|cd| cd == "generalist");

    // Must be either the requested target, a domain specialist, or a generalist spillover peer.
    if !is_requested && !domain_match && !is_generalist {
        return None;
    }

    let mut score: i32 = if is_requested && domain_match {
        125
    } else if is_requested && cand.domains.iter().any(|cd| cd == "relay_self_iter") && !domains.is_empty() && !domain_match {
        // Protect dedicated Relay self-iteration agents from domain-mismatched hijacking
        // when a real specialist exists for the task domain.
        40
    } else if is_requested {
        100
    } else if domain_match {
        95
    } else {
        55
    };

    let cap = cand.concurrency.max(1) as i32;
    let idle = cand.idle_slots() as i32;
    if idle > 0 {
        score += (40 * idle) / cap;
        // Extra bonus for completely idle specialist so we saturate idle agents first
        if cand.running == 0 && cand.queued == 0 {
            score += 20;
        }
    } else {
        // Saturated penalty: guarantees spillover to compatible idle peer (`invNoPileOnBusyWhilePeerIdle`)
        score -= 80;
    }
    score -= 25 * (cand.queued as i32);
    // Light penalty per already-running slot to spread load evenly across free slots
    score -= 12 * (cand.running as i32);

    Some(score)
}

/// Plan target assignments for a batch of dispatches, updating virtual load after each
/// assignment so fan-out tasks spread across idle agents instead of piling onto one.
pub fn plan_dispatch_batch(
    dispatches: &[(String, String)], // (raw_to e.g. "@flowkit", body)
    self_name: &str,
    snapshot: &SquadSnapshot,
) -> Vec<ScheduledTarget> {
    let mut virtual_squad = snapshot.agents.clone();
    let mut out = Vec::with_capacity(dispatches.len());

    for (raw_to, body) in dispatches {
        let req = raw_to.trim().trim_start_matches('@').to_string();
        if virtual_squad.is_empty() {
            out.push(ScheduledTarget {
                original_to: raw_to.trim().to_string(),
                assigned_to: raw_to.trim().to_string(),
                rerouted: false,
                reason: String::new(),
            });
            continue;
        }

        let domains = detect_task_domains(body);
        let req_profile = virtual_squad.iter().find(|p| p.name == req).cloned();

        // Respect explicit SOTA (@gpt) requests unconditionally (SOTA is for review/arbitration).
        if req_profile.as_ref().map(|p| p.tier == "sota").unwrap_or(false) {
            if let Some(p) = virtual_squad.iter_mut().find(|p| p.name == req) {
                if p.idle_slots() > 0 { p.running += 1; } else { p.queued += 1; }
            }
            out.push(ScheduledTarget {
                original_to: raw_to.trim().to_string(),
                assigned_to: format!("@{}", req),
                rerouted: false,
                reason: String::new(),
            });
            continue;
        }

        // If requested agent is completely idle (running==0, queued==0) AND either matches
        // the detected domain or no domain was detected, honor it directly.
        let keep_req_direct = req_profile.as_ref().map(|p| {
            let domain_ok = domains.is_empty() || domains.iter().any(|d| p.domains.iter().any(|cd| cd == d));
            p.is_idle() && domain_ok
        }).unwrap_or(false);

        let chosen_idx = if keep_req_direct {
            virtual_squad.iter().position(|p| p.name == req)
        } else {
            virtual_squad.iter().enumerate()
                .filter_map(|(idx, p)| score_candidate(p, &req, &domains, self_name).map(|sc| (idx, sc)))
                .max_by_key(|(_, sc)| *sc)
                .map(|(idx, _)| idx)
        };

        if let Some(idx) = chosen_idx {
            let chosen_name = virtual_squad[idx].name.clone();
            let chosen_before = (virtual_squad[idx].running, virtual_squad[idx].concurrency, virtual_squad[idx].queued);
            let rerouted = chosen_name != req;
            let reason = if rerouted {
                let req_state = req_profile.as_ref()
                    .map(|p| format!("{}/{},q={}", p.running, p.concurrency, p.queued))
                    .unwrap_or_else(|| "unknown".into());
                let dom = if domains.is_empty() { "generalist".to_string() } else { domains.join("+") };
                format!(
                    "@{}({}) -> @{}({}/{},q={}) [{}]",
                    req, req_state, chosen_name, chosen_before.0, chosen_before.1, chosen_before.2, dom
                )
            } else {
                String::new()
            };
            // Update virtual load for subsequent tasks in the same fan-out batch
            if virtual_squad[idx].idle_slots() > 0 {
                virtual_squad[idx].running += 1;
            } else {
                virtual_squad[idx].queued += 1;
            }
            out.push(ScheduledTarget {
                original_to: raw_to.trim().to_string(),
                assigned_to: format!("@{}", chosen_name),
                rerouted,
                reason,
            });
        } else {
            out.push(ScheduledTarget {
                original_to: raw_to.trim().to_string(),
                assigned_to: raw_to.trim().to_string(),
                rerouted: false,
                reason: String::new(),
            });
        }
    }
    out
}

/// Format a compact Live Squad Capacity Board for prompt injection so orchestrating agents
/// see exact IDLE vs BUSY slot counts and saturate all idle specialists in parallel.
pub fn format_capacity_board(snapshot: &SquadSnapshot, self_name: &str) -> String {
    let mut peers: Vec<&AgentProfile> = snapshot.agents.iter()
        .filter(|p| p.name != self_name)
        .collect();
    if peers.is_empty() {
        return String::new();
    }
    // Sort IDLE specialists first (most free slots first), BUSY agents last
    peers.sort_by(|a, b| {
        b.idle_slots().cmp(&a.idle_slots())
            .then_with(|| a.queued.cmp(&b.queued))
            .then_with(|| a.name.cmp(&b.name))
    });

    let total_idle: usize = peers.iter().filter(|p| p.tier != "sota").map(|p| p.idle_slots()).sum();
    let total_cap: usize = peers.iter().filter(|p| p.tier != "sota").map(|p| p.concurrency).sum();
    let mut lines: Vec<String> = Vec::new();
    for p in peers {
        let status = if p.draining {
            format!("DRAIN ({}/{} slots, 0 free, q={})", p.running, p.concurrency, p.queued)
        } else if p.running == 0 && p.queued == 0 {
            format!("IDLE  (0/{} slots)", p.concurrency)
        } else if p.idle_slots() > 0 {
            format!("FREE  ({}/{} slots, q={})", p.running, p.concurrency, p.queued)
        } else {
            format!("FULL  ({}/{} slots, q={})", p.running, p.concurrency, p.queued)
        };
        lines.push(format!("  - @{:<9} {} | {}", p.name, status, p.summary));
    }
    format!(
        "\nLive Squad Capacity Board ({}/{} worker slots IDLE — fan out independent sub-tasks across IDLE specialists in parallel):\n{}",
        total_idle, total_cap, lines.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_squad() -> SquadSnapshot {
        SquadSnapshot {
            agents: vec![
                AgentProfile {
                    name: "flowkit".into(), concurrency: 2, running: 2, queued: 2, draining: false,
                    tier: "standard".into(), domains: vec!["harness_nmem".into(), "generalist".into()],
                    summary: "harness".into(),
                },
                AgentProfile {
                    name: "gw".into(), concurrency: 3, running: 0, queued: 0, draining: false,
                    tier: "standard".into(), domains: vec!["gateway".into(), "routing".into()],
                    summary: "gateway".into(),
                },
                AgentProfile {
                    name: "velox".into(), concurrency: 3, running: 0, queued: 0, draining: false,
                    tier: "standard".into(), domains: vec!["velox".into(), "native_perf".into()],
                    summary: "velox".into(),
                },
                AgentProfile {
                    name: "e2e".into(), concurrency: 5, running: 0, queued: 0, draining: false,
                    tier: "standard".into(), domains: vec!["e2e".into(), "benchmark".into()],
                    summary: "e2e".into(),
                },
                AgentProfile {
                    name: "opencode".into(), concurrency: 5, running: 0, queued: 0, draining: false,
                    tier: "standard".into(), domains: vec!["audit_verify".into(), "generalist".into()],
                    summary: "fast verify".into(),
                },
                AgentProfile {
                    name: "gpt".into(), concurrency: 3, running: 0, queued: 0, draining: false,
                    tier: "sota".into(), domains: vec!["sota_review".into()],
                    summary: "sota".into(),
                },
            ],
        }
    }

    #[test]
    fn saturated_agent_reroutes_to_idle_domain_specialist() {
        let sq = sample_squad();
        let batch = vec![
            ("@flowkit".into(), "修复 Gateway SQL 1 派生速率自动路由与 MR !1646".into()),
            ("@flowkit".into(), "修复 Velox C++ footer digest 门控与 !1407 velox_stream".into()),
            ("@flowkit".into(), "针对最新 SHA 补跑本地 Baton E2E 回放与性能复测".into()),
        ];
        let plan = plan_dispatch_batch(&batch, "gpt", &sq);
        assert_eq!(plan[0].assigned_to, "@gw");
        assert!(plan[0].rerouted);
        assert_eq!(plan[1].assigned_to, "@velox");
        assert!(plan[1].rerouted);
        assert_eq!(plan[2].assigned_to, "@e2e");
        assert!(plan[2].rerouted);
    }

    #[test]
    fn fanout_spreads_generalist_tasks_and_never_auto_spills_to_sota() {
        let sq = sample_squad();
        let batch = vec![
            ("@flowkit".into(), "检查 pre-merge CI 状态与 lint".into()),
            ("@flowkit".into(), "核验脚本与文档".into()),
        ];
        let plan = plan_dispatch_batch(&batch, "se", &sq);
        // Must spill from full @flowkit (2/2, q=2) to idle @opencode, NEVER to @gpt (sota)
        assert_eq!(plan[0].assigned_to, "@opencode");
        assert_ne!(plan[0].assigned_to, "@gpt");
        assert_eq!(plan[1].assigned_to, "@opencode");
    }

    #[test]
    fn explicit_sota_request_is_preserved() {
        let sq = sample_squad();
        let batch = vec![("@gpt".into(), "SOTA 架构评审与拆解".into())];
        let plan = plan_dispatch_batch(&batch, "flowkit", &sq);
        assert_eq!(plan[0].assigned_to, "@gpt");
        assert!(!plan[0].rerouted);
    }

    #[test]
    fn capacity_board_lists_idle_specialists_first() {
        let sq = sample_squad();
        let board = format_capacity_board(&sq, "gpt");
        assert!(board.contains("16/18 worker slots IDLE"), "{}", board);
        let pos_e2e = board.find("@e2e").unwrap();
        let pos_flowkit = board.find("@flowkit").unwrap();
        assert!(pos_e2e < pos_flowkit, "IDLE specialists must appear before FULL agents");
    }

    #[test]
    fn draining_agent_treated_as_zero_idle_and_spills_over() {
        let mut sq = sample_squad();
        // Make @gw look 1/3 running BUT draining=true -> 0 effective idle slots!
        let gw = sq.agents.iter_mut().find(|p| p.name == "gw").unwrap();
        gw.running = 1;
        gw.draining = true;
        assert_eq!(gw.idle_slots(), 0);
        assert!(!gw.is_idle());
        let board = format_capacity_board(&sq, "gpt");
        assert!(board.contains("DRAIN (1/3 slots, 0 free"), "{}", board);
        let plan = plan_dispatch_batch(
            &[("@gw".into(), "检查 Gateway pre-merge CI 状态与 lint".into())],
            "gpt",
            &sq,
        );
        assert_eq!(plan[0].assigned_to, "@opencode", "draining @gw must spill over to idle peer");
        assert!(plan[0].rerouted);
    }

    #[test]
    fn opendesign_is_isolated_to_relay_domain_and_rejects_hijacking() {
        let (domains, _) = infer_agent_domains("opendesign", "relay,be,fe,self-iteration");
        assert!(domains.iter().any(|d| d == "relay"));
        assert!(!domains.iter().any(|d| d == "generalist"));

        let mut sq = sample_squad();
        sq.agents.push(AgentProfile {
            name: "fd".into(), concurrency: 2, running: 0, queued: 0, draining: false,
            tier: "standard".into(), domains: vec!["fringedb".into(), "java".into()],
            summary: "fringedb".into(),
        });
        sq.agents.push(AgentProfile {
            name: "opendesign".into(), concurrency: 2, running: 0, queued: 0, draining: false,
            tier: "standard".into(), domains: vec!["relay".into(), "relay_self_iter".into()],
            summary: "relay self-iteration".into(),
        });

        // 1) Busy flowkit task must NOT spill onto idle opendesign.
        let plan_spill = plan_dispatch_batch(
            &[("@flowkit".into(), "Update FringeDB rowCache admission metrics".into())],
            "se",
            &sq,
        );
        assert_eq!(plan_spill[0].assigned_to, "@fd");

        // 2) Even if mistakenly targeted at @opendesign, a FringeDB seed regression reroutes to @fd.
        let plan_hijack = plan_dispatch_batch(
            &[("@opendesign".into(), "Root-cause FringeDB rowCache seed regression".into())],
            "se",
            &sq,
        );
        assert_eq!(plan_hijack[0].assigned_to, "@fd");
        assert!(plan_hijack[0].rerouted);

        // 3) Relay BE/FE work routes directly to @opendesign.
        let plan_relay = plan_dispatch_batch(
            &[("@flowkit".into(), "Fix relayd /v1/metrics and notify.ts completion event loss".into())],
            "gpt",
            &sq,
        );
        assert_eq!(plan_relay[0].assigned_to, "@opendesign");
        assert!(plan_relay[0].rerouted);
    }
}
