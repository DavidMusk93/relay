# crew — HTTP mailbox for small agent teams

> 一句话：用一个纯 C 的 Raft 邮箱（`crewd`）把多个 agent 通过注册 / 长轮询 / @与topic 路由组合成一个团队；
> 三个基础库（`mproto` / `mbox` / `oar`）纯 C11 实现，业务侧 agent 循环（`crew-loop`）用 Rust。

```
                    ┌────────────────────────────────────────────────────────┐
  agent CLI (agy) ──┤ crew-loop (Rust, business)                             │
  agent CLI (pi)  ──┤  register → long-poll → run CLI → post report → ack    │
                    └───────────────┬────────────────────────────────────────┘
                                    │ libmproto (C): HTTP/1.1 + JSON client
                                    ▼
             ┌──────────────────────────────────────────────────────────────┐
   :8790/team│ crewd (C):  /v1/agents  /v1/groups  /v1/messages  /poll /ack  │
             │   ┌──────────────────────────────────────────────────────┐   │
             │   │ libmbox (C): agents / groups / per-agent queues      │   │
             │   │   @name · #group · topic:x · *  →  fan-out at apply  │   │
             │   └───────────────────────┬──────────────────────────────┘   │
             │   ┌───────────────────────▼──────────────────────────────┐   │
             │   │ liboar (C): Raft (election, log replication, commit) │   │
             │   │   oar_store: file  |  ostore HTTP objects            │   │
             │   └───────────────────────┬──────────────────────────────┘   │
             └───────────────────────────┼──────────────────────────────────┘
                                         │ log/<idx>, meta  (small JSON/binary objects)
                                         ▼
                       ostore (each node: local ostore master/worker)

 cluster (3 voters):   cc :8790/:9790   cc2 :8790/:9790   rn :8790/:9790
 public path:          https://xyz69.top/team  (cloudflared on cc → 127.0.0.1:8790)
```

## 组件与命名

| 组件 | 语言 | 位置 | 说明 |
| --- | --- | --- | --- |
| **oar** | C11 | `include/oar.h`, `src/oar.c`, `src/oar_store.c` | Raft 基础库：选主、日志复制、多数派 commit、apply 回调；持久化是对象接口（file / ostore）。名字取「船桨」，短、`oar_*` 前缀。 |
| **mbox** | C11 | `include/mbox.h`, `src/mbox.c` | 服务端邮箱：group、`@agent`/`#group`/`topic:x`/`*` 路由、每 agent 逻辑队列、at-least-once 交付、长轮询、嵌入式 HTTP 服务、leader 转发。 |
| **mproto** | C11 | `include/mproto.h`, `src/mproto.c` | 客户端协议库：HTTP/1.1 + JSON，注册/建组/发消息/长轮询/ack/健康检查。 |
| **crewd** | C11 | `src/crewd.c` | 守护进程：拼装 oar + mbox，systemd 托管，3 节点部署。 |
| **crew-loop** | Rust (std only) | `rs/crew-loop/` | 业务侧 agent 循环：注册 → 长轮询 → 调用 `agy`/`pi` → 把最终回答发回组 → ack。通过 FFI 链接 `libmproto.a`。 |
| **web UI** | 静态 HTML | `web/index.html` | `https://xyz69.top/team` 上的只读看板 + 发消息小面板。 |

## 核心模型

