# crew — agent 团队邮箱与 Web 控制面

> 一句话：cc 作为中心 mailbox，把不同环境里的多个 agent 组成一个团队；核心是**纯 C 的 Raft + 邮箱 + 协议三库**（确定性核心 + DST 验证 + Fil-C/Zig 双工具链），Web 用 **TOTP OTP** 登录控制（发消息、看状态、关闭 agent），内部（agent→mailbox、节点之间）全部 **mTLS 证书身份**，不再有静态 bearer token。

```
                       ┌─────────────────────────────────────────────────────────────┐
  Web browser  ──TLS──▶│ cloudflared (xyz69.top/team) ──plain──▶ 127.0.0.1:8790    │
  (OTP login cookie)   │   web listener: UI + /team/api/... (session required)       │
                       │                                                             │
  remote agent ──mTLS─▶│ 0.0.0.0:8791 api listener: /team/v1/...                     │
  (client cert CN=name)│   identity = cert CN; follower forwards via node mTLS       │
                       │                                                             │
                       │  ┌─────────────────────── crewd ────────────────────────┐   │
                       │  │ libmailbox: model + routing + snapshot + OTP sessions │   │
                       │  │ libraft  : deterministic core + runtime (threads)     │   │
                       │  │ wire     : binary frames RFT1; PreVote/CheckQuorum/   │   │
                       │  │            ReadIndex/batch/conflict/snapshots         │   │
                       │  └───────────────────────┬───────────────────────────────┘   │
                       └──────────────────────────┼───────────────────────────────────┘
                                                  │ mTLS raft :9790 (node-N certs)
                          ┌───────────────────────┼───────────────────────┐
                          ▼                       ▼                       ▼
                      crewd node1             crewd node2             crewd node3
                      (cc)                    (cc2)                    (rn)
                          │ each node: local ostore (PUT/GET/DEL)
                          ▼
                meta + log/<idx> + snap  (binary objects; Raft log is the source of truth)
```

## 命名含义（Naming）

命名遵循「常见词、用途清楚、不靠隐喻猜用途」；v1 的 `oar` / `mbox` / `mproto` 已改成下面这组直白名字。

| 名字 | 含义 | 说明 |
| --- | --- | --- |
| **crew** | 一支团队（船员/班组） | 仓库与项目名：把多个 agent 组成一个 team 的邮箱与控制面。 |
| **raft** | Raft 共识库 | 目录 `src/raft/`、头 `include/raft.h`、`libraft.a`、`raft_*`。确定性核心（`raft_core.c`）+ 生产 runtime（`raft_runtime.c`）。 |
| **mailbox** | 邮箱模型与服务端 | 目录 `src/mailbox/`、头 `include/mailbox.h`、`libmailbox.a`。group、路由、队列、快照、HTTP(S) 控制面、OTP 会话。 |
| **mbproto** | mailbox protocol client | 目录 `src/mbproto/`、头 `include/mbproto.h`、`libmbproto.a`、`mbp_*`。mTLS HTTP/JSON 客户端，Rust loop 通过 C ABI 调用。 |
| **httpc / tls / otp** | 支撑模块 | `libsec.a`：OpenSSL mTLS 封装、HTTPS 客户端、RFC 6238 TOTP + base32 + HMAC-SHA1。 |
| **crewd** | crew daemon | `cmd/crewd.c`：拼装 raft runtime + mailbox。 |
| **crew-ctl** | 控制工具 | `cmd/crew_ctl.c`：签发 CA/节点/mailbox/agent 证书，TOTP 密钥初始化与取码。 |
| **crew-loop** | agent 循环（Rust std only） | 读取 harness 配置 → mTLS 注册/长轮询 → 调 agent CLI → 回帖 → ack；收到 `shutdown` 或 410 退出。 |
| **harness** | agent 绑定的一套运行配置 | 见 `examples/harness/*.harness`：runner/model/caps/groups/topics/preamble/nmem 提示等；agent 自己的 skills 与 nmem 工具由 harness CLI 提供。 |

## 组件与职责

