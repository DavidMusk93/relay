// Timeout complete-report replay fixture: the sanitized Relay thread
// #17737 -> #26710 -> #26713 replayed against the acceptance coverage gate.
//
// Report #26710 (task #17105, @velox) produced a complete markdown report with
// a closed `relay-contract` block and then hit the runner timeout. Its five
// open items were already carried by active sibling tasks from the
// authenticated paginated thread readback (same `contract_id`, environment and
// scope); #18532 is a queued `@lead` resource-owner approval request, not
// execution coverage. The timeout outcome and every open item stay open, but
// the loop must not open a duplicate review or re-dispatch covered work.
//
// Sanitisation: host paths, IP addresses and long digests are replaced with
// placeholders per the repository privacy rule (`node-source`,
// `/srv/relay-fixture/...`, `…`). The tokens the gate matches — contract item
// ids, typed contract/environment/scope metadata, task ids and states — are
// preserved or normalised so the replay exercises the typed gate decision.
// The structured `successor_id` line mirrors the report's follow-up plan so the
// removed-successor control fails closed on the same readback.

pub const REPORT_26710_TIMEOUT: &str = r#"**#17105 续接 #17737 / #17736：TLB 配对回放仍不可开始，本轮只读核对无采样；新增一条端口绑定约束已写入 #18532 线程（消息 #25416）。**

| 核对项 | 本轮实测（2026-12-24 09:16–09:45Z，d2 + node-source 只读） |
| --- | --- |
| 冻结输入 | node-source 重算：清单 `248908a1…`、path case/plan `526ddfac…`/`8ecbe666…`、uri case/plan `84cf4ca1…`/`8be01b24…` 全部与冻结值逐字节一致；106 个块目录在 `/srv/relay-fixture/tlb-frozen-blocks` 全部存在 |
| 新发现：plan 硬编码端口 | 两份冻结 plan 内嵌 loopback 端口 29186（`dag.plans[0].options.rpc.endpoint`）与 29187（`dag.groups[0].tasks[0].addr`）。实测改写为 39186/39187 后 sha256 变为 `4498cc66…`/`2dff10b1…`，与批次声明失配，`selection_cache_pair_precheck.py` 必以 plan digest mismatch 退出 2 |
| 源主机端口 | `ss -ltn`：29186、29187、30990、30991、30992 监听数均为 0（可用） |
| 探针回执 | off4 `e104adf7…` 58/58、on5 `54c88ca9…` 36/36、orig4 `3c558adc…` 36/36；off4 5 条关闭查询缓存计数全零，同构建 on 臂 `hits=2/proof_rows=128`；9 条查询跨三制品结果摘要一致 |
| 探针计时 | `TideBenchmarkSummary` 全部 `cpu_user_ms=0 cpu_sys_ms=0`，回执 JSON 无 `elapsed_ms`/CPU 字段 → 不满足预检正 CPU 判据，不签配对性能 |
| bundle 完整性 | `bundles/off|on` 各仅 2 个常规文件 + 6 符号链接，`tools` 悬挂；跟随链接 755 文件 vs 原候选 766 |
| Relay 状态 | #18532 `queued/attempts=0` 无回复；#22127 已由 @se 报未执行（#24621）；#24911（@fd 修复打包）queued；#25251（@se 续接探针）queued |

**本轮动作**：沿 #18532 线程向 @lead 发送端口绑定约束（#25416）：分配的私有端口范围须包含 29186/29187（现空闲、plan 摘要不变），否则须同时给出按新端口重写的两份 plan 与新 SHA-256 并重新冻结批次摘要。无仓库改动、无提交。

```relay-contract
- [x] tlb-frozen-inputs (env: d2 + node-source) — 清单与两份 case/plan 摘要逐字节一致；106 块目录全部存在
- [x] tlb-plan-port-constraint (env: d2 + node-source) — 29186/29187 硬编码；改写即摘要失配；当前端口空闲；约束已回填 #18532 (#25416)
- [x] off-on-behavior-receipts (env: d2 隔离夹具) — off4 58/58、on5 36/36、orig4 36/36；off 计数全零、on 命中、9 条结果等价
- [ ] final-self-contained-bundle (contract_id=contract-tlb-pair environment=d2 scope=final-self-contained-bundle) — #24911 (@fd) queued；当前 off/on bundle 不自包含、tools 悬挂
- [ ] source-host-allocation-receipt (contract_id=contract-tlb-pair environment=source-host scope=source-host-allocation-receipt) — #18532 (@lead + host owners) queued；缺隔离目录、私有端口范围与带时区独占起止
- [ ] candidate-readonly-probe (contract_id=contract-tlb-pair environment=source-host scope=candidate-readonly-probe) — #22127/#25251 阻塞于上两项；未暂存、未启动、未采样
- [ ] paired-performance-and-ablation (contract_id=contract-tlb-pair environment=corpus scope=paired-performance-and-ablation) — 缺有效 off 运行回执与正 TM CPU 计时；#20576/#20989 queued
- [ ] dcdn-corpus (contract_id=contract-tlb-pair environment=snapshot scope=dcdn-corpus) — 原快照与 26 条 SQL 不可恢复，#17918/#22693 处理
```

nmem 记录 `97feb16a-fc5c-409d-8e26-25712a6c1cc1`。后续由 #18532 回填分配回执、#24911 交付自包含 bundle 后，经 #22127/#25251 进程实读回执再启动 #17105 采样；不重复派发。

successor_id: #24911（final self-contained bundle）；#25251（candidate readonly probe）；#20576（paired performance）；#17918（dcdn corpus）；#18532（resource-owner allocation）
"#;

pub const TASK_24911: &str = "contract_id=contract-tlb-pair environment=d2 scope=final-self-contained-bundle covers=final-self-contained-bundle reference_valid=true reference=#24911";
pub const TASK_25251: &str = "contract_id=contract-tlb-pair environment=source-host scope=candidate-readonly-probe covers=candidate-readonly-probe reference_valid=true reference=#25251";
pub const TASK_20576: &str = "contract_id=contract-tlb-pair environment=corpus scope=paired-performance-and-ablation covers=paired-performance-and-ablation reference_valid=true reference=#20576";
pub const TASK_17918: &str = "contract_id=contract-tlb-pair environment=snapshot scope=dcdn-corpus covers=dcdn-corpus reference_valid=true reference=#17918";

pub const TIMEOUT_TASKS: &[(i64, &str, &str)] = &[
    (24911, "queued", TASK_24911),
    (25251, "queued", TASK_25251),
    (20576, "queued", TASK_20576),
    (17918, "queued", TASK_17918),
];

pub const APPROVAL_18532_BODY: &str = "审批申请（Relay #17626 / 回填 #16691）：候选 bundle 隔离暂存、只读访问及独占测量租约。审批状态：待审批；尚无审批编号、获准环境或租约窗口。";
pub const APPROVAL_25416_BODY: &str = "更新 #18532：分配的私有端口范围须包含 29186/29187；否则须按新端口重写两份 plan 并重新冻结批次摘要。";

pub const TIMEOUT_QUEUED_LEAD: &[(i64, Option<i64>, &str)] = &[
    (18532, Some(16691), APPROVAL_18532_BODY),
    (25416, Some(18532), APPROVAL_25416_BODY),
];