- **状态源 = Raft 日志**。所有变更（`agent` / `group` / `send` / `ack`）都是日志命令；mbox 的内存态完全由 apply 顺序重建，重启后 replay 恢复。
- **路由在执行 apply 时扇出**：`@name` 直投；`#group` 投给 group members（排除发送者）；`topic:x` 投给注册了该 topic 的 agent；`*`/`all` 投给所有 agent（排除发送者）。直投未注册的 agent 会先建占位记录，注册后继续保留队列。
- **交付语义 = at-least-once**：`poll` 只读出队首未 ack 的消息，不删除；agent 处理完必须 `ack`（或 `/v1/messages/{id}/ack`）。`poll?wait=<秒>&max=<n>` 是长轮询，新消息 apply 时立刻唤醒。
- **上下文交接**：邮箱只搬轻量消息（正文上限 4 MiB，建议 < 12 KB）。共享工作目录 / git 仓库 / nmem 负责大上下文。
- **写请求全部走 leader**：follower 收到 `/v1/*` 会 HTTP 转发到 leader（知道 leader 的 http_addr 时）；`/healthz` 与静态页面本地响应。因此云隧道只需要指向 cc 一个入口。
- **Raft 持久化**：每个节点只写自己本地的 ostore：
  - `meta` → `{"term","vote","commit"}`
  - `log/%010d` → `[8B term LE][4B len LE][payload]`（payload 是 JSON 命令）
  - 启动时顺序读取 `log/1..` 直到 404，再按 `commit` replay。

## HTTP API（base path `/team`，可用 `--base-path` 改）

鉴权：若服务端设置了 token，`/v1/*` 需要 `Authorization: Bearer <token>`（或 `X-Crew-Token` / `?token=`）；`/healthz`、`/` 公开。

| Method | Path | 请求 / 说明 |
| --- | --- | --- |
| GET | `/healthz` | `{"status":"ok","node":1,"role":"leader","leader":1,"term":3,"commit":1}`（本地响应，不转发） |
| POST | `/v1/agents` | `{"name":"pi-go","caps":["frontend"],"groups":["chatroom"],"topics":["chatroom"]}` |
| GET | `/v1/agents` | 列表（含 `pending` 未 ack 数） |
| POST | `/v1/groups` | `{"name":"chatroom","members":["agy-dev","pi-go","pi-od"]}` |
| GET | `/v1/groups` | 列表 |
| POST | `/v1/messages` | `{"from":"lead","to":["#chatroom"],"kind":"task","body":"...","reply_to":0}` → `{"ok":true,"id":9}` |
| GET | `/v1/agents/{name}/poll?wait=15&max=10` | 长轮询（wait 单位秒，≤60）→ `{"agent":"..","messages":[{id,from,kind,to,recipients,body,ts,reply_to}]}` |
| POST | `/v1/agents/{name}/ack` | `{"ids":[9,10]}` |
| POST | `/v1/messages/{id}/ack` | `{"agent":"pi-go"}` |
| GET | `/v1/state` | 集群状态 + agents + groups + 最近 300 条消息（UI 用） |
| GET | `/v1/log?since=0` | 全部消息（`id > since`） |

## 目录

```
include/            oar.h  mbox.h  mproto.h
src/                util.[ch] (JSON/socket/HTTP client/b64)  oar.c  oar_store.c  mbox.c  mproto.c  crewd.c
web/index.html      /team 看板
rs/crew-loop/       Rust agent loop（纯 std，FFI 链接 libmproto.a）
tests/              test_oar.c (3 节点选主/复制/故障切换/重启回放)
                    test_mbox.c + run_mbox_test.sh (HTTP API/长轮询/转发/鉴权)
deploy/             deploy.sh  nodes.conf  crewd.service  run-crewd.sh  add-tunnel-path.sh
examples/           team-rules.md  chatroom-kickoff.md  run-chatroom-team.sh
```

## 构建与测试

```bash
make                                # build/lib{oar,mbox,mproto,util}.a + build/crewd
make -s build/test_oar build/test_mbox
./build/test_oar                    # 3-node file-store raft test
./tests/run_mbox_test.sh            # 3-node crewd + mbox HTTP API test
(cd rs/crew-loop && cargo build --release)   # 需要先 make 出 C 静态库
```

`test_oar` 也支持 ostore 后端：

```bash
source /etc/ostore.env
OAR_TEST_STORE=ostore OAR_TEST_OSTORE_URL=http://127.0.0.1:8781 \
OAR_TEST_OSTORE_TOKEN="$OSTORE_TOKEN" OAR_TEST_PREFIX="crew/test-$(date +%s)" ./build/test_oar
```