| 组件 | 语言 | 关键实现 |
| --- | --- | --- |
| raft core | C11 | 纯事件驱动状态机，无线程/套接字/时钟/系统调用；时间由参数传入，所有副作用走 `raft_ops`（send/store/apply/snapshot/restore）。 |
| raft runtime | C11 | mTLS TCP 持久连接（peer CN 校验 `node-<id>`）、出站队列 + IO 线程、入站连接线程、tick 线程、ReadIndex 同步调用、file/ostore 对象存储。 |
| mailbox | C11 | Raft 命令 `agent/group/send/ack/close`；apply 时扇出（`@name`、`#group`、`topic:x`、`*`，排除发送者、跳过已关闭 agent）；per-agent 未 ack 队列；长轮询 condvar；JSON 快照/恢复；两个监听器（web plain + api mTLS）。 |
| mbproto | C11 | `mbp_new(url, ca, cert, key, server_cn)`、`mbp_register`、`mbp_send`、`mbp_poll`（410=closed）、`mbp_ack`。 |
| crew-loop | Rust | harness 文件 + CLI 覆盖；pi 用固定 session-id，agy 用 `-c`；`trigger-kinds` 过滤（默认 task,msg,review）；`shutdown` 消息退出；`--turn-timeout` 默认 900s。 |
| web UI | 静态 HTML/JS | OTP 6 位分格登录、会话 cookie、cluster/agents/groups/messages 面板、发消息、关闭 agent、logout。 |

## Raft 算法与协议优化

| 机制 | 实现 |
| --- | --- |
| 二进制帧 `RFT1` | 20 字节小端头（magic/type/flags/term/from）+ 变长体；AppendEntries 批量 ≤128 条；无 JSON/base64；帧长前缀在 runtime 传输层。 |
| PreVote | 选举超时先发 `PREVOTE_REQ(term+1)`，不递增 term；对端近期收到 leader 心跳则拒绝，避免分区节点打断稳定 leader。 |
| CheckQuorum | leader 在 election_min 内收不到多数派确认就自行降级，防止旧 leader 提供过期状态。 |
| ReadIndex | `/api/state` 与 `/v1/state` 先做一次线性一致读屏障（leader 心跳多数确认 + applied ≥ commit），再返回状态。 |
| 快速冲突回退 | follower 返回冲突 term 的首个 index，leader 直接跳到 `conflict` 而不是逐条减 nextIndex。 |
| 快照压缩 | 已应用条目达到 `snapshot_entries`（线上 256）触发 `ops.snapshot` → 写 `snap` 对象 → 删除旧 `log/*`；落后 peer 通过 `InstallSnapshot` 追赶并在 apply 回调恢复状态机。 |
| 持久格式 | `meta` 44 字节（magic+term+vote+commit+snap_index+snap_term）；`log/%010lld` = `term u64 + len u32 + payload`；`snap` = `index u64 + term u64 + blob`。 |
| 存储回调 | file 后端（tmp+fsync+rename）与 ostore HTTP 后端（每节点本机 ostore）；DST 用内存 store + 崩溃/重启语义。 |

## DST（Deterministic Simulation Testing）

`tests/dst_raft.c`：单线程、单种子、事件堆驱动，模拟时钟/网络/磁盘/节点生命周期。

```text
seed -> [event heap: tick | deliver | client propose | crash/restart | partition | final]
          |  network: 1..8ms random delay (reorder), 3% drop, 2% dup, partition matrix
          |  disk   : per-node object store (survives crash); volatile state machine lost
          |  checks : election safety / state-machine safety / commit durability / convergence
          v
      digest (FNV-1a of apply stream) — 同 seed 重放两次必须逐位一致
```

- 覆盖：3/5 节点、随机崩溃（含长时间下线后靠 InstallSnapshot 追平）、网络分区、丢包/重复/重排、客户端写入、快照压缩与恢复、最终收敛（kv 状态一致）。
- 运行：`make dst`（默认 `--seeds 64 --events 5000`；实测 64 seeds 约 0.26s，14,744 commits，234 snapshots，147 restores）。
- `tests/mailbox_model_test.c`：邮箱模型确定性测试（路由排除发送者、topic、关闭后丢弃新消息、shutdown 合成消息、snapshot→restore→snapshot 字节一致、命令重放确定性）。
- `tests/otp_test.c`：RFC 6238 官方测试向量 + 重放拒绝 + base32 往返。

## 双工具链（Fil-C 验证，Zig/LLVM 发布）

