# ratom 待办

## 一、可选增强

1. **`ref` 节点消费**：视图拼装时按 `status`（`ok` / `pending` / `failed`）渲染 `base` 之前被跳过的区间；当前 `FileSession` 只认 `base` + `brief`。验收：`tests/file_session.rs` 补一条「`ref` 落在 `base` 之前被忽略、之后被渲染」的用例。指针：`DESIGN-SESSION.md` §4.4、§5.8、§十。

## 二、明确不做（记录备查，不是待办）

2. **零额外轮次的授权执行**：现为「重入式」——工具发请求、运行收尾、宿主补答复、模型下一轮重调。省掉这一轮需要内核提供 resume-execute。指针：`DESIGN.md` §2.5。
