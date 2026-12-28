# 浏览器示例仿 PageAgent：内核给循环，示例层给 DOM 工具与面板

- 识别信号：改动或审查 `examples/browser/`；有人提出「ratom 已经实现了 page-agent 的功能，把界面做成 PageAgent 那样」；或在 wasm 示例里新增页面操作工具 / 悬浮面板。
- 结论：ratom 内核提供的是 ReAct 循环、流式事件、工具协议、问人（`Outcome::Stopped{request}`）与取消（`Cancel`），**没有**页面操作工具；浏览器示例要成为页内 GUI Agent，DOM 工具与面板必须在示例层实现（`src/tools.rs`、`src/ui.rs`、`index.html`），不扩张内核公开 API。
- PageAgent 面板（alibaba/page-agent，MIT）视觉事实：固定定位 `bottom: 100px; left: 50%; width: 360px; height: 40px`；渐变光晕 `#39b6ff → #bd45fb`（blur 16px 双向动画）；40px 深色玻璃状态栏（`#00000080` + 白色描边）；展开后上方历史区（`#02001480`，`max-height: min(500px, calc(100vh - 200px - 40px))`）、下方 48px 输入区（`#bababa33`）；卡片左侧色条区分类型（默认蓝、input/output/completed 绿、error 红、observation 紫、question 橙、done-success/done-error 强底色）；状态圆点随状态变色（thinking 蓝、tool_executing 紫、completed 绿、error 红）。类名在示例里统一加 `rp-` 前缀。
- 实现要点：
  - 面板逻辑用 index.html 内联 JS 封装成 `window.RatomPanel.*`；Rust 通过 `#[wasm_bindgen(js_namespace = ["window", "RatomPanel"])]` 调用（字符串参数、返回 u32 卡片 id），用户提交/停止/清空通过 `onSubmit/onStop/onReset` 回传 wasm 导出函数，避免在 Rust 里拼 DOM。
  - 示例工具的 `async fn execute` 不跨 await：全部 DOM 操作放在同步函数里，否则 web-sys 句柄让 future 不满足 `async_trait` 的 `Send`；`impl Tool` 必须加 `#[ratom::async_trait]`。
  - 多轮历史：首轮 `Agent::ask(q).system(...)`，成功后 `history = out.messages()`；后续先 `history.push(Message::user(q))` 再 `Agent::resume(history)`；问人路径把 `messages` 存为 history，回答时 `push(Message::tool(&req.tool_call_id, ExternalReply::answer(x).as_tool_text(lang)))` 再 resume；失败/取消/无请求的 Stopped 不写入 history。`.echo_reasoning(false)` 避免严格端点拒绝回传推理。
  - 双语（默认英文）：`index.html` 头部解析 `?lang=zh` 写 `<html lang>`，Rust `start()` 读取它存入 `AppState.lang`（`Lang` 默认 `En`）；界面静态文案用内联 `TEXT` 字典配 `data-i18n` / `data-i18n-attr` / `data-i18n-html` 填充，面板占位符与 tooltip 也走字典；模型面语言由同一个 `Lang` 驱动——`build_agent` 只在中文时调 `.use_zh()`，`as_tool_text(lang)`、工具 `description/parameters`、结果回执、快照标签、错误引导全部按 `lang` 二选一。页面切换语言走整页重载（`?lang=en` / `?lang=zh` 链接），避免重绘历史卡片与任务数据。
  - 事件映射：`ContentDelta` 每轮一张 🤖 卡片，`LoopEnd` 时把当前答案卡片存为 `last_answer_card`（`FinalAnswer` 随后到达，用它落款为 done-success）；最终文本为空时保留流式文本，仍为空才显示提示。工具开始/结束各一张 🔨 卡片（结果截断 240 字符展示）。`NeedsInput` 渲染 ❓ 卡片并切输入框占位符为回答提示。
  - 快照：先清旧 `data-ratom-idx`，再扫交互选择器，再扫 `body *` 的 `cursor:pointer` 元素（跳过含交互子节点的容器），跳过 `[data-ratom-ignore]` 子树（面板、设置区、说明区），文本摘要同样跳过忽略子树；编号每轮重排。
  - 工具错误一律经 `ratom::tools::error::{guide,guide_short,missing_param,invalid_value}` 构造三段式引导，参数经 `tools::args::normalize_args` 归一化；界面错误用 `friendly_error` 翻成人话，不把 HTTP 报文甩给用户。
  - 验证：本地 Ollama `qwen3.5:2b` 实测工具调用与流式可用但单轮 40~60s 且可能出现空最终答案；确定性回归用脚本化 SSE 假端点（可覆盖多工具同轮、ask_user 续跑、慢流取消、HTTP 500，中英文剧本各一套）。Chrome headless 需 `--no-sandbox --in-process-gpu` 才能在受限环境启动；Ollama 对 localhost 源默认返回 CORS 头。README 双语运行截图用假端点跑完整任务链后 CDP `Page.captureScreenshot`（2x）截取：`docs/browser-demo.en.png`（英文，嵌入 `README.md`）、`docs/browser-demo.png`（中文，嵌入 `README.zh-CN.md`）。