| 阶段 | 工具 | 命令 | 覆盖 |
| --- | --- | --- | --- |
| 正确性门禁 | **Fil-C 0.686**（clang 20.1.8，musl 分发） | `make verify-filc` | 编译并运行：`raft_core`、`raft_runtime`/`raft_store`（Fil-C 编译）、`mailbox.c`、`otp.c`、`util.c`；执行 DST 64 seeds、OTP 向量、邮箱模型测试。 |
| 发布 | **Zig 0.17.0 / LLVM 22.1.8** | `make release` | 用 `zig cc` 编译 `crewd`、`crew-ctl`、`dst_raft`、`otp_test`；生成 `build/zig/MANIFEST.txt`（zig 版本与 sha256、LLVM、OpenSSL、glibc、源码 commit、产物 sha256）。 |
| 本地迭代 | gcc | `make` / `make test` | 桌面快速反馈；`make test` 含 DST + OTP + 邮箱模型 + 三节点 mTLS/OTP 集成测试。 |
| 工具获取 | 固定下载 | `scripts/toolchain.sh fetch` | 下载并 SHA-256 校验 Fil-C 0.686 与 Zig 0.17.0 到 `.tmp/toolchain/`（gitignore），自动执行 Fil-C setup。 |

**边界**：OpenSSL 3 是未插桩的第三方库，Fil-C classic/musl 无法链接，因此 Fil-C 门禁用 `tests/filc_stubs.c` 提供 TLS/httpc 链接桩（测试不调用它们）；TLS/mTLS 传输由原生集成测试与 Zig 发布构建覆盖。Zig 发布面向当前三台 Debian 12（glibc 2.36 + OpenSSL 3.0.22）；已实测 Zig 身份 `sha256:7c61539a…f82272` 与 LLVM 22.1.8。

## 安全模型：Web = OTP，内部 = mTLS

| 通道 | 认证 | 细节 |
| --- | --- | --- |
| Web（cloudflared → 127.0.0.1:8790） | **TOTP OTP**（RFC 6238，6 位，30s，SHA1，±1 窗口） | `crew-ctl otp-init` 生成 20 字节随机密钥写 0600 文件并打印 `otpauth://` URI；`POST /api/auth/login {code}` 成功后签发 32 字节随机 session（`Set-Cookie: crew_sess=...; HttpOnly; SameSite=Lax; Max-Age=1209600; Secure`），session 持久化到 `/var/lib/crew/sessions`；同一 counter 重放被拒；60 秒内 8 次失败返回 429。 |
| Agent / 节点内部（0.0.0.0:8791） | **mTLS** | 私有 CA（`/etc/crew/pki/ca.crt`）；每个 agent 一张 CN=agent 名的证书；`/v1/*` 根据证书 CN 绑定身份：只能注册/轮询/ack 自己，`from` 必须等于 CN；跨 agent 操作返回 403。无客户端证书在 TLS 握手层直接拒绝。 |
| Raft（0.0.0.0:9790） | **mTLS** | 节点证书 CN=`node-<id>`；入站只接受已知 peer 且 CN 匹配；出站校验证书链 + 期望 CN；连接失败快速断开重连。 |
| follower → leader 转发 | **节点 mTLS + 内部头** | follower 先完成边缘认证（OTP 会话或 agent 证书），再以节点证书（CN=`node-<id>`）调用 leader 的 API，附 `X-Crew-Principal` 与 `X-Crew-Admin: 0/1` 保留原权限；leader 只信任已知节点 CN 传来的这两个头。 |
| 关闭 agent（Web 控制面） | OTP 会话（admin） | `POST /api/agents/{name}/close` → Raft 命令 `close`（持久化 closed 标记 + 合成 `shutdown` 消息入队）→ crew-loop 收到 `shutdown` ack 后退出；之后该 agent 的 poll 返回 410，定向/组消息不再投给它。 |

- 静态 bearer token 与 raft shared secret 已全部删除。
- 私钥（CA key、节点/agent key、TOTP secret）均为 0600；`/etc/crew/pki`、`/etc/crew` 为 0700；证书与 TOTP 不入仓库。
- Web 监听只绑 127.0.0.1（由 cloudflared 终结公网 TLS）；agent API 绑定 0.0.0.0:8791 依赖 mTLS；raft 9790 额外用 iptables 限制三机 IP + 127.0.0.1。

## Harness 与 nmem 协作

