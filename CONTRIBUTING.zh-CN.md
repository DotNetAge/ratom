# 为 ratom 贡献代码

[English](CONTRIBUTING.md)

感谢你愿意参与 ratom。这份指南说明如何提 issue、如何改代码、以及 PR 要满足哪些门禁。参与本项目即表示你同意遵守 [行为准则](CODE_OF_CONDUCT.zh-CN.md)。

## 开始之前

- 小修（文档错字、注释、测试补充）可以直接开 PR。
- 其余改动请先开 issue 讨论，说明要解决的问题与预期行为，再动手。这能避免大方向不一致导致的返工。
- 安全漏洞不要走公开 issue，请按 [安全政策](SECURITY.zh-CN.md) 私下报告。

## 本地开发

要求 Rust 1.88 及以上（项目 MSRV），版本号以 `Cargo.toml` 的 `rust-version` 为准。

```bash
git clone https://github.com/DotNetAge/ratom
cd ratom
cargo test
```

提交前，下面几条命令必须全部通过（与 `.github/workflows/ci.yml` 一致）：

```bash
cargo fmt --check
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo check --target wasm32-unknown-unknown --lib
```

改动涉及 feature 门控、传输层或依赖清单时，再追加：

```bash
cargo clippy --all-targets --no-default-features -- -D warnings
cargo check --target wasm32-unknown-unknown --lib --no-default-features
```

真实端点联调通过 `RATOM_BASE_URL` 显式开启，默认测试不触网。

## 编码约定

仓库内的 `AGENTS.md` 是全部工程约定的权威来源，动代码前请先读它，尤其是：

- 内核职责与设计红线（第 2 节）
- 固定文案与默认值（第 3 节）
- 工具与钩子的行为契约（第 4、5 节）
- 每次改动必跑的门禁（第 7 节）

几条高频规则：

- 不引入 `unwrap()`、越界索引、除零或 panic；模型传入的参数一律视为不可信输入。
- 工具失败用 `Err`，并给出可执行的下一步指引。
- 改公开 API、文案、默认值或事件顺序时，按 `src/` → 测试 → `DESIGN.md` → 各指南 → 技能 → 示例 → README 的顺序同步。
- 中文是 `docs/`、`CLI.md` 与提交信息的工作语言。README 为中英双语（`README.md` 英文、`README.zh-CN.md` 中文），两边需同步；GitHub 社区文件同样默认英文，中文版以 `.zh-CN.md` 并列存放。

## 提交信息

采用 Conventional Commits 风格，描述用中文：

```
feat(cli): 支持 -h/--help 与 -V/--version
fix(tools): 修正 grep 的行号偏移
docs(readme): 补充 APT 源说明
chore(release): v0.2.3
```

- 破坏性变更在类型后加 `!`，例如 `refactor!: 全品牌改名`。
- 正文说明「为什么改」以及验证方式，而不只是罗列改了哪些文件。

## Pull Request

- 一个 PR 只做一件事，标题与提交信息保持同样的风格。
- 按 `.github/pull_request_template.md` 的清单勾选，写清改动目的、影响范围与验证结果。
- 相关 issue 用 `Closes #编号` 关联。
- 合并前 CI 必须全绿，评审意见须全部处理或说明原因。

## 文档与技能

- 修改 `docs/` 下的指南或 `skills/ratom-*` 技能时，两处需保持同步，相关索引与示例一并更新。
- README 遵循「首屏」定位：只陈述能力与事实，详细参考表放 `docs/USAGE.md`。

## 许可

本项目使用 MIT 许可证。你的贡献将以同一许可证发布。
