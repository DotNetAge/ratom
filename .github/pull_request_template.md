## 改动说明

<!-- 这个 PR 解决了什么问题？为什么要这样改？ -->

## 关联 issue

<!-- Closes #123 -->

## 改动类型

- [ ] 修复 bug
- [ ] 新功能
- [ ] 文档
- [ ] 重构 / 性能
- [ ] 构建 / CI / 发布
- [ ] 破坏性变更（请说明迁移方式）

## 验证

<!-- 写清你跑了哪些检查、如何验证的。 -->

- [ ] `cargo fmt --check`
- [ ] `cargo test --all-targets`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo check --target wasm32-unknown-unknown --lib`
- [ ] 涉及 feature / 传输 / 依赖时：`--no-default-features` 检查已跑

## 检查清单

- [ ] 已阅读 `AGENTS.md`，改动符合其中的约定
- [ ] 公开 API / 文案 / 默认值 / 事件顺序有变动时，已按约定同步文档与示例
- [ ] 新增或修改的文档与相邻文件语种、口吻一致
- [ ] 无安全漏洞引入（无 `unwrap()`、越界索引、命令注入、路径穿越等）