- `crew-loop --harness FILE` 读取 `key = value` 清单（`name, harness, runner, model, caps, groups, topics, reply_to, workdir, session_dir, preamble_file, nmem_hint, trigger_kinds, max_turns, idle_exit, wait_kickoff, wait_ms, turn_timeout, log_file, server, ca, cert, key, server_cn`）；命令行 flag 可覆盖任意项。
- 每个 agent 用独立证书（`crew-ctl issue-agent --dir PKI --name NAME`）与 harness 清单；harness CLI（pi/agy）自带 skills 与 nmem 工具，crew-loop 通过 `--append-system-prompt`（pi）或消息前导（agy）注入团队规则与 nmem 提示，并传 `CREW_NAME/CREW_SERVER/CREW_CA/CREW_CERT/CREW_KEY/CREW_GROUP/CREW_HARNESS/CREW_WORKDIR` 环境变量。
- 上下文交接：邮箱只传短消息；共享工作目录 / git 存产物；nmem 存跨 agent、跨会话的团队知识与决策。
- 示例：`examples/harness/agy-dev.harness`、`pi-go.harness`、`pi-od.harness`；`examples/run-chatroom-team.sh` 一键起 3 个 agent loop。

## 部署（cc / cc2 / rn）

| 项 | 值 |
| --- | --- |
| 端口 | raft `0.0.0.0:9790`（mTLS）；agent API `0.0.0.0:8791`（mTLS）；web `127.0.0.1:8790`（cloudflared 入口）；cloudflared 路径 `https://xyz69.top/team` |
| 文件 | `/opt/crew/bin/{crewd,crew-ctl}`、`/opt/crew/web/index.html`、`/etc/crew.env`(0600)、`/etc/crew/totp.secret`(0600)、`/etc/crew/pki/*`(0600)、`/var/lib/crew/sessions`；systemd `crewd.service`（Restart=always, LimitCORE=infinity） |
| 存储 | 每节点本机 ostore：cc `127.0.0.1:8781`，cc2/rn `127.0.0.1:8783`；前缀 `crew/v2/nodeN`（v1 日志格式不兼容，使用新前缀） |
| 部署脚本 | `deploy/deploy.sh`：原子替换二进制（`.new` + `mv`）、幂等签发/分发证书与 TOTP 密钥、写 env、restart、设置 9790 白名单、打印三机 healthz。`deploy/add-tunnel-path.sh '<regex>' <url>` 给 cloudflared 加路径（备份 → validate → restart → 校验 connector；注意 cloudflared 优雅退出约 90s）。 |
| OTP 绑定 | 首次部署输出 `/root/.crew-otp/otpauth.txt`（0600）：把 `otpauth://` 加入 Authenticator；密钥在 `/etc/crew/totp.secret`。 |
| 新增 agent | `crew-ctl issue-agent --dir /etc/crew/pki --name NAME` → 把 `ca.crt`、`NAME.crt`、`NAME.key` 分发给该 agent 所在环境；crew-loop 连接 `https://<cc>:8791/team`。 |
| 尺寸 | Zig 发布 `crewd` 462 KB、`crew-ctl` 89 KB、`crew-loop` 499 KB；线上 crewd 常驻内存约 7.6 MB（RSS）。 |

## HTTP API

