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
    /// Active cross-thread tasks from `GET /v1/state`: (id, state, body).
    /// Cross-thread carriers suppress duplicate dispatch only; they never close
    /// an open acceptance item or resolve a thread-local deferral (#24373).
    pub cross_tasks: &'static [(i64, &'static str, &'static str)],
    /// Queued `@lead` messages from the readback: (id, reply_to, body).
    pub queued_lead: &'static [(i64, Option<i64>, &'static str)],
    /// Queued delegation callback receipts from the readback:
    /// (msg_id, reply_to, subtask_id, body). A settled subtask whose callback
    /// is still queued proves the parent has not processed it yet, so the open
    /// item it was delegated to must not trigger a duplicate dispatch.
    pub queued_receipts: &'static [(i64, Option<i64>, i64, &'static str)],
    /// Done task ids visible in the readback.
    pub done_tasks: &'static [i64],
    /// Direct reports replying to done tasks: (id, reply_to, has_relay_wait).
    pub reports: &'static [(i64, i64, bool)],
    /// Incomplete `successor_id` declaration carried by the report.
    pub successor: Option<&'static str>,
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

const TASK_17105: &str = "续接 #14181/#15459，先在获准的隔离环境证明候选 worker 能实读绑定 106 块 manifest；\
等关闭臂就绪后，同批交错配对 off/cold/build/warm，交付逐 query 结果摘要、计数、elapsed、TM user+sys CPU \
原始样本和 `--mode performance` 回执。分别只切换代际计算、bitmap runs 合并、proof 构建预算，量化各自收益；\
缺条件保留 unknown。DCDN 仅接受原快照与原 26 条查询，不用替代样本签收。";

const TASK_26782: &str = "续接既有 #17105，不另开跑测任务。先收齐资源及独占窗口；缺任一项不传包、不启动、不计时，\
回填具体缺项。齐备后只在获准窗口内用同一 worker 做交错 off/cold/build/warm 配对及三项单变量消融，回填逐查询\
结果摘要、缓存计数、原始耗时和 TM user+sys CPU，再按预先固定的外部性能策略给出通过或不通过回执。";

const TASK_27748: &str = "接 #17105/#18532：新的自包含单二进制开关 bundle 已交付，但资源申请仍绑定旧 worker。\
请把 #18532 的四项资源回执更新为最终 worker SHA，回执齐备后再启动 #17105 配对采样。不要改 TLB 冻结输入。";