- 下次我看到「给浏览器示例加页面工具或改面板交互」，我将先把「内核能力（循环/事件/问人/取消）」与「示例层（DOM 工具 + UI 桥接）」分开落地，沿用 `rp-` 面板与 `window.RatomPanel` 桥接，并用脚本化 SSE 假端点做回归、真实模型只做冒烟。
- 指针：`examples/browser/src/lib.rs`、`examples/browser/src/tools.rs`、`examples/browser/src/ui.rs`、`examples/browser/index.html`、`docs/USAGE.md` §十六 / §十九、`docs/browser-demo.en.png`、`docs/browser-demo.png`。

## 一行挂载：把页内助手抽成前端静态入口

- 识别信号：用户问「写网页的人是不是能简单用」「网页上是不是写 Rust」「只用少量代码植入页面」。
- 结论：内核无需改动；把面板 DOM/CSS 与默认页面工具一次性构建为静态文件，前端用 `import { mount } from './inpage.js'; await mount({ baseUrl, model })` 植入，宿主页面不写 Rust、不改 HTML 结构。若加业务工具，由 `mount({ tools })` 注册 JS 工具，不重建 wasm。
- 实现要点：
  - `examples/browser/inpage.css` 与 `inpage.js` 从演示页抽出；`inpage.js` 用 `new URL('./inpage.css', import.meta.url)` 注入样式表，注入 `data-ratom-ignore` 面板 DOM，暴露 `window.RatomPanel.*` 给 Rust 驱动；`mount()` 动态导入 `./pkg/ratom_browser_demo.js`，注意 `wasm-bindgen --target web` 的 `init` 是默认导出（`mod.default`），不是命名导出 `mod.init`。
  - Rust 侧 `lib.rs` 新增 `#[wasm_bindgen] configure(config_json)`，用 `KitConfig`（serde `rename_all = "camelCase"`、字段全 `Option`）做增量合并，覆盖 `baseUrl`/`apiKey`/`model`/`lang`/`systemPrompt`/`tools`；不再读固定 id 的输入框。默认 `SYSTEM_PROMPT` 改为通用页内助手，任务清单专属提示由演示页通过 `systemPrompt` 传入。
  - `src/js_tool.rs` 用 `JsTool` 实现内核 `Tool` trait：从 `mount({ tools })` 声明读取双语 description/parameters，执行时调 `window.RatomPanel.invokeTool(name, argsJson)`，支持同步字符串与 Promise<string>；`JsFuture` 的 `!Send` 用 `SendFuture` 标记（wasm32 单线程，与内核 `transport::wasm` 同法），错误经 `tools::error::guide` 三段式回传模型。
  - `index.html` 删除面板 CSS/DOM/桥接脚本，只剩演示任务清单与 `mount()` 调用；设置区通过 `input` 事件调 `assistant.configure(...)`。增量 `configure` 不得清空已注册的 JS 工具，因此只在 `opts.tools !== undefined` 时向 Rust 传 `tools`。
  - 验证：headless Chrome 上单独用最小宿主页（`<h1>` + `import { mount }` + 一个 JS 工具 `ping_page`）跑通模型调用 JS 工具并流式回答；同时回归中英文默认工具链、问人续跑、HTTP 500、错误状态栏省略号截断。`pkg/` 仍不入库，前端分发时把 `inpage.js`/`inpage.css`/`pkg/` 放同目录。