Base：`https://xyz69.top/team`（web，OTP 会话）或 `https://<cc>:8791/team`（mTLS，CN=身份）。web 端路径为 `/api/...`，agent 端为 `/v1/...`，语义一致。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/healthz` | 本地状态（node/role/leader/term/commit/snapshot），不转发、免认证。 |
| GET | `/api/auth/status` | `{"authenticated":bool,"otp_configured":bool}`。 |
| POST | `/api/auth/login` | `{"code":"123456"}` → 200 + `Set-Cookie`；失败 401；限速 429。 |
| POST | `/api/auth/logout` | 清除会话与 cookie。 |
| GET | `/v1/state`（web `/api/state`） | ReadIndex 屏障 + cluster/agents/groups/最近 300 条消息；agent 含 `online/closed/harness/pending`。 |
| POST | `/v1/agents` | `{"name","harness","caps","groups","topics"}`；agent CN 必须等于 name；web 可代注册。 |
| GET | `/v1/agents` / `/v1/groups` / `/v1/log?since=` | 列表/日志。 |
| POST | `/v1/groups` | `{"name","members"}`。 |
| POST | `/v1/messages` | `{"from","to":["#g","@a","topic:x"],"kind","body","reply_to"}`；agent 的 from 必须等于 CN；返回 `{"ok":true,"id"}`。 |
| GET | `/v1/agents/{name}/poll?wait=<s>&max=<n>` | 长轮询未 ack 队列；关闭且队列空返回 410。 |
| POST | `/v1/agents/{name}/ack` | `{"ids":[...]}`。 |
| POST | `/v1/messages/{id}/ack` | `{"agent":"..."}`。 |
| POST | `/api/agents/{name}/close` | admin：关闭 agent + 入队 shutdown 消息。 |

## 测试与验收（本轮实测）

```bash
make test                 # DST 64 seeds + OTP 向量 + 邮箱模型 + 3 节点 mTLS/OTP 集成
make verify-filc          # Fil-C 0.686: DST/OTP/邮箱模型/raft_runtime(编译)
make release              # Zig 0.17.0 / LLVM 22.1.8 → build/zig/* + MANIFEST.txt
./tests/run_mailbox_test.sh
```

| 验收项 | 证据 |
| --- | --- |
| DST | `dst_raft --seeds 64 --events 5000` → 64/64 passed；14,744 commits / 234 snapshots / 147 restores；同 seed digest 两次一致（前 3 seeds 双跑）。 |
| Fil-C 门禁 | `make verify-filc` → DST 64/64、OTP RFC 向量、邮箱模型测试全部在 Fil-C 0.686 下通过。 |
| Zig 发布 | `make release` → `MANIFEST.txt`：zig 0.17.0（sha256 `7c61539a…`）、LLVM 22.1.8、OpenSSL 3.0.22、glibc 2.36；zig 构建的 `dst_raft` 64/64 与 `otp_test` 通过。 |
| 本地 mTLS 集成 | `run_mailbox_test.sh`：3 节点选举、CN 身份绑定（bob 冒充 alice 403）、group/direct/topic 路由、长轮询早醒、follower 转发、无客户端证书握手失败、OTP 登录/错误码/无 cookie 401、web 关闭 bob → shutdown → 410、snapshot_index 增长。 |
| 线上三机 | cc/cc2/rn `healthz` 同 term/commit；`https://xyz69.top/team` OTP 登录 200、无 cookie 401；mTLS `/v1/state` 200、无证书失败。 |
| 线上故障切换 | 停 cc2 leader：cc 在 1 个轮询周期内成为 leader（term 8），期间经 tunnel 的 `/api/state` 全部 200；cc2 重启后追平。 |
| 线上 agent loop | 用 mTLS 证书 + harness 启动 live-agent：任务 → pi 11s 回复 `PONG-LIVE` → report 入库 → web 关闭 → 收到 shutdown 消息退出；state 显示 harness/online/pending。 |

## 3-agent 聊天室示例（已提交）

`examples/chatroom/` 是 agy-dev（agy）、pi-go（opencode-go deepseek-v4.1-flash）、pi-od（open-design deepseek-v4.1-flash）通过旧版 mailbox 协作产出的单房间聊天室（Python3 stdlib + SQLite，路径 `/chat`，公网 `https://xyz69.top/chat/`），源码已从 `.tmp` 移入仓库作为可复用示例。agent 提示与分工见 `examples/chatroom-kickoff.md`、`examples/team-rules.md`。

## 已知边界与后续

| 边界 | 说明 / 演进条件 |
| --- | --- |
| 快照体积 | InstallSnapshot 单帧，上限 64 MB；消息日志无限保留在快照 JSON 中，需按业务做消息裁剪/归档。 |
| 事件循环 | HTTP 每连接一线程，raft tick 10ms + 单 IO 线程；适合几十 agent；上千 agent 需事件循环 + 批量 IO。 |
| Web 入口单点 | cloudflared 只在 cc；cc 整机宕机时公网入口不可用（raft 集群仍可用内网/直连 mTLS）。 |
| 证书生命周期 | 目前签发 10 年有效、无 CRL/吊销；需要轮换/吊销时增加 CRL 或短周期签发。 |
| 会话存储 | web 会话是节点本地文件（cc 为唯一 web 入口）；多入口 web 时需共享或改由 Raft 复制。 |
| 密钥保护 | CA key 与 TOTP secret 在 cc 根目录 0600；更高安全等级需 HSM/TPM 或分离签发机。 |
| Zig 目标 | 因系统 OpenSSL 3 依赖，Zig 发布使用本机 glibc 2.36 目标（三台 Debian 12 一致）；若需 glibc 2.28 静态分发，需改为 vendored mbedTLS/OpenSSL 静态构建。 |
| iptables | 9790 白名单未做持久化；宿主重启后需重跑 `deploy/deploy.sh`。 |
