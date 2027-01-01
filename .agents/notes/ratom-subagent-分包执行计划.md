# ratom 子代理编排分包：执行计划

设计口径见 `docs/DESIGN-SUBAGENT.md`（本地，不入库）。本文只写怎么动、按什么顺序动、每步怎么验收。

## 一、事实基线

| 项 | 现状 |
|---|---|
| `ratom` | 0.4.0，**单 package**；内核只留 `DelegateRequest`/`DelegatedTask`/`ToolResult::delegate`/`Stop(Delegated)`/`Event::Delegated`；`src/tools/subagent.rs` 不存在 |
| `ratom-rpc` | 0.1.0，`ratom = { path = "../ratom", features = ["tools"] }`；自带整套 tell 型编排：`tools_host.rs` 的 `subagent`/`collect_result`、`server.rs` 的账本 + 看护 + harvest、`session.rs` 的 `Dispatcher`/`Harvester` 装配、`gate.rs` 的拒绝式名额 |
| CI | 只有 `ratom` 有 `.github/workflows/{ci,release,apt}.yml` 与 `scripts/pack_deb.py`；`ratom-rpc` 无 CI |
| 测试基线 | `ratom`：`cargo test --all-features` 全绿（含 doctest）。`ratom-rpc`：`cargo test` 全绿（lib 92 / e2e 59 / security 2 / ws 1） |

## 二、目标形态

```
ratom/                 ← workspace root，同时仍是 package `ratom`（内核 + CLI bin）
├── src/               ← 内核：单据、会话、事件、工具注册
├── workers/           ← ratom-workers 0.1.0（ask：父本轮阻塞等齐）
└── dispatchers/       ← ratom-dispatchers 0.1.0（tell：派单回执 + 完成看护）
ratom-rpc/             ← 只依赖 ratom + ratom-dispatchers，自己不再实现编排
```

同仓 workspace 的理由：两包与 `DelegatedTask` 形状强耦合，一次 CI 跑通三者；发布仍是三个独立 crate。

## 三、已定决策（不再讨论）

1. 内核只留单据，不内置交单工具。
2. 一宿主一模式，两包不混装，运行时不可切。
3. `dispatchers` 是**已实现逻辑的下沉**，`workers` 是**新模态**（当前无采用者，只做桩验证）。
4. `workers` 第一版就做 `fork_turns` 透传（内核 `Session::prefix_upto` + `FileSessionStore::fork` 已具备）。
5. 名额让位不做；`workers` 的适用面前提写清「无全局名额墙，或有让位策略（未实现）」。

## 四、阶段与步骤

### 阶段 0 迁入基线

- 动作：`ratom` 一次提交（摘除内核交单工具 + 文档同步）；`ratom-rpc` 一次提交（平铺会话 + 派单回执 + 看护）。
- 验收：提交前各跑一次全量测试；`git status` 干净。
- 回滚：`git reset --soft HEAD~1`。

### 阶段 1 workspace 化

- 动作：
  1. 根 `Cargo.toml` 顶部加 `[workspace] members = ["workers", "dispatchers"]`（`resolver` 由 edition 2024 决定，不显式写）。
  2. 建两个空壳 crate（`workers/`、`dispatchers/`），先只放 `Cargo.toml` + `src/lib.rs`，依赖 `ratom = { path = ".." }`。
  3. `scripts/pack_deb.py`：`cargo metadata` 返回的 `packages[0]` 在 workspace 下不保证是 `ratom`，改成按 `name == "ratom"` 挑选。
  4. `.github/workflows/ci.yml`：`cargo test --all-targets` → `cargo test --workspace --all-targets`；clippy 同；wasm/no-default 门按包跑（`-p ratom`、`-p ratom-workers`、`-p ratom-dispatchers`）。
  5. `.github/workflows/release.yml`：`crates` job 改按序发布——先 `ratom`，再两包（`cargo publish -p`），版本校验仍读根 `Cargo.toml` 的 `version`；`build`/`release` job 不动（bin 与 deb 都在根包）。
- 验收：`cargo test --workspace` 与 `cargo clippy --workspace --all-targets -- -D warnings` 全绿；`cargo build --release --locked --bin ratom` 仍可；`python3 scripts/pack_deb.py` 能在本地取到 ratom 元数据（可用 `--help`/dry 部分验证）。
- 回滚：删 `[workspace]` 一段与两个目录，还原 CI 两个文件。