- 下次我看到「让 wasm 示例变成前端可直接接入的 SDK / 减少宿主接入代码」，我将把面板与默认工具留在示例层做静态包入口，用 `mount(config)` + 增量 `configure` + `JsTool` 桥接 JS 工具，不向内核扩张 API，并用最小宿主页验证「一行挂载」真的成立。
- 指针：`examples/browser/inpage.js`、`examples/browser/inpage.css`、`examples/browser/src/js_tool.rs`、`examples/browser/src/lib.rs`、`examples/browser/README.md`、`examples/browser/README.zh-CN.md`。

## 静态 npm 包分发：开箱即用的载体

- 识别信号：用户问「把 inpage 嵌入主包会不会更好、用户就能开箱即用」。
- 结论：不把静态资源塞进 ratom 主 crate。Cargo 包不是网页分发渠道（native 用户下载后仍需拷文件与托管），wasm 约 761 KB 会随每个 crate 版本产生重编与版本耦合，且会模糊「内核只做 ReAct 编排」的边界。开箱即用的卡点是成品分发位置：独立静态 npm 包 `@dotnetage/ratom-inpage`，与 ratom crate 独立发版。
- 实现要点：
  - `examples/browser/package.json` 定义 `@dotnetage/ratom-inpage`（`type: module`、`exports`、`files` 只含 `inpage.js`/`inpage.css`/`inpage.d.ts`/`pkg/*`/两份 README），`inpage.css` 与 `pkg/` 保持与 `inpage.js` 同目录，故包内相对 `new URL('./inpage.css', import.meta.url)` 与动态 `import('./pkg/ratom_browser_demo.js')` 无需改写，既支持打包器按包名导入，也支持无打包器从 `node_modules` 相对导入。
  - `scripts/pack_inpage.py` 一键 `cargo build --target wasm32-unknown-unknown --release --lib`（示例 crate 的 wasm 在 `examples/browser/target/` 而非根 target）+ `wasm-bindgen --target web` + `npm pack --pack-destination dist`，并检查 `files` 列出的文件都齐全；`.gitignore` 忽略 `/dist`。
  - 验证：`npm install dist/dotnetage-ratom-inpage-0.2.2.tgz` 到临时宿主页，浏览器直接 `import { mount } from './node_modules/@dotnetage/ratom-inpage/inpage.js'`，中文面板、包内 CSS 注入与 JS 工具 `ping_page` 全链路通过。
- 下次我看到「让 wasm 示例分发给用户 / 讨论是否并入主 crate」，我将保持内核与静态包分离，用 `scripts/pack_inpage.py` 产出带预编译 wasm 的独立静态包，并用 `npm install <tgz>` + 无打包器相对导入做端到端验证。
- 指针：`examples/browser/package.json`、`examples/browser/inpage.d.ts`、`scripts/pack_inpage.py`、`dist/`。

## 升格为同级独立项目 ratom-inpage

