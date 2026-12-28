# 技能与随包指南会随代码重构静默漂移

`Session` 成为驱动者、`FileSession` 收进核心库、`SessionStatus` 落地这几步做完后，`skills/` 六套技能与 `docs/USAGE.md`、`TOOL_GUIDE.md`、`HOOK_GUIDE.md` 里仍留着旧口径：

- 「内核不内置 `FileSession`，自己写一版」——与 `src/session_fs.rs` 相反；
- 「内核没有 `subagent` / `collect_results`」——`Toolkit::subagent_tool` 已在；
- 问人示例仍用 `out.messages()` + `Agent::resume(history)`——带会话时现行形状是 `session.admit(..)` + `resume(session.load()?)`；
- 工具执行写成「一律串行」——连续只读工具早已并发；
- 钩子只讲挂在 `Agent` 上——带会话时装配者归 `Session`；
- 大量「相关文档」指向 `docs/DESIGN*.md`——那些文件被 gitignore、不入库、不进包，对外读者全是死链。

## 下次我看到「改了公开 API 或会话语义」，我将

按顺序落地，缺一即失败：

1. `src/` + 测试；
2. `AGENTS.md` 军规（新不变量）；
3. `README.md` / `README.zh-CN.md` 首屏与章节；
4. `docs/USAGE.md` / `TOOL_GUIDE.md` / `HOOK_GUIDE.md`；
5. `skills/ratom-{usage,hook-dev,tool-dev}{,-zh}` 的 SKILL.md 与 references（中英同步，示例保持短）；
6. `examples/`。

并在交活前跑两条机械审计：

- `grep -rn "DESIGN" skills/ docs/USAGE.md docs/TOOL_GUIDE.md docs/HOOK_GUIDE.md README.md CLI.md` 必须 0 命中（内部设计文档不得出现在对外文档链接里）；
- `grep -rn "不内置\|not built in\|has no \"subagent\"\|串行执行工具\|execute tools serially" skills/` 必须 0 命中或人工确认语义仍成立。

判断「偏不偏差」的唯一基准是 `src/`，不是文档之间互相自证。