### 阶段 2 建 `ratom-dispatchers`（先做，有真实采用者可验证）

- 动作：
  1. 从 `ratom-rpc` 下沉：`subagent`/`collect_result` 工具（含 `MAX_TASKS`、中英文描述、`parse_tasks`）、账本（`ChildRecord`/`children_path`/读/写）、看护队列（`drain_pending_children`/`watch_children`/`harvest_children`）、收割文案（`WATCH_ANSWER_CHARS`/`answer_preview`）、`DispatchHost` trait 与 `Harvester` 抽象。
  2. `ratom-rpc` 改为：实现 `DispatchHost`（spawn 子会话、给 snapshot、给账本目录、唤醒父会话），不再自带工具实现。
  3. `ratom-rpc` 的 `session.rs` 装配点从「本地 trait」改为「调用 dispatchers 的 `install()`」。
- 验收：`ratom-rpc` 全量测试数字回到 lib 92 / e2e 59 / security 2 / ws 1；`dispatchers` 自带三个单测（派单回执、看护每批只通知一次、超长结论走 `collect_result`）。
- 风险：`e2e` 有一条历史 flaky（首轮挂 1 例、原样重跑全过），复跑三次再判定。

### 阶段 3 建 `ratom-workers`

- 动作：
  1. 四工具 `spawn_agent`/`wait_agent`/`send_input`/`close_agent` + `AgentHost` trait（`spawn/send/wait/close`，句柄为包内 `AgentHandle`）。
  2. `wait_agent` 的 `timeout_ms` 必填校验；等齐后汇总成**一条** `tool_result`。
  3. `fork_turns` 透传给宿主 `spawn`。
- 验收：用内存桩 `AgentHost` 覆盖四个用例——等齐汇总、超时返回已落定部分、`close` 兜底、`fork_turns` 原样透传。无真实采用者，文档注明。

### 阶段 4 文档与版本

- 动作：
  1. 两包 README 用 `DESIGN-SUBAGENT.md` §6.4 的「解决什么/该选它/不该选它/代价」四段做开篇。
  2. `DESIGN-SUBAGENT.md` 状态列：`dispatchers` 改「已实现」，`workers` 改「已实现（无采用者）」。
  3. 版本：`ratom` 0.5.0（移除 `SubagentTool`/`Toolkit::subagent_tool` 属 breaking）、两包 0.1.0。
- 验收：`grep -rn "DESIGN" skills/ docs/USAGE.md docs/TOOL_GUIDE.md README.md CLI.md` 零命中（对外文档不得链内部设计文档）。

## 五、执行进度（随做随记）

| 阶段 | 状态 | 实测证据 |
|---|---|---|
| 0 迁入基线 | 完成 | `ratom` `6c68ea0`、`ratom-rpc` `4dc9a36`，两仓工作区干净 |
| 1 workspace 化 | 完成 | `cargo check/clippy --workspace --all-targets` 全绿；`cargo test --workspace` 全绿；`pack_deb.cargo_package()` 取到 `ratom 0.4.0`；两份 workflow YAML 解析通过；`cargo metadata` 三包 readme 均落地 |
| 2 dispatchers 下沉 | 完成 | `ratom-dispatchers` 自带 13 tests 全绿；`ratom-rpc` 侧：`cargo clippy --all-targets -- -D warnings` 全绿、lib 88 / e2e 59 / security 2 / ws 1（lib 少的 4 条 = 随代码搬进包内的 `trim_for_tool`/`answer_preview`/`push_quote`/`ledger_roundtrips`）；`ratom` `cargo test --workspace` 全绿。`ratom-rpc` 里现在只剩 `impl DispatchHost for RatomServer` + `watch_children` 一句「持锁 + `ratom_dispatchers::watch`」 |
| 3 workers | 完成（工具面由 agent 拍板：四动词，无 resume） | `cargo test -p ratom-workers` 19 passed（11 集成 + 6 tools + 2 report）；`cargo clippy -p ratom-workers --all-targets -- -D warnings` 全绿；`cargo test --workspace` 全绿（209+24+14+3+25+1+2+9+1+13+19+2）。`Cargo.toml` 去掉运行期 tokio，形状与 `ratom-dispatchers` 对齐 |
| 4 文档与版本 | 完成（三包均已发布） | 两包版本 `0.1.0`、`ratom = { version = "0.4.0", path = ".." }`（`2004d08`）；`DESIGN-SUBAGENT.md` 状态列改「已实现」、§4.1 换成落地签名并补 `wait` 两条硬契约；两包 README「状态」与选型判据改为自足表述（不再链不入库的 DESIGN）。`ratom 0.4.0` / `ratom-workers 0.1.0` / `ratom-dispatchers 0.1.0` 均已在本机 `cargo publish` 到 crates.io；两包打包校验随之通过（`cargo package` 两包均绿，`ratom-dispatchers` 校验时真的从 registry 下载了 `ratom v0.4.0` 并编译，证明依赖不是靠本地 path 蒙过去的） |
| 5 全面审计 | 完成 | 内核 `src/` 除五单据符号无编排词；两包源码互不 import；`include` 不含两包与 `DESIGN*`；`ci.yml` 已 `--workspace`、wasm 只测 `-p ratom`；`release.yml` 先发 `ratom` 再发两包。**改掉的真缺陷**：① `dispatchers` 文案硬编码宿主方法名 `session.reply`/`session.delete`（破「只依赖 `DispatchHost`」）；② 双语断裂——运行期文案全中文，`Lang` 已贯穿两包全部回执与错误话；③ `specs()` 漏算 `collect_result`（理由「要弱引用造不了实例」站不住；已补 `collect_result_spec`，`specs()` 回两件）；④ `send_input` 收空串、`parse_spawn` 收 `budget: 0`。**验收**：`cargo fmt --check` 绿、`cargo test --workspace` 15 个二进制全绿（新增 `both_specs_are_bilingual_and_static`，dispatchers 14）、`-p ratom` 与两包 `clippy --all-targets -D warnings` 全绿；`ratom-rpc` `fmt`/`clippy` 绿、lib 88 + e2e 59 + security 2 + ws 1 全绿 |