/// report #28819 (task #17922, @velox, 2026-12-24T10:47Z): three open items.
/// `source-host-allocation-receipt` references the queued `@lead` approval
/// request #18532; `dcdn-corpus` references done task #22693 whose latest
/// direct report #28285 registered a fenced `relay-wait`;
/// `paired-performance-and-ablations` is carried by running #17105 (paired
/// sampling, ablations, `--mode performance`) and by queued #26782 through
/// topic synonyms; the first active carrier in mailbox order is #17105. The
/// annotated successor references #17105 (running), #18532 (pending approval),
/// and #22693 (async watcher). It escalated to L1 review only because the
/// single-page `curl -m 3` readback timed out and the gate did not understand
/// external deferrals.
pub const REPORT_28819: CoverageReplay = CoverageReplay {
    report: 28819,
    min_body_len: 500,
    body: "```relay-contract
- [x] rusage-positive-cpu-probe (env: d2 isolated) — same binary with env=1: 10/10 tasks user+sys > 0, 58/58 assertions
- [x] cache-semantics-unchanged (env: d2 isolated) — off 5 queries zero counters, on-q2 proof_rows=128, on-q3/limit hits=2, 9 digests match
- [x] frozen-input-digests (env: d2) — manifest and both case/plan digests recomputed equal
- [ ] source-host-allocation-receipt (env: 源主机 node-source / #18532) — 缺隔离目录、私有端口、只读范围、带时区独占窗口
- [ ] paired-performance-and-ablations (env: 冻结 TLB 批次) — 缺资源回执；未传包、未启动、未计时
- [ ] dcdn-corpus (env: 原快照) — #22693 无归档指针
```
",
    tasks: &[
        (17105, "running", TASK_17105),
        (26782, "queued", TASK_26782),
        (27748, "queued", TASK_27748),
    ],
    queued_lead: &[
        (18532, Some(16691), "审批申请（Relay #17626 / 回填 #16691）：候选 bundle 隔离暂存、只读访问及独占测量租约。审批状态：待审批；尚无审批编号、获准环境或租约窗口。"),
        (28035, Some(18532), "更新 #18532 资源申请绑定的最终制品摘要：旧 worker 摘要作废，改为自包含单二进制开关 bundle。"),
    ],
    queued_receipts: &[],
    done_tasks: &[22693],
    reports: &[(28285, 22693, true)],
    successor: Some("#17105（配对采样，等 #18532）；#22693（DCDN 原语料"),
    cross_tasks: &[],
    covered_by: &[17105],
};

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
    queued_lead: &[],
    queued_receipts: &[],
    done_tasks: &[],
    reports: &[],
    successor: Some("#22923"),
    cross_tasks: &[],
    covered_by: &[22923],
};

/// report #39729 (task #33285, @se, 2026-12-24): three open items, one carried
/// by running #38089 (`paired-performance-and-ablations`) and one by queued
/// #38157 (`isolated-dir-withdraw-at-window-end`) through their explicit
/// env-owner bindings; `original-DCDN` is unrecoverable and still names
/// #38089. It was escalated to L1 review #39731 only because the loop that
/// read it predated the coverage gate.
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
    queued_lead: &[],
    queued_receipts: &[],
    done_tasks: &[],
    reports: &[],
    successor: None,
    cross_tasks: &[],
    covered_by: &[38089, 38157],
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
    queued_lead: &[],
    queued_receipts: &[],
    done_tasks: &[],
    reports: &[],
    successor: None,
    cross_tasks: &[],
    covered_by: &[38157],
};

/// report #29695 (task #26655, `@e2e`, 2026-12-24): mixed contract with one
/// open item covered by the queued carrier #28975 (named in the item head as
/// `#28975（queued）`) and one operator-halt item (`所有者/窗口` and the
/// unresolved `#13089` stop order). The report escalated to L1 review #29701
/// because the gate ignored the status-annotated head reference, could not
/// parse the whitespace successor `#28975 (queued @flowkit, existing)`, and
/// then cited that already-covered successor instead of the halt obligation.
const TASK_28975: &str = "版本化准入/回执层严格类型与封存归属缺口（Flowkit origin/main da124c7a，\
replay_admission.py / replay_entry.py / receipt_contract.py）。复现：在隔离副本用合法 full 夹具后仅改类型字段，\
均被接受：(1) require_full_shape 接受 schema=true、corpus.declared=1024.0，verify_seal 对篡改 seal 通过；\
(2) admission_identity/load_cf_admission 接受 schema=true、corpus.declared=1024.0；\
(3) validate_cf_persisted 接受 live_occurrences=1024.0、admission.schema=true；\
(4) validate_binding 接受 run_id=\"cq-../../evil\"，write_seal 跟随 symlink 目录写出 evidence 根；\
(5) 仅 schema=true 漂移后 cf() 仍启动 subprocess 1 次。请补严格 int 类型校验（type(x) is int，拒绝 bool/float）\
与 run_id 单段 cq-<16hex>+封存路径归属校验及回归测试；不改私有目录。证据副本 \
/srv/relay-fixture/cube-entry（probe_seal_drift.py / probe_gaps3.py / probe_entry_ownership.py \
/ probe_entry_traversal.py）。修好后回传，供 #21124 接线实跑。";

pub const REPORT_29695: CoverageReplay = CoverageReplay {
    report: 29695,
    min_body_len: 500,
    body: "```relay-contract
- [x] mainline-receipt-consistency (env: Flowkit origin/main 39a2368c) — receipt 12/12 摘要与 patch sha 匹配；0b37ec3e 为祖先且后继未改场景
- [x] suite-and-private-entry (env: d2 隔离副本) — 91 OK(skipped=26) / 含私有 91 OK / 入口绿 26 OK / 无补丁红 21F+7E
- [x] patch-apply-rollback (env: d2 隔离副本) — apply --check/apply/-R 均 rc 0，6 文件摘要复原
- [x] tla-ts (env: Flowkit d2) — 正例 rc 0；变异 rc 12 命中目标不变量
- [ ] strict-type-and-seal-ownership (env: Flowkit origin/main) — @flowkit #28975（queued）；39a2368c 仍可复现，修好后供 #21124 接线
- [ ] private-cube-final-sha (env: d2 私有 P1/Q8) — 所有者/窗口与 #13089 停令未解除，未启动回放
```
",
    tasks: &[(28975, "queued", TASK_28975)],
    queued_lead: &[],
    queued_receipts: &[],
    done_tasks: &[],
    reports: &[],
    successor: Some("#28975 (queued @flowkit, existing"),
    cross_tasks: &[],
    covered_by: &[28975],
};

const TASK_24373_25251: &str = "跨线程在途任务 #25251：在获准 TLB 源端隔离窗口完成同批交错 off/cold/build/warm 配对与三项单变量消融，\
回填逐查询摘要、缓存计数、原始耗时与 TM user+sys CPU。\
contract_id=contract-24372 environment=tlb-source scope=paired-performance-and-ablations \
covers=paired-performance-and-ablations reference_valid=true reference=#25251";

const TASK_24373_24322: &str = "跨线程在途任务 #24322：在隔离 worker 验证原生多块发布，至少两个已发布输入块原子替换为一个新输出块，\
同一 worker 不重启、不清缓存，回填输入/输出 ID 与代际。\
contract_id=contract-24372 environment=isolated-worker scope=native-multi-block-publication \
covers=native-multi-block-publication reference_valid=true reference=#24322";

/// report #24372 (task #19089, @e2e, 2026-12-24): off-arm probe verified; three
/// open items. `paired-performance-and-ablations` and
/// `native-multi-block-publication` are carried by in-flight cross-thread tasks
/// #25251 and #24322 matching contract/environment/scope; `dcdn-original-corpus`
/// is an explicit out-of-scope deferral. The report escalated to review #24373
/// only because the loop that read it did not consult `GET /v1/state`, so the
/// thread itself shows no active carrier. The sanitized case folds the
/// #19089 -> #24372 -> #24373 chain into the same candidate lineage as #18508.
pub const REPORT_24372: CoverageReplay = CoverageReplay {
    report: 24372,
    min_body_len: 500,
    body: "```relay-contract
- [x] off-arm-behavior (env: d2 isolated, summary 93d9f805) — 5 条 off 查询 18 个 row_selection_cache 计数全零；同构建 on 臂 hits=2 / proof_rows=128；三制品结果行集一致。
- [ ] paired-performance-and-ablations (contract_id=contract-24372 environment=tlb-source scope=paired-performance-and-ablations) — 三份回执缺 elapsed_ms 与 TM user+sys CPU，不满足 pair-precheck；由跨线程在途任务承接，本任务不重派。
- [ ] native-multi-block-publication (contract_id=contract-24372 environment=isolated-worker scope=native-multi-block-publication) — 隔离 worker 回执缺失；由跨线程在途任务承接，本任务不重派。
- [ ] dcdn-original-corpus (contract_id=contract-24372 environment=dcdn-original scope=dcdn-original-corpus deferral=out-of-scope runnable_in_scope=false) — 外部原快照不可恢复，保持 unknown。
```
",
    tasks: &[],
    cross_tasks: &[
        (25251, "queued", TASK_24373_25251),
        (24322, "queued", TASK_24373_24322),
    ],
    queued_lead: &[],
    queued_receipts: &[],
    done_tasks: &[],
    reports: &[],
    successor: Some("#25251, #24322"),
    covered_by: &[25251, 24322],
};

const TASK_29077: &str = "将行选择缓存探针脚本收编到 Flowkit `e2e/scenarios/row-selection-cache/`，不另开产品任务、不启动 worker。\
探针默认带 `TIDE_VELOX_COLLECT_RUSAGE=1`，回执 query 记录包含 `id`/`metrics`/`elapsed_ms`/`cpu_user_ms`/\
`cpu_sys_ms`，补红绿回归并同步更新 `e2e/scenarios/row-selection-cache/README.md` 与 runbook 采样模板。不要放宽预检的正 CPU 判据。";

const TASK_30658: &str = "Take over #29077 + #29188 (currently queued, attempts=0) and land one coherent Flowkit change; \
no product-code fix, no worker start, no bundle transfer, no production write. Goal: admit the row-selection-cache \
probe into the tracked Flowkit scenario and make its receipt directly consumable by `scripts/selection_cache_pair_precheck.py`. \
Required: 1. Add the probe script under `e2e/scenarios/row-selection-cache/` with default `TIDE_VELOX_COLLECT_RUSAGE=1`. \
2. Emit query fields matching the precheck contract. 3. Add red/green regressions. 4. Update README and runbook.";

/// report #29887 (task #18056, @velox, 2026-12-24): four open items on
/// thread #10777. `probe-upstreaming` references queued tasks
/// #29077/#29188 and is carried by queued #29077/#30658; the queued `@lead`
/// approval #18532 (follow-up #28035) owns `source-host-allocation-receipt`;
/// running #17105 carries `paired-performance-and-ablations` through topic
/// synonyms without any item evidence reference; done #22693 whose latest
/// direct report #28285 registered a fenced `relay-wait` owns `dcdn-corpus`.
/// It escalated to L1 review #29891 only because the single-page 3s readback
/// timed out on the >200-message thread and the gate could not classify the
/// external-owner and downstream obligations.
pub const REPORT_29887: CoverageReplay = CoverageReplay {
    report: 29887,
    min_body_len: 500,
    body: "```relay-contract
- [x] flowkit-gate-recheck (env: d2 offline) — 抽取后 156 项单测通过（66+51+39）。
- [x] frozen-input-digests (env: d2) — 清单与两份 case/plan 摘要重算一致。
- [x] probe-receipt-contract-gap (env: d2 offline) — 映射后 timing/metrics 9/9，但整份作 off 臂被拒；拆臂通过但跨臂同 id 不满足。
- [x] mr-1435-premerge (env: SCM) — 9 checks / 0 failed，未等待合并。
- [x] finding-backfilled (env: Relay) — 消息 #29859 已发到 #29077 线程。
- [ ] probe-upstreaming (env: Flowkit) — #29077/#29188 queued，等 @flowkit 交付。
- [ ] source-host-allocation-receipt (env: 源主机 node-source / #18532) — 缺绑定 `092d70f1…` 的隔离目录、私有端口、只读范围、带时区独占窗口。
- [ ] paired-performance-and-ablations (env: 冻结 TLB 批次) — 缺双臂采样模板与资源回执；本轮未传包、未启动 worker、未计时。
- [ ] dcdn-corpus (env: 原快照) — #22693 无归档指针，保持 unknown。
```
",
    tasks: &[
        (17105, "running", TASK_17105),
        (29077, "queued", TASK_29077),
        (30658, "queued", TASK_30658),
    ],
    queued_lead: &[
        (18532, Some(16691), "审批申请（Relay #17626 / 回填 #16691）：候选 bundle 隔离暂存、只读访问及独占测量租约。审批状态：待审批；尚无审批编号、获准环境或租约窗口。"),
        (28035, Some(18532), "更新 #18532 资源申请绑定的最终制品摘要：旧 worker 摘要作废，改为自包含单二进制开关 bundle。"),
    ],
    queued_receipts: &[],
    done_tasks: &[22693],
    reports: &[(28285, 22693, true)],
    successor: None,
    cross_tasks: &[],
    covered_by: &[29077, 17105],
};

const TASK_29810_SOURCE_APPROVAL: &str = "审批申请（Relay #17626 / 回填 #16691）：候选 bundle 隔离暂存、只读访问及独占测量租约。审批状态：待审批；尚无审批编号、获准环境或租约窗口。";

const TASK_29810_APPROVAL_FOLLOWUP: &str = "更新 #18532 资源申请绑定的最终制品摘要：旧 worker 摘要作废，改为自包含单二进制开关 bundle。";

const TASK_29810_26782: &str = "续接 #17105：等待 #18532 资源审批与独占窗口；获准后在同一冻结 TLB 批次继续双臂采样，未启动 worker、未计时。";

const TASK_29810_27748: &str = "继续等待 #18532 与 #17105 的冻结 TLB 批次回执；保持 unknown，不重派、不启动 worker。";

/// report #29810 (task #17854, `@velox`, 2026-12-24T11:05Z): three open items on
/// thread #10777. The first page is 200 messages and takes 4.2s, so the
/// baseline 3s unpaged GET timed out and folded the read into empty active work
/// and `review_count=0`, bypassing both `MAX_THREAD_AUTO_REVIEWS=3` and empty
/// coverage and triggering the false L1 escalation #29811. The queued `@lead`
/// approval #18532 (follow-up #28035) owns `source-host-allocation-receipt`;
/// running #17105 carries `paired-performance-and-ablations` through topic
/// synonyms without the literal item id; done #22693 whose latest direct report
/// #28285 registered a fenced `relay-wait` owns `dcdn-original-corpus`. Full
/// pagination must cover the paired item via #17105 and keep all three items
/// open.
pub const REPORT_29810: CoverageReplay = CoverageReplay {
    report: 29810,
    min_body_len: 400,
    body: "```relay-contract
- [x] source-host-isolation (env: d2) — 隔离目录与只读范围已记录。
- [x] paired-input-freeze (env: d2) — 冻结输入清单与 106 块 manifest 摘要一致。
- [x] mr-1435-premerge (env: SCM) — 9 checks / 0 failed，未等待合并。
- [ ] source-host-allocation-receipt (env: 源主机 node-source / #18532) — 缺绑定 `092d70f1…` 的隔离目录、私有端口、只读范围、带时区独占窗口。
- [ ] paired-performance-and-ablations (env: 冻结 TLB 批次) — 缺双臂采样模板与资源回执；本轮未传包、未启动 worker、未计时。
- [ ] dcdn-original-corpus (env: 原快照) — #22693 无归档指针，保持 unknown。
```
",
    tasks: &[
        (17105, "running", TASK_17105),
        (26782, "queued", TASK_29810_26782),
        (27748, "queued", TASK_29810_27748),
    ],
    queued_lead: &[
        (18532, Some(16691), TASK_29810_SOURCE_APPROVAL),
        (28035, Some(18532), TASK_29810_APPROVAL_FOLLOWUP),
    ],
    queued_receipts: &[],
    done_tasks: &[22693],
    reports: &[(28285, 22693, true)],
    successor: None,
    cross_tasks: &[],
    covered_by: &[17105],
};

const TASK_34485_SE_CARRIER: &str = "接 report #34485：在源主机 source-host 承接 #17105 paired sampling 启动；\
等 #32962 修复 MR !1435 Unit Test 并合并后执行并回填 #17105。不要改 TLB 冻结输入。";

const TASK_34485_FD_PREREQ: &str = "接 report #34485 前置项：修复 MR !1435 Unit Test\
（Bfi5EnvConfig.V1ToV2SealWhileAsyncBuildDelayed timeout 240s）并合入；完成后回填 #34485。";

/// report #34485 (task #27748, `@opencode`, 2026-12-24T12:50–12:59Z): one open
/// item on thread #10777. The item head explicitly references two queued tasks:
/// `#33285 (queued)` owns paired sampling and `#32962` is the MR !1435 prereq.
/// The default `GET /v1/messages/10777` page exceeded 3s (201 msgs / 6,249,349 B
/// / 8.36 s / 37 reviews / has_more=true; `curl -m 3` rc=28), so the old
/// single-page loop folded the timeout into `active=[]` and `review_count=0`,
/// bypassing both `MAX_THREAD_AUTO_REVIEWS=3` and empty coverage and triggering
/// the false L1 escalation #34487. Full pagination must cover the item via
/// queued #33285; a failed read must stay explicit unknown and must not open a
/// review.
pub const REPORT_34485: CoverageReplay = CoverageReplay {
    report: 34485,
    min_body_len: 400,
    body: "```relay-contract
- [x] #18532 four resource fields (env: d2) — #33870 binds 4909b09d; gate_passed=true at 2026-12-24T12:46:39Z
- [x] MR !1435 blade_cpp Unit Test result (env: CI) — failed; check 814916147623594; Bfi5EnvConfig.V1ToV2SealWhileAsyncBuildDelayed timeout 240s
- [ ] #17105 paired sampling started (env: source-host) — owned by @se #33285 (queued); blocked on @fd #32962 fixing MR !1435 Unit Test and merging
- [x] TLB frozen inputs unchanged (env: d2) — all 8 sha256 hashes match baseline
```
",
    tasks: &[
        (33285, "queued", TASK_34485_SE_CARRIER),
        (32962, "queued", TASK_34485_FD_PREREQ),
    ],
    queued_lead: &[],
    queued_receipts: &[],
    done_tasks: &[],
    reports: &[],
    successor: None,
    cross_tasks: &[],
    covered_by: &[33285],
};

const TASK_34941_20409: &str = "Re-own #18920 from @flowkit as the FringeDB native implementation, not a duplicate harness task. \
Implement the native publish trigger for at least two distinct blocks, preserving generation validation and stale-proof \
rejection. Run the Flowkit tla-ts gate before changing lifecycle logic, add native regression coverage, and deliver the \
current-SHA MR/CI and trigger contract to @se for same-process per-block worker readback. Keep #16692 cache-off and \
ablation controls separate.";

const TASK_34941_21722: &str = "Attach the missing API contract to #15657 and hand it to the existing #18920 implementation \
owner; do not open a second publisher or rerun #17623. Require a worker-callable native V2 writer operation that takes \
at least two distinct published block identities and expected generations in one partition, then atomically replaces \
them with one writer-produced output. Readers see the complete old set or the new output, never a gap or overlap; \
failed publication preserves inputs and retry cannot duplicate output. Require the Flowkit tla-ts receipt before \
lifecycle edits. Hand the API, exact FD SHA, and receipt to @se.";

const TASK_34941_27212: &str = "在现有 #20192/#20409 的 feat-native-multi-block-publish 分支或 MR 接续 #24728，不另开平行实现；\
对齐 #21722 契约与 #18920 Flowkit 模型，先拿到 tla-ts 零违例回执。实现同分区至少两个已发布输入块到一个新输出块的\
原生原子替换；回归证明并发读只见完整输入集或唯一输出、故障后输入不丢失、重试不重复发布。交付 MR、精确 FD SHA、\
模型回执和可调用契约，再交给 @se 接续：绑定 FD/SE SHA 与 worker SHA-256，同进程先命中输入 proof，发布后读回输入退役\
与新输出代际，验证首次不复用旧 proof、随后重建并命中，且行多重集一致。不重跑容量淘汰，不用脚本改 catalog 代替产品发布。";

const TASK_34941_24322: &str = "接续已终止的原生入口任务，只交付 d2 worker 触发和验收，不重做 #18920 原生 API 或 #21722 契约交接。\
先绑定 #18920 交付的 API、FD SHA 和零违规 tla-ts 回执；未就绪不模拟发布。用最小隔离 fixture 调用原生入口：同一 \
worker 不重启、不清缓存，先命中至少两个已发布输入块的 proof；发布后读回输入退役和唯一输出 ID/代际，证明输出不复用\
旧 proof、随后重建并再次命中，且行多重集（含重复行）不变。交付 FD/SE SHA、worker SHA-256、输入/输出 ID 与代际、\
原始回执；如有代码改动，附回归和当前 SHA 的 MR/CI。不得以单块重写或脚本改目录替代。结果回填 #16658。";

/// report #34941 (task #20788, `@flowkit`, 2026-12-24T13:00–13:15Z): two open
/// items on thread #10777. Each item delegates explicitly in its dash prose:
/// `native-multi-block-publish-api` names `@fd #20409/#21722/#27212`, and
/// `worker-trigger-and-receipt` names `@se #24322`. At the time #21722/#20409
/// were running @fd and #27212/#24322 were queued @fd/@se on older pages that
/// the default 201-message response did not include; the default page itself
/// took 8.97 s / 6,288,484 B and `curl -m 3` exited rc=28 at 163,840 B, so the
/// single-page loop folded the timeout into `active=[]` / `review_count=0`,
/// bypassed `MAX_THREAD_AUTO_REVIEWS=3`, and raised the false L1 review
/// #34942. Full pagination plus dash-prose delegation must cover both items
/// via #20409 and #24322; a timeout/truncated read must stay explicit unknown
/// and a truly uncovered report must still escalate.
pub const REPORT_34941: CoverageReplay = CoverageReplay {
    report: 34941,
    min_body_len: 300,
    body: "```relay-contract
- [x] tla-model-and-receipt (env: Flowkit origin/main e465afa8) — 正向模型 11529/1441/0；receipt verifier valid:true；md-lint 与 ascii 检查通过。
- [x] missing-native-api-evidence (env: d2 read-only) — #20787/#21729 与 se #29398 均确认 FringeDB/SE tip 无原生多块发布入口。
- [ ] native-multi-block-publish-api (env: FringeDB) — 由 @fd #20409/#21722/#27212 承接（running/queued）。
- [ ] worker-trigger-and-receipt (env: 隔离 d2 worker) — 由 @se #24322 承接，等待原生入口与精确 FD SHA。
```
",
    tasks: &[
        (20409, "running", TASK_34941_20409),
        (21722, "running", TASK_34941_21722),
        (27212, "queued", TASK_34941_27212),
        (24322, "queued", TASK_34941_24322),
    ],
    queued_lead: &[],
    queued_receipts: &[],
    done_tasks: &[],
    reports: &[],
    successor: Some("#24322"),
    cross_tasks: &[],
    covered_by: &[20409, 24322],
};

const TASK_32739_17894: &str = "接 report #32739：在 MR !1435 上完成 rebase 到 velox_stream、重跑测试、等 CI 绿后合并；不另开 MR。";

const TASK_32739_32924: &str = "接 #17894 继续 MR !1435：rebase 到 velox_stream、重跑、CI 绿后合并；不要另开实现。";

const TASK_32739_20989: &str = "接续 #17105 的配对采样与三项单变量消融：在冻结 TLB 批次上执行 paired performance 与 ablations，等待资源回执。";

const TASK_32739_24911: &str = "接 report #32739：交付 final-switchable-worker-manifest，列出可切换 worker 清单与摘要；不要启动 worker。";

const TASK_32739_30658: &str = "接 #29077：paired performance 与 ablations 的 Flowkit 侧回归与文档；保持冻结输入不变。";

const TASK_32739_29077: &str = "接 #30658：paired performance 与 ablations 的 Flowkit 交付与回填；不启动 worker。";

const TASK_32739_APPROVAL_REQUEST: &str = "审批申请（Relay #17626 / 回填 #16691）：候选 bundle 隔离暂存、只读访问及独占测量租约。审批状态：待审批；尚无审批编号、获准环境或租约窗口。";

const TASK_32739_APPROVAL_FOLLOWUP: &str = "更新 #18532 资源申请绑定的最终制品摘要：旧 worker 摘要作废，改为自包含单二进制开关 bundle。";

const TASK_32739_APPROVAL_FOLLOWUP_2: &str = "继续更新 #28035/#18532 资源申请：候选开关 bundle 与冻结 TLB 批次摘要已登记，等待操作员确认。";

/// report #32739 (task #31718, `@e2e`, 2026-12-24 12:09–12:19Z): 9 contract
/// items, 3 closed / 6 open, zero `relay-dispatch`/`relay-wait`/`relay-approve`/
/// `relay-blocker` blocks. The default `GET /v1/messages/10777` page took
/// 8.80 s / 5,778,626 B / 201 msgs / has_more=true / 35 reviews and `curl -m 3`
/// exited rc=28 on all three endpoints, folding the read into `active=[]` and
/// `review_count=0`. Even with a complete read the old matcher missed MR
/// !1435 -> #17894/#32924 (neither body repeats the item slug), queued
/// `@lead` approval #18532 with follow-ups #28035/#32595, and external-owner
/// unrecoverable `original-DCDN`. Full pagination plus MR/approval/external
/// matching must cover all six open items via #17894, #24911, #20989 and the
/// #18532 approval chain; partial coverage, a promoted executable item, or a
/// failed read must still escalate.
pub const REPORT_32739: CoverageReplay = CoverageReplay {
    report: 32739,
    min_body_len: 900,
    body: "```relay-contract
- [x] frozen-input-digests (env: d2) — 清单与两份 case/plan 摘要重算一致。
- [x] rusage-positive-cpu-probe (env: d2 isolated) — 同一二进制 env=1：10/10 tasks user+sys > 0，58/58 assertions。
- [x] cache-semantics-unchanged (env: d2 isolated) — off 5 queries zero counters，on-q2 proof_rows=128。
- [ ] effective-off-arm-merged (MR !1435) — #17894 running @fd；#32924 queued task @fd（rebase 到 velox_stream、重跑、CI 绿后合并）。
- [ ] source-host-allocation-receipt (env: 源主机 node-source / #18532) — 缺隔离目录、私有端口、只读范围、带时区独占窗口。
- [ ] final-switchable-worker-manifest (env: d2) — #24911 queued task @fd attempts=0（不在默认 201 条页内）。
- [ ] candidate-process-read-106 (env: 隔离 d2 worker) — 阻塞于上两项；#25251 done @se（report #31381 timeout）。
- [ ] paired-performance-and-ablations (env: 冻结 TLB 批次) — 阻塞于上列；#30658/#29077 queued task @flowkit + #29188 queued msg @flowkit；#20989 running @fd。
- [ ] original-DCDN (env: 原快照) — unknown，原快照与 26 条查询不可恢复；external owner（Lark task 03774c39 todo）。
```
",
    tasks: &[
        (17894, "running", TASK_32739_17894),
        (32924, "queued", TASK_32739_32924),
        (20989, "running", TASK_32739_20989),
        (24911, "queued", TASK_32739_24911),
        (30658, "queued", TASK_32739_30658),
        (29077, "queued", TASK_32739_29077),
    ],
    queued_lead: &[
        (18532, Some(16691), TASK_32739_APPROVAL_REQUEST),
        (28035, Some(18532), TASK_32739_APPROVAL_FOLLOWUP),
        (32595, Some(28035), TASK_32739_APPROVAL_FOLLOWUP_2),
    ],
    queued_receipts: &[],
    done_tasks: &[25251, 17105, 26782, 26947, 20576],
    reports: &[(31381, 25251, false)],
    successor: None,
    cross_tasks: &[],
    covered_by: &[17894, 24911, 20989],
};

/// report #37397 (task #23885, @flowkit, 2026-12-24T13:56Z): two open items.
/// `differential-performance-tlb` is owned by #17105/#17894/#20576/#18532
/// (three done tasks plus the queued `@lead` allocation approval); queued
/// `#33285` continues that work and references #17105/#18532 in its body, so
/// the cross-task owner reference must cover it. `differential-performance-dcdn`
/// is `owner response missing` (external owner) and must defer without
/// escalation. The default page was 6,288,354 B and `curl -m 3` exited rc=28 at
/// 81,920 B; a timeout or failed read must stay explicit unknown.
pub const REPORT_37397: CoverageReplay = CoverageReplay {
    report: 37397,
    min_body_len: 300,
    body: "```relay-contract
- [x] projection-portability (env: Flowkit off-host without #14200 receipt) — 4ebf37e1: 16 projection tests + 52 gate tests OK; absent-source CLI exit 0 with committed asset passed and reconstruction unavailable; tampered asset exit 2; d2 positive control exit 0 reconstruction passed with 17 omitted fields.
- [ ] differential-performance-tlb (env: frozen 106-block replay) — unchanged, owned by #17105/#17894/#20576/#18532; not part of #22690.
- [ ] differential-performance-dcdn (env: original DCDN replay) — unchanged, owner response missing; not part of #22690.
```
",
    tasks: &[(33285, "queued", TASK_37397_33285)],
    queued_lead: &[(18532, Some(16691), TASK_32739_APPROVAL_REQUEST)],
    queued_receipts: &[],
    done_tasks: &[17105, 17894, 20576],
    reports: &[],
    successor: None,
    cross_tasks: &[],
    covered_by: &[33285],
};

const TASK_37397_33285: &str = "接 operator 已批准的 #32984 / #32965（source-host-allocation-receipt #18532，候选 worker `4909b09d…`），\
在批准范围内执行 `candidate-process-read-106` 与同租约 `paired-performance-and-ablations`。\
先以 #24911/#32962（@fd）交付的最终自包含 on/off 清单、per-arm worker SHA、MR !1435 合并后精确 SHA 为准；\
若最终绑定变化，以新摘要更新 #18532/#32984，禁止复用旧摘要。\
在源主机 node-source 的隔离目录 /srv/relay-fixture/tlb-18532-32984 与批准端口范围内执行，\
遵守隔离绝对目录、私有绑定地址与端口范围（含 127.0.0.1:29186/29187）、106 块冻结清单与两份冻结 plan 只读范围、\
带时区的独占起止窗口；不动生产服务、不搬语料。\
交付：(1) candidate-process-read-106 回执：实际 PID/监听身份、UTC 起止、106/106 块与两份 plan 读取结果、首个失败路径、停止回执；\
(2) 同一租约内 off/on + 三项单变量控制（gen reference / bitmapRuns off / proofBudget 1 group）配对计时与消融，\
记录逐套件计数、输入与制品摘要，保留 DCDN `unknown`。结果回填 #17105/#32639/#32984；缺项时只报具体缺失字段，不启动。\
若 #32984 owner 已派发同范围执行，以既有任务为准合并去重，不重复启动。";

/// report #36362 (task #22697, @flowkit): two open items. `differential-
/// performance-tlb` is owned by #17105/#33285 (queued #33285 carries it);
/// `differential-performance-dcdn` cites terminal reports #28285 (24h
/// `relay-wait`, no owner reply) and #33412 (external-owner items plus
/// structured `relay-blocker` blocks). Both must defer without escalation; a
/// truly uncovered item, wrong environment, or failed read still escalates.
pub const REPORT_36362: CoverageReplay = CoverageReplay {
    report: 36362,
    min_body_len: 300,
    body: "```relay-contract
- [x] projection-provenance-metadata (env: flowkit) — commit `3c143c86` on `origin/main`; declared metadata and omitted-count cross-checks fail closed, tests and gate pass.
- [x] timing-key-presence-semantics (env: flowkit) — `derived_field_semantics` and receipt/report wording state boolean key-presence only; `timing_present` paired with top-level timing keys.
- [ ] differential-performance-tlb (env: frozen TLB replay) — unchanged `unknown`; owned by #17105/#33285 (allocation receipt #33870, gate #33967), not re-dispatched.
- [ ] differential-performance-dcdn (env: DCDN replay) — unchanged `unknown`; waiting on DCDN owner (#28285/#33412), not re-dispatched.
```
",
    tasks: &[(33285, "queued", TASK_37397_33285)],
    queued_lead: &[],
    queued_receipts: &[],
    done_tasks: &[17105, 17894, 20576, 22693],
    reports: &[(28285, 22693, true), (33412, 21676, false)],
    successor: None,
    cross_tasks: &[],
    covered_by: &[33285],
};

/// report #37729 (task #33870, @se, 2026-12-24T14:02Z): three closed receipt
/// items and two open items. `paired-performance-and-ablations` names the queued
/// owner `#33285` in its env hint; `isolated-dir-withdraw-at-window-end` only
/// states a future 15:30Z cleanup window and names no task, so it stays
/// actionable unless the thread registers a time-deferred `relay-wait` or an
/// owner task binding. The full thread was 6,218,937 B with 201 messages, 28
/// reviews, and 35 active tasks; `curl -m 3` rc=28 read only 180,224 B and the
/// old unpaged readback returned `(active=[], review_count=0)`, bypassing the
/// review budget and coverage. This fixture is intentionally not in
/// `COVERAGE_REPLAYS`: its isolated item has no owner, so a complete readback
/// only suppresses escalation through the review budget, not full coverage.
pub const REPORT_37729: CoverageReplay = CoverageReplay {
    report: 37729,
    min_body_len: 400,
    body: "```relay-contract
- [x] allocation-receipt-registered — #18532 有效回执 #36591（manifest 9dc1dcad），#33870 历史；gate live rc=0 于 13:56:32Z
- [x] final-bundle-verified — d2 live 与源主机 staged bundle 各 766/766 匹配，worker 4909b09d，aggregate 09aa450c
- [x] receipt-evidence-preserved — d2 与源主机 final 回执 + probe 回执 + SHA256SUMS
- [ ] isolated-dir-withdraw-at-window-end (env: source-host /srv/relay-fixture/scale-run) — 窗口 2026-12-24T23:30:00+08:00（15:30Z）结束后清理；当前无进程/无监听
- [ ] paired-performance-and-ablations (env: source-host, #33285) — 未执行，保持 unknown
```
",
    tasks: &[(33285, "queued", TASK_37729_33285)],
    queued_lead: &[],
    queued_receipts: &[],
    done_tasks: &[],
    reports: &[],
    successor: None,
    cross_tasks: &[],
    covered_by: &[],
};

const TASK_37729_33285: &str = "接 operator 已批准的 #32984 / #32965（source-host-allocation-receipt #18532，\
候选 worker `4909b09d…`），在批准范围内执行 `candidate-process-read-106` 与同租约 `paired-performance-and-ablations`。\
先以 #24911/#32962（@fd）交付的最终自包含 on/off 清单、per-arm worker SHA、MR !1435 合并后精确 SHA 为准；\
若最终绑定变化，以新摘要更新 #18532/#32984，禁止复用旧摘要。目标源主机 node-source；\
遵守隔离绝对目录、私有绑定地址与端口范围、106 块清单与两份冻结 plan 只读范围、带时区的独占起止窗口；\
不动生产服务、不搬语料。交付：(1) candidate-process-read-106 回执；(2) 同租约内 off/on + 三项单变量控制配对计时与消融，\
记录逐套件计数、输入与制品摘要，保留 DCDN `unknown`。结果回填 #17105/#32639/#32984；缺项时只报具体缺失字段，不启动。\
若 #32984 owner 已派发同范围执行，以既有任务为准合并去重，不重复启动。";

/// Every replayed report. Add a case here after a real L1 review turns out to be
/// a false escalation of a covered report.
pub const COVERAGE_REPLAYS: &[&CoverageReplay] = &[
    &REPORT_39729,
    &REPORT_39856,
    &REPORT_23598,
    &REPORT_28819,
    &REPORT_29695,
    &REPORT_24372,
    &REPORT_29887,
    &REPORT_29810,
    &REPORT_34485,
    &REPORT_32739,
    &REPORT_34941,
    &REPORT_37397,
    &REPORT_36362,
];
