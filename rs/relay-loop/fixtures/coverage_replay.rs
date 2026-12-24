// Coverage replay fixtures: real L1 reports replayed against the acceptance
// coverage gate.
//
// Each case is one escalation the operator actually received
// (`report #N` -> `L1 review #M`). `body` is the report's `relay-contract`
// block and `tasks` are the sibling task bodies the mailbox readback returned
// at that moment. `covered_by` is the id list the gate must produce; the replay
// test in `src/main.rs` also replays every case with the carriers removed,
// because a gate that suppresses unconditionally is as wrong as one that never
// suppresses.
//
// Sanitisation: host names, IP addresses and absolute host paths are replaced
// with placeholders per the repository privacy rule (`node-source`,
// `/srv/relay-fixture/...`) and long digests are elided with `…`. The tokens the
// gate matches — contract item ids, task ids and task states — are unchanged,
// so the replay exercises the decision the mailbox produced.
// See `fixtures/coverage-replay.md` for the case inventory.

pub struct CoverageReplay {
    /// Mailbox id of the report that triggered the review.
    pub report: i64,
    /// Lower bound on the body length, so a truncated paste cannot pass as a
    /// fixture that simply has nothing to cover.
    pub min_body_len: usize,
    /// Report body: the fenced `relay-contract` block, sanitised.
    pub body: &'static str,
    /// Sibling tasks from the paginated thread readback: (id, state, body).
    pub tasks: &'static [(i64, &'static str, &'static str)],
    /// Ids the gate must report as covering every open item, in item order.
    pub covered_by: &'static [i64],
}

const TASK_38157: &str = "处理 report #37729 的延后清理项 `isolated-dir-withdraw-at-window-end`\
（env: source-host /srv/relay-fixture/scale-run）。在 2026-12-24T23:30:00+08:00（15:30Z）独占窗口结束后，\
验证源主机 node-source 无 `29177..29187` 监听、无 `tlb-18532/run_probe/collector/worker` 残留进程，\
并撤回/清理 `/srv/relay-fixture/scale-run`；保留回执证据副本（先核对\
`/receipts/probe-receipt-22807-final.json` sha256 `df9adcfe…`、整份回执清单与 SHA256SUMS），\
回填 #18532/#33870/#37729。不要重跑 paired benchmark、不要启动新 worker 或占用端口；\
若 #33285 未在窗口内执行，保持 paired-performance-and-ablations 为 unknown。窗口结束前不要提前删除目录。";

const TASK_38089: &str = "接 review #37283 / report #37282（#17105 剩余可执行项）。candidate-process-read-106 已闭合\
（#36989/#37282，receipt sha256 df9adcfe…）；不要重做 106 块只读探针。请在仍有效的 #32984 批准窗口\
（2026-12-24T20:20–23:30 CST = 12:20–15:30Z）内，于源主机 node-source 的隔离目录\
/srv/relay-fixture/scale-run，用当前绑定制品执行 `interleaved-paired-performance` 与 `three-ablations`：\
worker sha256 4909b09d…、bundle 09aa450c…、manifest 9dc1dcad…、MR !1435 merge aa30a196…；\
冻结 106 块 hdd-blocks-v1.json 248908a1… 与 path/uri case-plan 526ddfac/8ecbe666/84cf4ca1/8be01b24。\
合并既有 #33285（已 queued attempts=0；#36996 已叫停），若 @se 已在同租约执行则协同避免重复启动。\
交付：1) 同批交错 off/cold/build/warm 配对（含 --mode performance）与三项单变量控制\
（gen reference / bitmapRuns off / proofBudget 1 group）；2) 逐 query 结果摘要、缓存计数、原始 elapsed、\
TM user+sys CPU 样本；关闭臂零缓存活动、开启臂实际命中、结果摘要一致；记录逐套件计数、各臂 worker SHA 与\
输入/制品摘要；3) 每次运行严格网络/端口隔离（unshare -n 仅 lo 或等效），结束立即停止并验证\
29177..29187 无监听、lease_listeners_after_stop=[]、ports_free_after_stop=true；\
4) 15:30Z 前停止并在保留回执的前提下清理 /srv/relay-fixture/scale-run，回填 #17105/#32984/#33285，\
报告 `relay-contract` 逐项证据。original-DCDN 保持 unknown（外部不可恢复），不派替代样本。";