- 识别信号：用户提出「做成 ratom-agent 独立项目会不会更好」，并指定「升格为 ratom-inpage，与 ratom 同父目录」。
- 结论：把 `ratom/examples/browser/` 整体迁到 `/Users/ray/workspaces/ai-ecosystem/ratom-inpage/`，与 `ratom/` 同级。项目身份、crate 名、wasm 产物名、npm 包版本与构建脚本全部独立；`Cargo.toml` 依赖改为 `ratom = { path = "../ratom" }`，保留同仓原子迭代，未来拆独立仓库只需换依赖来源。
- 实现要点：
  - crate `ratom-inpage` 0.2.2，wasm 产物统一为 `ratom_inpage`（`--out-name ratom_inpage`），同步替换 `inpage.js` 的动态 import、`package.json` 的 `files`、`scripts/pack_inpage.py`、`src/lib.rs` 顶部文档与两份 README；`.cargo/config.toml` 的 `getrandom_backend="wasm_js"` 必须一起迁移。
  - `ratom-inpage/scripts/pack_inpage.py` 以脚本上级目录为项目根（不再有 `examples/browser` 子目录）；`ratom-inpage/.gitignore` 忽略 `target/`、`pkg/`、`dist/`、`Cargo.lock`、`__pycache__/`。
  - `ratom` 主仓库删除 `examples/browser/`、`scripts/pack_inpage.py` 与失效的 CI `browser-example` job；README 与 `docs/USAGE.md` 改为指向 `../ratom-inpage/`，主 README 截图保留 `docs/browser-demo*.png` 副本以免单独分发时断链，`ratom-inpage/docs/` 另存一份供其 README 引用。
  - 验证：`cd ../ratom-inpage && python3 scripts/pack_inpage.py` 产出 `dist/ratom-inpage-0.2.2.tgz`（234 KB，10 文件）；headless Chrome 跑通新项目演示页中英文工具链与 `npm install <tgz>` 后的独立宿主页（中文面板 + JS 工具）；两项目的 fmt/clippy/wasm check 与主仓库 test 全绿。
- 包名与打包产物均不带 scope 前缀：最终 npm 包名为 `ratom-inpage`，产物为 `dist/ratom-inpage-0.2.2.tgz`。`scripts/pack_inpage.py` 静默捕获 `npm pack --silent` 的输出，并把新生成的 tarball 规范化为 `<包名最后一段>-<版本>.tgz`；两份项目 README 与主仓库 README 的安装、import 语句统一使用 `ratom-inpage`。
- 下次我看到「维护页内助手的目录、构建或发版」，我将以 `../ratom-inpage/` 为唯一源，不再改 `ratom/examples/browser/`；产出物文件名只取包名最后一段，不带 scope 前缀；独立 CI/Release 待该项目建独立仓库后配置。
- 指针：`../ratom-inpage/`、`../ratom-inpage/scripts/pack_inpage.py`、`../ratom-inpage/README.md`、`README.md` WebAssembly 段、`docs/USAGE.md` §十六 / §十九。

## ratom-inpage 独立 GitHub 仓库与 CI

- 识别信号：用户要求「在 github.com/DotNetAge 上建 ratom-inpage 仓并将项目推上去，把构建、生成与 npm 发布放入 CI」，并拍板 Public、打 `v*` tag 自动发布。
- 实现要点：
  - `Cargo.toml` 依赖从 `path = "../ratom"` 改为 `ratom = "0.2.2"`（crates.io 已发布且与 GitHub `DotNetAge/ratom` main 一致），独立仓库可自足构建；`Cargo.lock` 入库以保证 CI 可复现。
  - `scripts/pack_inpage.py` 改用 `npm pack --json` 解析实际产出文件名，再规范化为 `ratom-inpage-<version>.tgz`；原集合差分法在目标文件已存在时会误报「produced no tarball」。
  - `.github/actions/build-inpage/action.yml` 复合动作：从 `Cargo.lock` 解析 wasm-bindgen 版本并用 `taiki-e/install-action@v2` 安装同版本 CLI，依次跑 fmt、clippy、check、`pack_inpage.py` 与产物名断言。CI 在 push/PR 构建并上传 artifact；Release 在 `v*` tag 或手动触发时构建、生成 SHA256SUMS、创建 GitHub Release 并附带 tgz。
  - `npm-publish` job 仅在 `refs/tags/v*` 触发，先校验 tag 与 package.json 版本一致、查 `npm view` 跳过已发布版本，再用 `NODE_AUTH_TOKEN: secrets.NPM_TOKEN` 与 `--provenance --access public` 发布。创建 Release 的 job 必须有 `actions/checkout@v5`，否则 `gh release create` 报 `not a git repository`。
  - 主仓库 README 与 `docs/USAGE.md` 中指向 `../ratom-inpage/` 的链接改为 `https://github.com/DotNetAge/ratom-inpage`。