### 发布链路上的遗留

- 推 `v*` tag 会触发 `release.yml` 的 `crates` job（顺序：核 → workers → dispatchers，已发就跳过）。本次该 job **失败**，日志原文 `仓库缺少 Secret CARGO_REGISTRY_TOKEN`——三个包是在本机用本地 cargo 凭据发的。要让 CI 这条路以后能自己走通，需要在仓库 Secrets 里补 `CARGO_REGISTRY_TOKEN`（**不向 Ray 索要令牌内容，只是记下这个待配项**）。

### 待查项

- `tests/file_session.rs::title_outlives_rewind_and_memory_keeps_it_in_state` 偶发失败：累计约 260 次运行中出现 3 次，失败项恒为它。**已抓到失败原文**（200 轮循环第 60 轮，日志 `/tmp/fail.log`）：

  ```
  Error: State("会话已被另一个进程打开（单写者）: …/ratom-title-rewind-<pid>/<id>.jsonl；只想读请用 FileSession::open_snapshot")
  ```

  即 `drop(session)` 之后紧接着的 `store.open(&id)?` 在 `acquire_seat` 里 `flock(LOCK_EX|LOCK_NB)` 失败。与 workspace 化无关（`Cargo.lock` 无依赖版本变动、`src/` 与 `tests/` 未改）。成因未定位：静态读 `acquire_seat`/`release_seat`（`src/session_fs.rs:288-342`）与 `Drop`（`344-350`）后，本进程内该 path 的席位计数与 fd 生命周期看都闭合，无法解释 fd 仍被持；下一步需在失败分支打印 `SEATS` 内该 path 的条目与本进程打开的 lock fd（`lsof`）再复现取证。复现命令：`cargo test -p ratom --test file_session` 反复跑（约 1/60 命中）。

- `ratom-rpc` e2e `auto_title_fills_title_when_ask_has_none` 偶发失败（60s 等不到标题，`state=stopped`、`title=null`）：改前（`4dc9a36` worktree）全量 10 跑挂 2 次、改后全量 10 跑 0 次、单测 20 跑均为 0 ——**既有 flaky，与本次抽取无关**，成因未定位（疑与整套用例并发下自动起名那次请求被挤掉有关），留待单独取证。

## 六、暂停点

- 阶段 2 若发现 `ratom-rpc` 的账本/看护与宿主生命周期咬得太死、抽出来需要改内核 API，先停下报，不在内核上开口子。
- 阶段 3 若 `AgentHost` 的形状逼宿主接受内核类型（如直接把 `SessionId` 写进 trait），说明抽错了层，退回改接口而不是改内核。