const TASK_22923: &str = "接 #18271，仅补发布制品 ABI 门禁。只读复查精确组合 SE 3bcab29c + FD 15310daba，\
确认 SCM 92943 的制品可审计性，并准备可执行预案；不提交构建、不发布、不部署、不启动生产 worker。\
contract_id=contract-release-abi environment=scm scope=release-artifact-abi-gate covers=release-artifact-abi-gate reference_valid=true read_only=true";

/// report #23598 (task #22023, @opencode, 2026-12-24): two open items. The
/// build/ABI gate item awaits explicit operator approval and is owned by the
/// read-only preflight carrier #22923; `online-effect` is out of scope. The
/// sanitized report keeps the pure `#22923` successor so the gate proves the
/// approval-pending deferral path instead of relying on prose successor text.
pub const REPORT_23598: CoverageReplay = CoverageReplay {
    report: 23598,
    min_body_len: 400,
    body: "```relay-contract
- [x] source-provenance (env: Flowkit 3b6a0121) — receipt 标注 source_projection_kind=derived_projection_not_byte_copy，双摘要重算一致，投影校验器 rc 0 valid:true。
- [x] independent-slowdown-policy (env: d2, 3b6a0121) — 固定外部 --policy 1.05：900/100 两份回执均拒，105/100 通过，缺耗时负控仍拒。
- [ ] release-artifact-abi-gate (contract_id=contract-release-abi environment=scm scope=release-artifact-abi-gate deferral=approval-pending runnable_in_scope=false) — 精确组合 SE 3bcab29c + FD 15310daba 无匹配 SCM 制品；构建申请见 #22925，等待操作员授权；只读复查与可执行预案由 queued #22923 (@e2e) 承接。
- [ ] online-effect (contract_id=contract-release-abi environment=prod scope=online-effect deferral=out-of-scope runnable_in_scope=false) — unknown by scope；无生产访问授权。
```
",
    tasks: &[(22923, "queued", TASK_22923)],
    covered_by: &[22923],
};

/// report #39729 (task #33285, @se, 2026-12-24): three open items, two carried
/// by queued #38157 and one by running #38089. It was escalated to L1 review
/// #39731 only because the loop that read it predated the coverage gate.
pub const REPORT_39729: CoverageReplay = CoverageReplay {
    report: 39729,
    min_body_len: 400,
    body: "```relay-contract
- [x] candidate-process-read-106 — 源主机 receipt sha256 `df9adcfe…`；两份 frozen plan 106/106、\
first_failure_path=null、terminal completed、端口释放（#36989/#37282）
- [x] dedup-scope-and-binding — #38089 running（@e2e，reply #37283）覆盖同范围；worker 4909b09d… / bundle \
09aa450c… / manifest 9dc1dcad… / MR !1435 aa30a196… 与冻结输入实算一致；本轮未启动新进程
- [ ] paired-performance-and-ablations (env: source-host, owner #38089 @e2e) — 执行中；14:47Z 23/23 receipt \
passed，derived-pair-r1-on 观测 hits=8/4、proof_rows>0；最终逐套件计数与回执待 #38089 完成回填
- [ ] isolated-dir-withdraw-at-window-end (env: source-host, owner #38157 @se) — 窗口 15:30Z 结束后验证\
无监听/无残留并清理，保留回执
- [ ] original-DCDN — external/unrecoverable，保持 unknown
```
",
    tasks: &[(38157, "queued", TASK_38157), (38089, "running", TASK_38089)],
    covered_by: &[38157, 38089],
};

/// report #39856 (task #36996, @se, 2026-12-24): one open item, carried by the
/// same queued #38157 cleanup task.
pub const REPORT_39856: CoverageReplay = CoverageReplay {
    report: 39856,
    min_body_len: 200,
    body: "```relay-contract
- [x] candidate-process-read-106 (env: source-host node-source / d2 read-only) — 复用 \
#35143/#22807 回执，sha256 `df9adcfe…` 三处一致，`validate_probe_receipt=[]`，双 plan 均 \
completed/106 blocks/null failure/ports free
- [ ] paired-performance-and-ablations (env: source-host lease) — unknown，按 #36996 不启动，\
需另按租约/任务范围执行
```
",
    tasks: &[(38157, "queued", TASK_38157), (38089, "running", TASK_38089)],
    covered_by: &[38157],
};

/// Every replayed report. Add a case here after a real L1 review turns out to be
/// a false escalation of a covered report.
pub const COVERAGE_REPLAYS: &[&CoverageReplay] = &[&REPORT_39729, &REPORT_39856, &REPORT_23598];