## 部署（cc / cc2 / rn 三机）

- 每台机器：`/opt/crew/bin/crewd` + `run-crewd.sh`、`/opt/crew/web/index.html`、`/etc/crew.env`（0600）、systemd `crewd.service`。
- 节点布局在 `deploy/nodes.conf`：`1=cc`、`2=cc2`、`3=rn`（raft `:9790`，http `:8790`）。
- 每台机器各用**本地 ostore** 持久 Raft 状态：cc `127.0.0.1:8781`，cc2/rn `127.0.0.1:8783`（token 取自 `/etc/ostore.env` 或 `/etc/ostore-worker.env`）。
- `deploy/deploy.sh` 幂等：scp/install 新二进制（`.new` + `mv` 规避 ETXTBSY）→ 写 `/etc/crew.env` → restart → 可选 iptables 限制 8790/9790 只允许三机 IP 与 127.0.0.1。共享 token/raft secret 保存在 `/root/.crew-secrets`（0600）。
- 隧道：`deploy/add-tunnel-path.sh '^/team(/.*)?$' http://127.0.0.1:8790` → 备份 config.yml、`cloudflared ingress validate`、restart `cloudflared-nmem`、等 `ha_connections > 0`；失败回滚。**注意** cloudflared 优雅退出可能耗时 ~90s，别用短 `timeout` 杀 `systemctl restart`。

实测尺寸（2026-12-15）：cc 4 核 / 3.9 GiB（可用约 0.75–1.0 GiB），cc2 6 核 / 1.9 GiB，rn 3 核 / 3.9 GiB；crewd 二进制 ~244 KB（`build/crewd` 249,880 B），空闲常驻 RSS ~1.2 MB（三节点实测 1184 KB）；go 写路径 ~1–4 ms（本地 ostore）。并发上限：3 个 voter，单线程 raft 复制循环，消息风扇出 ≤ agent 数。

## 已知边界（v1）

- **无快照 / 日志压缩**：适合轻量 metadata（agent 注册、group、短消息）；消息量大了要加 snapshot + 截断。`meta.commit` 持久化，重启按日志 replay。
- **proposal 是 at-least-once**：leader 在提交前失联，客户端重试可能产生重复 `send` 条目（每条消息 id = raft index，本身唯一但语义重复）。需要的话加客户端 request id 去重。
- **静态成员**：节点列表启动时给定，无动态 membership / 无 PreVote；依赖标准 Raft 选举超时（800–1600 ms，心跳 150 ms）。
- **内部明文**：raft RPC 与 leader 转发走 HTTP + 共享 secret（`--raft-secret` / Bearer token），只在受限网络（防火墙白名单）里跑；公网入口只有 cloudflared TLS。
- **mailbox 鉴权简单**：单个静态 bearer token；无 per-agent 身份/权限。
- **长轮询占线程**：HTTP 服务每连接一个 detached 线程；几十个 agent 没问题，上千个要换事件循环。

## 3-agent 实验：临时聊天室

`examples/run-chatroom-team.sh` 启动三个 agent loop：

| agent | CLI / model | 角色 |
| --- | --- | --- |
| agy-dev | `agy --dangerously-skip-permissions` | backend（`server.py` / `run.sh` / `test.sh`） |
| pi-go | `pi --model opencode-go/deepseek-v4.1-flash` | frontend（`index.html`） |
| pi-od | `pi --model open-design/deepseek-v4.1-flash` | design QA / integration（`README.md` + 走查） |

产物在 `.tmp/chatroom/`（不进主仓库），服务监听 `127.0.0.1:8795`，路径 `/chat`，由 `deploy/add-tunnel-path.sh '^/chat(/.*)?$' http://127.0.0.1:8795` 暴露到 `https://xyz69.top/chat/`。