- 下次我看到「ratom-inpage 的 CI、发版或 npm 发布失败」，我将先确认 `NPM_TOKEN` secret 是否存在，再看 tag 与 `package.json` 版本是否一致；npm 发布需先在仓库 Settings > Secrets 添加令牌，打 `v*` tag 才会触发。
- 指针：`https://github.com/DotNetAge/ratom-inpage`、`.github/actions/build-inpage/action.yml`、`.github/workflows/ci.yml`、`.github/workflows/release.yml`。

## README 面向读者的场景化改写

- 识别信号：用户指出「读者觉得很厉害，但不知道怎么用」，并要求对外文案不提及 PageAgent。
- 规则：对外 README / USAGE 只以自身能力与用法表述，不做外部项目风格类比；内部 notes 可保留参考来源。
- 实现：`ratom-inpage` 两份 README 中英同步新增场景章节（表单与多步流程、后台/ERP 副驾驶、页面业务工具、敏感操作确认、语音与无障碍输入、运行时切换、轻量流程检查）与生产注意（密钥代理、CORS、CSP、单文档作用域、语义化 HTML 与提示词注入），全部示例只用 `mount/ask/configure/tools/systemPrompt` 与浏览器原生 API。
- 下次我看到「给页内助手写对外文案」，我将先给可复制的场景示例与生产边界，不写风格类比或外部项目名。
- 指针：`../ratom-inpage/README.md`、`../ratom-inpage/README.zh-CN.md`。

## 元素级硬护栏与 CSP 落地文档

- 识别信号：用户对照浏览器内 Agent 的常见顾虑（密钥暴露、CSP、敏感操作、提示词注入、小模型稳定性），要求把能解决的做成特色。
- 实现要点：
  - `src/guard.rs` 用 thread_local 保存「待确认动作键」与「一次性放行凭据」；`src/tools.rs` 在 `click_element` / `input_text` / `select_option` 改动 DOM 前执行 `guard_action`：`data-ratom-deny` 直接返回三段式错误引导，`data-ratom-confirm` 返回 `ToolResult::needs_input(ExternalInputRequest::new("confirm_action", ...))`，复用内核 `NeedsInput → 用户回答 → resume` 链路。
  - 防确认循环：动作键由工具名与归一化参数生成；`lib.rs::submit` 在回答 `confirm_action` 时调用 `guard::approve_pending`（拒绝词不放行），模型重发同一调用时 `guard::take_approved` 匹配并消费一次；`finish` 仅在 `confirm_action` 挂起期间保留 pending，其余收尾与 `reset_conversation` 清理。
  - 快照用 `(blocked)` / `(需确认)`（中文对应 `(禁止操作)` / `(需确认)`）标注受约束元素；两个属性均从祖先继承。
  - 两份 README 新增「硬护栏 / Hard guardrails」与完整的 CSP 说明（`script-src 'wasm-unsafe-eval'`、放行静态来源与 `connect-src` 模型代理），并注明服务端鉴权不可省略。
- 下次我看到「页内助手的敏感操作安全或 CSP 集成问题」，我将优先用 `data-ratom-deny` / `data-ratom-confirm` 表达页面侧硬约束，不把安全边界只写在系统提示里。
- 指针：`../ratom-inpage/src/guard.rs`、`../ratom-inpage/src/tools.rs`、`../ratom-inpage/src/lib.rs`、`../ratom-inpage/README.md` §硬护栏 / §生产注意。

## 三种鉴权模式与两处实测空头

