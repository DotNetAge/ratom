# ratom 待办

## 一、可选增强

1. **零额外轮次的授权执行**：现为「重入式」——工具发请求、运行收尾、宿主补答复、模型下一轮重调。若将来想省掉那一轮，需要内核提供 resume-execute 能力（宿主批准后由内核用原参数执行并按真实结果续跑）。当前明确不做，指针：`DESIGN.md` §5.3。

## 二、会话驱动改造与委派通路

2. 实施项只有一处登记：`docs/DESIGN-SESSION.md` §十 与 `docs/DESIGN-TOOLS.md` §十二，一行一条，完成即删。
3. 军规同步（`AGENTS.md` §2 / §3、`HOOK_GUIDE.md`、`USAGE.md`、`README`、`CLI.md`）属于上述任务的一部分，不在此重复登记。