- 识别信号：用户认为前端暴露 API Key 是严重问题，要求 A/B/C 三种方式都可选且不牺牲一行挂载的易用性。
- 内核侧：`src/transport/mod.rs` 公开 `Transport` / `ByteStream`，`OpenAi::transport(impl Transport)` 注入传输；`src/llm/openai.rs` 在 `api_key` 为空时不发送 `Authorization`；`src/transport/wasm.rs` 对同源请求设 `credentials: Include`，跨源不带凭据。
- 页内助手侧：`inpage.js` 支持 `auth`（`auto`/`cookie`/`bearer`/`none`）与 `fetch` 钩子（写入 `window.RatomPanel.setFetchHook/getFetchHook/invokeFetch`），`src/js_transport.rs` 实现 `Transport` 把请求交给宿主钩子；`inpage.d.ts` 同步类型；两份 README 给出三种最小配置与同源代理契约。
- 实测暴露的两处真实缺陷（均以服务端收到请求头为准取证）：
  1. `OpenAi::new` 默认 `api_key` 为占位串 `ollama`；`build_agent` 只在有 key 时调用 `.api_key()`，导致 cookie 模式仍发出 `Authorization: Bearer ollama`。修法：无 key 时也显式 `.api_key("")` 覆盖默认占位值。
  2. `is_same_origin` 用 `Url::new(url)` 解析相对 `baseUrl`（如 `/api/ai-proxy`），相对路径解析失败导致同源判断为 false、漏带 Cookie。修法：改用 `Url::new_with_base(url, &href)`。
  3. 从 bearer 切到 `fetch` 钩子时，Rust 状态仍残留旧令牌并发出旧 `Authorization`。修法：`inpage.js` 在 `secretless`（cookie / none / 钩子启用）时把 `config.apiKey` 显式置空串清掉旧值；`configure` 里先处理 `auth` 再处理 `api_key`，避免同一次 patch 内顺序颠倒。
- 下次我看到「浏览器里做模型鉴权」，我将把密钥留在服务端作为默认前提，并用真实 HTTP 请求头断言 `Authorization` 与 `Cookie` 的有无，不只看页面是否报错。
- 指针：`../ratom-inpage/src/js_transport.rs`、`../ratom-inpage/inpage.js`、`../ratom-inpage/inpage.d.ts`、`../ratom-inpage/README.md` §Authentication、`/tmp/verify_auth.py`。

## 鉴权模式的验证必须是完整对话任务，不是单轮请求

- 识别信号：只发了单轮请求就断言鉴权模式可用；演示页面把「请求头」当主角，用户看不出配置是为了跑对话。
- 结论：单轮请求只能证明「头发对了」，证明不了「配置能支撑一次真实对话任务」。鉴权模式必须在完整任务链（读页面 → 填表单 → 选下拉 → 点击 → 复查 → 总结）下验证，否则配置易用性无从谈起。
- 实测暴露的三处问题：
  1. 演示页把助手要操作的任务卡片整体标了 `data-ratom-ignore`，快照里「没有找到可交互元素」，任务链在第一步就断。修法：只忽略宿主自己的操作条（模式切换、任务输入），被操作的业务表单与列表必须留在快照里。
  2. 页面脚本 `window.assistant.ask(task)` 未 await 就进入轮询，读到的是上一轮遗留的「任务结束」，凭据区块停在「任务进行中…」。修法：保存 `ask` 返回的 promise，轮询结束后再 `await` 它，最后取请求头。
  3. 改代码后旧的服务进程仍占端口，新进程启动失败（`Address already in use`）且页面仍是旧结构，导致「改了没生效」的假象。修法：改演示服务后先 `lsof -nP -iTCP:<port> -sTCP:LISTEN` 确认端口释放再重启，并用返回内容特征确认新版本已生效。
- 验证结论：A/B/C 三种模式各跑完 3 次模型请求的完整任务链，新任务成功写入列表并标记高优先级，面板输出「已添加高优先级任务…并确认页面显示正确」，状态栏「任务结束」；三种模式的服务端首请求头分别为 `Authorization: null` + `Cookie` 存在、`Authorization: Bearer <短期令牌>`、`Authorization: null` + `X-Host-Bridge` 存在，页面传入的占位密钥三模式下均未出现。
- 下次我看到「给 wasm 页内助手做鉴权模式或安全演示」，我将把验证脚本写成「完整对话任务 + 服务端请求头断言」两段，先跑通任务再断言凭据，不用单轮请求充数。
- 指针：`/tmp/auth_demo_server.py`、`/tmp/verify_auth.py`、`../ratom-inpage/README.md` §Authentication。
