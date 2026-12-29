# Ratom 使用指南

面向库使用者的完整说明：如何引入、配置、发起运行、读事件、处理终局、问人、取消、登记运行实例。所有 API 以当前 `src/` 为准，可运行示例在 `../examples/usage_guide.rs`。

相关文档：项目总览见 [../README.md](../README.md)，命令行见 [../CLI.md](../CLI.md)，工具开发见 [TOOL_GUIDE.md](TOOL_GUIDE.md)，钩子见 [HOOK_GUIDE.md](HOOK_GUIDE.md)，OpenAI 线格式逐字段合规审计见 [OPENAI-COMPLIANCE.md](OPENAI-COMPLIANCE.md)，军规与不变量见 [../AGENTS.md](../AGENTS.md)，文件会话的可执行契约见 [../tests/file_session.rs](../tests/file_session.rs)。

## 一、引入与 Feature 开关

```toml
[dependencies]
ratom = "0.4.0"   # 本地开发可改用 path
tokio = { version = "1", features = ["macros", "rt-multi-thread"] } # 宿主自己的异步入口
serde_json = "1"     # 自定义工具时解析参数
```

| feature | 默认 | 作用 |
|---|---|---|
| `openai` | 开 | 内置 HTTP 客户端（含 wasm 绑定）；关闭后必须自己实现 `Llm` |
| `control` | 开 | `Registry` / `RunHandle` / `Status` 控制平面与 `Agent::registry()` |
| `tools` | 关 | 参考工具集：`tools::file` 六个文件工具、`tools::task`（`task_write`/`task_list`）、`tools::ask_user`、`tools::subagent`（声明式委派，不进任何预设）、`Toolkit` 与 `Preset`、`tools::limits`/`memory`；native 侧启用 `regex`/`globset`/`image` 可选依赖。`tools::error`/`hash`/`state`/`path` 始终编译 |

只要纯循环内核：

```toml
ratom = { version = "0.4.0", default-features = false }
```

## 二、入口

| 方法 | 语义 |
|---|---|
| `Agent::ask(text)` | 新对话，以一条 user 消息开始 |
| `Agent::resume(messages)` | 接续既有消息序列（换进程、补答复、续跑都走它） |
| `run()` | 直连：这次对话不存，消息只在本次 `Outcome` 里 |
| `session.run(agent)` | 由会话驱动：起点取自会话、成功轮落进会话、下次接着聊 |

两者都返回 `Result<Outcome, Failure>`。

## 三、Builder 方法

| 方法 | 作用 |
|---|---|
| `.system(text)` | 追加一条 system 消息（多轮续聊时上一次已含 system，不要重复加） |
| `.history(messages)` | 追加起始历史 |
| `.image(path)` | 本轮附一张图（读失败在运行前报 `Error::Config`） |
| `.tool(impl Tool)` | 注册工具 |
| `.executor(impl ToolExecutor)` | 整体替换工具执行器（此时 `.tool(...)` 不再生效） |
| `.hook(impl LoopHook)` | 注册循环钩子，可多个，按优先级执行 |
| `.on_event(fn(Event))` | 订阅事件；重复调用只保留最后一个闭包 |
| `.value(T)` | 注入任意 `Send + Sync` 值，以类型为键，工具/钩子内 `cx.get::<T>()` 取 |
| `.model/.base_url/.api_key/.temperature/.timeout/.max_iterations/.thinking/.echo_reasoning` | 模型与循环参数 |
| `.params(ModelParams)` | 聚合设置采样/生成参数：`max_tokens` / `top_p` / `top_k` / `seed` / `stop` / `presence_penalty` / `frequency_penalty`，以及端点专有顶层键透传 `extra`；整体替换，缺省字段在线格式中省略，见[第七节](#七模型配置) |
| `.llm(impl Llm)` | 自定义模型客户端 |
| `.registry(Registry)` | 注入控制平面（`control`），运行即登记 |
| `.run_id(id)` | 指定本次运行 ID，默认自动生成 `rt-<16 hex>` |
| `.cancel(Cancel)` | 外部取消令牌 |
| `.use_zh()` | 模型面文案改用中文（不调用即英文，见[模型面文案](#十八模型面文案)） |

## 四、Outcome 两态

```rust
pub enum Outcome {
    Answer { text: String, messages: Arc<[Message]>, usage: Usage, run_id: RunId },
    Stopped {
        reason: StopReason,
        request: Option<ExternalRequest>,
        detail: Option<String>,
        messages: Arc<[Message]>,
        usage: Usage,
        run_id: RunId,
    },
}
```

- `Answer`：模型给出了最终答案。`answer()` / `messages()` / `usage()` / `run_id()` 是两态共有的取值方法。
- `Stopped`：没给出最终答案。`stop()` 给 `StopReason`（`Finished` / `ToolLoop` / `MaxIterations` / `Error` / `NeedsInput` / `HookAbort` / `Delegated`），`request()` 给外部单据，`detail()` 给中止或失败说明。

判断方法：`Stopped` 且 `request().is_some()` 是「有单据要外部兑现」（问人或委派）；`detail().is_some()` 是「有原因的中止（钩子/错误）」；都不是就是自然停下。

外部单据是一枚枚举，两种形状共用一个字段：

```rust
pub enum ExternalRequest {
    Input(ExternalInputRequest),     // 等人回答：授权、选择
    Delegate(DelegateRequest),       // 派活出去：宿主调度后兑现
}
```

用 `as_input()` / `as_delegate()` 分别取；`is_input()` 判断是不是问人。

## 五、失败与错误

`run()` 的 Err 是 `Failure`，错误与失败那一刻的完整上下文绑在一起：

| 方法 | 返回 |
|---|---|
| `error()` | `&Error` |
| `messages()` | 失败时已累积的全部消息（含 system、历史、已完成的往返） |
| `into_parts()` | `(Error, Arc<[Message]>)` |

只想把错误往上抛时 `?` 会经 `From<Failure> for Error` 丢掉上下文；要留历史就别用 `?`，改用 `into_parts()`。

| `Error` 变体 | 何时 |
|---|---|
| `MaxIterations` | 达到 `.max_iterations(...)` 仍无最终答案 |
| `Cancelled` | 运行被取消 |
| `HookFailed(String)` | 钩子返回 `HookResult::Fail` |
| `Llm(LlmError)` | 模型调用失败；`LlmError` 四态：`Http{status, body, retry_after}` / `Transport` / `Protocol` / `Timeout` |
| `Config(String)` | 配置或输入错误（如读图失败） |
| `State(String)` | 控制平面状态错误（ID 冲突、终态复用等） |

`Error` 是 `#[non_exhaustive]`：下游匹配必须带 `_` 兜底。

## 六、消息与上下文构造

```rust
use ratom::Message;

Message::system("你是...");
Message::user("问题");
Message::assistant("回答");
Message::tool("call_id", "工具结果");     // 必须与对应 tool_call.id 配对
Message::images(vec![/* Part::Image */]); // 图片通道：本轮工具产出的图片作为一条 user 消息
// 落盘时这张图会被换成 `Part::ImageFile { path }`（字节进 `images/`），发请求前再读回来；
// 文件被删则降级成 `[图片已失效: <path>]` 文本占位，不会让整轮失败。
```

- `messages()` 返回 `Arc<[Message]>`，内核与事件共享同一份载荷，克隆不复制消息体。
- 每次请求前内核会对**副本**做 tool 配对规范化：assistant 后必须紧跟同 id 的 tool 结果，缺结果补 `工具调用未执行: 会话在结果返回前中断`，无出处的 tool 消息丢弃。内核自己的 `messages` 与事件流不被改写。
- 图片通道上限：单图 10 MiB、长边压到 512，超出压成 JPEG；`read` 读图需 `.with_image_reading(true)`（`Toolkit`）。工具图片通道追加的那条 user 消息带 `source = ratom::message::SOURCE_TOOL_VISION`，宿主可据此把它和用户贴的图分开处理。
- `Part::Image { mime, data, detail }` 的 `detail` 是 `image_url.detail`（`auto` / `low` / `high` / `original`），非空才上线格式键；工具结果里的 `ImageData.detail` 会原样带过来。
- `Message.refusal` 与 `content` 分列：模型拒答时 `content` 可能是空的，正文在 `refusal` 里。判断「是否给了答案」要两个都看。
- `Usage` 除三个总数外还带 `prompt_tokens_details` / `completion_tokens_details`（缓存命中、缓存写入、音频、图片、文本、推理、推测接受/拒绝）；端点没报时是 `None`，用 `usage.cached_tokens()` / `usage.reasoning_tokens()` 取便捷值。**`None` 不等于 0**：计费侧应按全价算，不要假设「没报就是没缓存」。

## 七、模型配置

优先级：builder 方法 > 环境变量 > 默认值。环境变量为空串视为未设置，在 `run()` 时读取。

| 项 | 默认 | 覆盖方式 |
|---|---|---|
| 端点 | `http://localhost:11434/v1`（本机 Ollama） | `.base_url(...)` 或 `RATOM_BASE_URL` |
| 模型 | `minicpm-v4.6:latest` | `.model(...)` 或 `RATOM_MODEL` |
| 密钥 | `ollama` | `.api_key(...)` 或 `RATOM_API_KEY` |
| 温度 | `0.7` | `.temperature(...)` |
| 单次请求超时 | `600s` | `.timeout(...)` |
| 最大思考轮数 | `30` | `.max_iterations(...)` |
| 思考模式 | 开启 | `.thinking(...)` |
| 回传推理内容 | 开启 | `.echo_reasoning(...)` |
| 生成上限 / 采样 / 停止序列 / 端点专有键 | 全部不发送（`ModelParams::default()`，`extra` 为空 map） | `.params(...)`，见下 |

`timeout` 是单次模型请求的上限，不是整次运行的墙钟上限；工具超时由工具自己管（`Bash` 默认 120s）。严格端点（DeepSeek 一类）用 `.echo_reasoning(false)` 关闭推理内容回传。

### 采样与生成参数（`ModelParams`）

19 个参数全部类型化聚合在 `ChatRequest.params`，只有一个 builder 入口 `.params(ModelParams)`，不为每个字段散出方法。`None`（`stop` 为空向量）表示不设置，线格式里对应键整个省略，因此默认参数下请求体与旧版逐键等价，严格 OpenAI 端点不会收到未知字段：

```rust
use std::collections::BTreeMap;
use ratom::{
    Agent, ModelParams, ReasoningEffort, ResponseFormat, ServiceTier, ToolChoice, Verbosity,
};

let params = ModelParams {
    // —— 采样 ——
    max_tokens: Some(32),            // OpenAI 已弃用该键，新端点优先用 max_completion_tokens
    top_p: Some(0.9),                // nucleus sampling
    top_k: Some(20),                 // 厂商扩展（Ollama/vLLM）；官方 OpenAI 协议无此字段
    seed: Some(42),                  // 有符号整数种子
    stop: vec!["\n".to_string()],     // 空 Vec 不发 stop（线格式为数组）
    presence_penalty: Some(0.0),
    frequency_penalty: Some(0.0),
    logit_bias: Some(BTreeMap::from([("50256".to_string(), -100)])),
    // —— 生成控制 ——
    max_completion_tokens: Some(512),
    tool_choice: Some(ToolChoice::Function { name: "bash".into() }),
    parallel_tool_calls: Some(false),
    response_format: Some(ResponseFormat::JsonObject),
    reasoning_effort: Some(ReasoningEffort::Low),
    verbosity: Some(Verbosity::Medium),
    // —— 运营/归因 ——
    service_tier: Some(ServiceTier::Auto),
    store: Some(false),
    metadata: Some(BTreeMap::from([("trace".to_string(), "r-42".to_string())])),
    safety_identifier: Some("user-hash".into()),
    prompt_cache_key: Some("repo-digest".into()),
    // 端点专有/未类型化顶层键透传；默认空 map，不发任何额外键。
    extra: BTreeMap::new(),
};

let out = Agent::ask("用一句话介绍 Rust")
    .params(params)
    .run()
    .await?;
```

取值域都是枚举，写错在编译期就报：

```rust
ToolChoice::Auto | ToolChoice::None | ToolChoice::Required | ToolChoice::Function { name }
ResponseFormat::Text | ResponseFormat::JsonObject | ResponseFormat::JsonSchema { name, schema, strict, description }
ReasoningEffort::None | Minimal | Low | Medium | High | XHigh | Max
ServiceTier::Auto | Default | Flex | Scale | Priority | Fast
Verbosity::Low | Medium | High
```

- 参数随每个 `ChatRequest` 发给内置 `OpenAi`；注入自定义 `Llm` 时也能从 `req.params` 读到（含 `extra`）。
- `top_k` 不是 OpenAI 官方 `/chat/completions` 字段，严格官方端点可能以未知字段返回 400；默认 `None` 不发送，只有目标端点确认支持时再设置。
- `top_p` / 惩罚项的取值范围以目标端点校验为准；内核只在发送前拒绝无法编码为 JSON 数字的非有限浮点（`NaN` / 无穷大）。
- `max_tokens` 与 `max_completion_tokens` 是两个独立键，内核不会自动替换；端点对哪个生效由厂商决定。

#### 端点专有键透传（`extra`）

`extra: BTreeMap<String, serde_json::Value>` 是「不用 `serde_json::Value` 当万能载荷」红线的唯一窄口径例外，只用于**端点专有、尚无类型化字段的请求体顶层键**（如 Ollama 原生 `/api/chat` 的 `think`、`keep_alive`、`options`）：

- 键会**平铺**到请求体顶层，与 `model` / `temperature` 等同级，不会嵌套成 `"extra": {...}`；`BTreeMap` 保证键序确定。
- 默认空 map 不产生任何键，请求体与旧版逐键等价（不会多发 `"extra":{}`）。
- 26 个保留键（`model` / `messages` / `tools` / `temperature` / `stream` / `stream_options` / `enable_thinking` / `max_tokens` / `top_p` / `top_k` / `seed` / `stop` / `presence_penalty` / `frequency_penalty` / `logit_bias` / `max_completion_tokens` / `tool_choice` / `parallel_tool_calls` / `response_format` / `reasoning_effort` / `verbosity` / `service_tier` / `store` / `metadata` / `safety_identifier` / `prompt_cache_key`）和空字符串键禁止放进 `extra`；冲突在发请求前本地返回 `LlmError::Protocol`，不会覆盖或重复发送。
- 端点是否识别这些键由宿主按目标端点负责；不识别时是忽略还是 400 取决于端点。

> 思考开关随端点/通道而不同：`.thinking(false)` 只是**省略** `enable_thinking` 键，不会自动写入任何厂商键。2026-12-26 在本机 Ollama `0.40.25` 真图实测：`/v1/chat/completions` 上 `think:false`（原生 `/api/chat` 的键）与 `enable_thinking:false` 都没能清空 reasoning；该端点的有效开关是 `reasoning_effort:"none"`，现在它是类型化字段 `ModelParams::reasoning_effort`（CLI 为 `RATOM_REASONING_EFFORT=none`）。实测数字与端点差异见 [../CLI.md](../CLI.md)「端点专有键与思考开关」。

- 库本身不读取 `RATOM_THINKING` / `RATOM_MAX_TOKENS` / `RATOM_REASONING_EFFORT` / `RATOM_EXTRA_JSON` 环境变量；这四个变量是自带 CLI 的进程级开关（`RATOM_EXTRA_JSON` 解析为 `ModelParams.extra`），见 [../CLI.md](../CLI.md)。

内置 OpenAI 兼容客户端：

```rust
use std::time::Duration;
use ratom::{Agent, OpenAi};

let llm = OpenAi::new("qwen3.5:2b")
    .base_url("http://localhost:11434/v1")
    .api_key("ollama")
    .timeout(Duration::from_secs(120))
    .thinking(false);

let out = Agent::ask("你好").llm(llm).run().await?;
```

`OpenAi::from_env()` 从三个 `RATOM_*` 环境变量取默认值；服务端未返回 `usage` 时事件里的 `usage` 为 `None`。

接非 OpenAI 兼容端点时实现 `Llm`。要实现的只有一个方法 `stream`；`complete` 是 trait 给好的默认方法，不要重写：

```rust
use ratom::{ChatRequest, Llm, LlmError, LlmStream, RunCx};

struct MyLlm;

#[async_trait::async_trait]
impl Llm for MyLlm {
    async fn stream(&self, cx: &RunCx, req: ChatRequest) -> Result<LlmStream, LlmError> {
        // cx 里有取消令牌与扩展表；返回 Chunk 的增量流：
        // 思考增量 / 文本增量 / 拒答增量 / 工具调用增量 / 结束
        todo!()
    }
}
```

### 单次无状态调用（`Llm::complete`）

不建会话、不带 system prompt、不带工具，只要一句回答时用 `complete`。它把 `stream` 收完，聚合成一条 `Message`，不产生任何事件、不落盘：

```rust
use ratom::{ChatRequest, Llm, Message, ModelParams, OpenAi};

let llm = OpenAi::new("qwen3.5:2b")
    .base_url("http://localhost:11434/v1")
    .api_key("ollama");

let done = llm
    .complete(ChatRequest {
        model: "qwen3.5:2b".into(),
        messages: vec![Message::user(
            "把下面这句话概括成一个不超过 12 个字的标题，只输出标题：\n\n登录接口偶发 502，怀疑网关超时",
        )],
        tools: Vec::new(),
        temperature: 0.2,
        thinking: false,
        params: ModelParams {
            max_tokens: Some(32),
            ..Default::default()
        },
    })
    .await?;

println!("{}", done.message.text());      // 网关超时导致登录 502
println!("{:?}", done.finish_reason);     // "stop"
println!("{:?}", done.usage);             // None 表示端点没报用量
```

`Completion` 三个字段：`message`（assistant 消息，`reasoning` / `refusal` / `tool_calls` 都在里面）、`finish_reason`（流尾归一化值，没收到 `Done` 时是空串）、`usage`（端点没报则为 `None`，**`None` 不等于 0**）。

- 聚合逻辑与 `Agent::run` 共用 `accum::Accum`，所以工具调用增量的合流规则、单轮工具调用上限（64）完全一致；越界索引仍返回 `LlmError::Protocol`。
- 它内部用 `RunCx::detached(Lang::En)` 造上下文：**没有外部取消入口**。要能中断就自己实现 `stream` + 自己的 `RunCx`。
- 要带工具、要多轮、要记历史，仍然走 `Agent`——`complete` 不循环、不执行工具。

## 八、工具接入

```rust
use ratom::{BoxError, RunCx, Tool, ToolResult};

struct Weather;

#[async_trait::async_trait]
impl Tool for Weather {
    fn name(&self) -> &str { "weather" }
    fn description(&self) -> &str { "查询指定城市天气" }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": { "city": { "type": "string" } },
            "required": ["city"]
        })
    }
    async fn execute(&self, _cx: &RunCx, args: serde_json::Value)
        -> Result<ToolResult, BoxError>
    {
        Ok(ToolResult::text(format!("{}：晴，22℃", args["city"].as_str().unwrap_or(""))))
    }
}

let out = Agent::ask("广州天气").tool(Weather).run().await?;
```

- `ToolResult` 三个出口：`text`（回传模型）、`images`（图片附件）、`request`（要人回答，运行就此收尾）；用 `ToolResult::text(...)` / `ToolResult::needs_input(...)` 构造。
- `supports_parallel()` 返回 `true` 表示只读，内核会把同一轮里的只读调用批到一批执行（`read` / `ls` / `grep` / `glob` / `skill` 已开启）。
- 单条结果超过 `TOOL_RESULT_MAX_CHARS`（25000 字符）由内核头尾截断；工具自己的分页预算（20000）必须更低。
- 参考工具集一套装配：

```rust
use ratom::tools::{Preset, Toolkit};

let agent = Toolkit::new(".")
    .preset(Preset::Standard)      // bash + 六个文件工具
    .install(Agent::ask("找出所有 TODO 并汇总"));
```

`Preset::Full` 再加 `task_write` / `task_list` / `ask_user` 与 `skill`（11 个）；native 下未注入 `skills(registry)` 时自动按社区约定发现技能，宿主注入即覆盖，wasm 下未注入则跳过。写自己的工具见 [TOOL_GUIDE.md](TOOL_GUIDE.md)。

## 九、事件

| 事件 | 时机 / 载荷 |
|---|---|
| `ThinkingDelta(String)` | 思考增量（流式） |
| `ContentDelta(String)` | 回答文本增量（流式） |
| `RefusalDelta(String)` | 拒答增量（流式，不并入 `ContentDelta`） |
| `ToolUseDelta(ToolCallDelta)` | 工具调用参数增量 |
| `ThinkingDone` | 思考阶段结束 |
| `TokenUsage { iteration, usage, duration }` | 每次 LLM 调用后 |
| `LoopEnd { iteration }` | 一轮 Think-Act 结束 |
| `ToolExecStart { name, call_id, args }` | 工具开始执行 |
| `ToolOutputDelta { name, call_id, delta }` | 工具执行中的输出增量（只在订阅了事件时发） |
| `ToolExecEnd { name, call_id, duration, success, result, error }` | 工具执行完成（问人路径不发） |
| `LlmRetry { attempt, delay_ms, error }` | 模型请求失败、正在退避重发（第几次 / 还要等多久 / 为什么） |
| `MessageAppended(Arc<Message>)` | 本次事务内新产生一条消息 |
| `NeedsInput(ExternalInputRequest)` | 工具要求人回答 |
| `Delegated(DelegateRequest)` | 工具上交委派单据 |
| `FinalAnswer(String)` | 最终答案文本 |
| `Stop(StopReason)` | 每轮一次，终局再发一次 |
| `Complete(Arc<[Message]>)` | 所有终止路径各一次，带完整上下文 |

序列化形态 `{"type": "...", "data": ...}`，`type` 是变体名的 snake_case。

**限流和抖动由内核退避后重发，退避期间发 `LlmRetry`。** 429 / 5xx / 传输中断这类瞬时错误最多重发 2 次：服务端给了 `Retry-After` 就照它等（夹 60 秒），否则 `250ms × 2^(n-1)`、夹 8 秒。等待可被 `Cancel` 打断（立刻返回 `Error::Cancelled`），每次进入等待发一条 `LlmRetry`——界面要据此显示「正在重试（1/2），还要 2 秒」，否则用户看到的就是干等：

```rust
.on_event(|ev| {
    if let Event::LlmRetry { attempt, delay_ms, error } = ev {
        eprintln!("重试 {attempt}/2，等 {delay_ms}ms：{error}");
    }
})
```

想换退避曲线就包一层 `Llm` 装饰器，内核不知道也不需要知道。

**工具输出增量是给人看的，不是给模型看的。** 工具用 `cx.write("...")` 推增量，内核攒够 256 字符发一片、总量封顶 200000 字符；回给模型的正文永远只有收尾那一整段 `ToolResult.text`，增量不进 `role=tool` 消息、不落盘。没订阅事件时内核不建通道，`cx.output()` 返回 `None`，工具侧写入是空操作——所以工具实现里可以放心写 `cx.write(...)`：

```rust
let out = Agent::ask("跑一遍测试")
    .tool(Bash::new())
    .on_event(|ev| {
        if let Event::ToolOutputDelta { delta, .. } = ev {
            print!("{delta}");          // 实时进度
        }
    })
    .run()
    .await?;
```

顺序保证：同一次调用的 `ToolExecStart` → 若干 `ToolOutputDelta` → `ToolExecEnd`，`ToolExecEnd` 永远最后（内核返回前先 flush）。

事件顺序基线：

| 路径 | 顺序 |
|---|---|
| 正常轮 | `ThinkingDelta*` → `ThinkingDone` → `ContentDelta*` / `RefusalDelta*` → `TokenUsage` → `LoopEnd` →（有工具时）`ToolExecStart` → `ToolOutputDelta*` → `ToolExecEnd` → 下一轮 |
| 最终轮 | … → `FinalAnswer` → `Stop(Finished)` → `Complete` |
| 问人 | … → `NeedsInput` → `Stop(NeedsInput)` → `Complete`（无 `ToolExecEnd`） |
| 委派 | … → `Delegated` → `Stop(Delegated)` → `Complete`（无 `ToolExecEnd`） |
| 错误 / 中止 | … → `Stop(Error \| HookAbort \| MaxIterations)` → `Complete` |

`MessageAppended` 是通知，不是提交：**不要在 `on_event` 里持久化**，逐条落盘等于逐条提交，失败轮会留下脏数据。要存，用 `Session`。

## 十、会话

```rust
use ratom::{Agent, Identity, MemorySession};

let mut session =
    MemorySession::new(Identity::Human("ray".into()), Identity::Agent("ratom".into()))?;

let out = session.run(Agent::ask("先看看 Cargo.toml")).await?;
let out = session.run(Agent::ask("那 tests 呢")).await?;   // 接着上一轮
```

实现方要写的只有 `id` / `sponsor` / `responder` / `workspace` / `append` / `load` 与一对状态槽（`state` / `state_mut`）；用量账本、轮次、视图、钩子都由状态槽给默认实现。协议上不做批量追加、按区间读取、回滚——那会逼出部分提交，而事务语义正是要避免它。

- `MemorySession`：进程内，跑完即弃；`run()` 的默认载体。
- 要落盘用 `FileSession`（库内，native）：`FileSessionStore::default()` 落在 `<cwd>/.agents/sessions`，每个会话一个 JSONL 加一个 `usage.jsonl` 旁路，图片字节落在同级的 `images/`（按内容哈希去重、跨会话共享、不随会话删除清理）；`base` / `fork` / 回收 / 用量旁路 / 委派兑现的可执行契约见 [../tests/file_session.rs](../tests/file_session.rs)，`../examples/session.rs` 是最短用法。
- **写者席位是进程级的。** `FileSession::open_at(path)` 在 `<id>.lock` 上取 `flock` 才算打开成功；别的进程已经开着同一会话就报 `Error::State`，而不是让两个写者互相覆盖。只想读（界面预览、分叉取样、写者正在跑）用 `FileSession::open_snapshot(path)`：不加锁、不改盘，`append` / `rewind` / `set_title` / `truncate_files` 一律报「只读视图不能写会话」。同一进程内可以同时挂着写者和若干快照，跨进程才是被拦的那一侧：

```rust
use ratom::{FileSession, FileSessionStore, Message, Session};

let mut writer = FileSessionStore::default().open("20261229-abc12345")?;   // 拿席位
let mut view = FileSession::open_snapshot(writer.path().to_path_buf())?;   // 只读旁观
assert_eq!(view.load()?.len(), Session::load(&mut writer)?.len());
assert!(Session::append(&mut view, &Message::user("写不进去")).is_err());
```

- `session.status()` 给界面看会话此刻在哪：`Idle` / `Running` / `Stopped(StopReason)` / `Cancelled` / `Failed(原因)`。运行期事实，不落盘，重开一律 `Idle`。
- `session.title()` / `session.set_title(Some("重构方案".into()))?` 是界面标识：内存会话只是一个字段，`FileSession` 写 `<id>.title` 旁路；列表页用 `FileSessionStore::catalog()` 一次取全 `id` 与名字，不用开会话。`None` 或空白即清除；标题永不进上下文，回收与压缩也不动它。
- 宿主也可自己实现 `Session`（远程、加密、共享存储），内核不知道差别。

## 十一、停下来问人

工具需要人给一个输入（授权、选择）时返回 `ToolResult::needs_input(request)`，内核把这次运行正常收尾：

```rust
use ratom::{Agent, ExternalReply, Message, Outcome};

if let Outcome::Stopped { request: Some(req), .. } = out {
    // req.details 自带 UI 需要的全部信息（问题列表、授权范围…）
    let reply = ExternalReply::approve();           // 或 ::answer("…") / ::deny("理由") / ::cancel()
    session.admit(&Message::tool(&req.tool_call_id, reply.as_tool_text()))?;
    let out = session.run(Agent::resume(session.load()?)).await?;
}
```

不带会话时同一轮要自己拿着：`out.messages()` 是那轮未提交消息的唯一副本，补上 `tool` 消息再 `Agent::resume(history).run()`。从会话行起的 `Agent::resume` 必须与会话前缀逐条相等，否则 `Error::State`。

要点：

- 没有暂停/恢复机制：这次 run 已经结束，宿主补一条 tool 消息再起一次。不存在跨进程等待，也没有挂起状态要存。
- `ExternalReply` 只有两个字段：`approved` 与 `answer`。取消不是暂停，取消就是一次回答（`approved = false`），模型据此决定下一步。
- `as_tool_text()` 把回答转成回灌给模型的那条 tool 文本（`用户已授权` / `用户未授权：理由` 等）。
- `ask_user` 工具是这套协议的一个实现，`details` 的形态是 `{"questions":[{"id","header","question","options":[{"label","description"}]}]}`，每题 2–3 个互斥选项，界面自动附「其他」自由输入。

## 十一·二、把活派出去

工具也能上交一份委派单据：内核把「我要派活」变成一份纯数据交给宿主，谁去跑、先后怎么排、并行多少、要不要重试，全在宿主手里。

```rust
use ratom::{Agent, Message, Outcome};

if let Outcome::Stopped { request: Some(req), .. } = out {
    if let Some(delegate) = req.as_delegate() {
        // delegate.tasks 里每个任务有稳定 id 与自足的 prompt，子会话看不到本会话上下文
        let results = run_them_in_parallel(&delegate.tasks);   // 宿主的活
        session.admit(&Message::tool(&delegate.tool_call_id, results))?;
        let out = session.run(Agent::resume(session.load()?)).await?;
    }
}
```

要点：

- 委派与问人共用一个 `request` 字段，用 `as_delegate()` / `as_input()` 区分。
- 内核只上交单据，不排先后、不 join、不重试，也不在本进程里跑第二个 Agent。
- 宿主把结果作为本轮工具结果送回，模型据此继续推理。
- `subagent` 工具（`tools` feature）是这套协议的一个实现：一次调用可带多个任务并行派发（一次最多 8 个），每个任务给一个稳定 id 与自足的 prompt。它不进任何预设，要显式注册：`Toolkit::new(".").subagent_tool(agent)`。

## 十二、取消

```rust
use ratom::{Agent, Cancel};

let cancel = Cancel::new();
let c2 = cancel.clone();
tokio::spawn(async move { c2.cancel() });

let out = Agent::ask("...").cancel(cancel).run().await;
```

- 取消是协作式的：模型请求、工具执行、钩子都在检查点看 `cx.is_cancelled()` / `cx.cancelled().await`。
- 工具间取消立即生效：正在跑的工具不会被强杀，但下一次检查点返回 `Error::Cancelled`，`Failure` 带上下文。
- 控制平面的 `RunHandle::cancel()` 与 `.cancel(Cancel)` 是同一条路径。

## 十三、控制平面 Registry

```rust
use ratom::{Agent, Registry};

let reg = Registry::new();
let run = Agent::ask("...").registry(reg.clone()).run_id("rt-0001").run();

if let Some(h) = reg.get("rt-0001") {
    h.cancel();
    h.done().await;
}

let out = run.await?;
reg.unregister("rt-0001");   // 摘除由宿主做
```

状态机：`Pending` → `Running` → `Completed` / `Failed` / `Cancelled`。内核在 `run()` 开始时预登记并进入 `Running`，收尾按「取消优先 → 错误 → 完成」结算；终态条目保留、ID 不可复用。`RunHandle` 提供 `id()` / `status()` / `started_at()` / `ended_at()` / `done()` / `reason()` / `result()` / `cancel()`。不注入 `registry` 也能运行，只是不登记。

## 十四、技能与 MCP 清单

### 默认发现（native）

`Preset::Full` 与 `FsSkillRegistry::new(workdir)` 按社区约定扫描 `.agents/skills` → `~/.agents/skills` 下的 `SKILL.md`（兼容 `skill.md`），同名项目覆盖用户，运行期间新增或删除即时生效。只解析 `name` / `description` / `allowed-tools` 等简单 frontmatter 字段，不引入 YAML 依赖。宿主追加其它目录时用 `FsSkillRegistry::with_roots([...])`。

```rust
use std::sync::Arc;
use ratom::tools::{Preset, Toolkit};

// 显式指定默认发现器；Preset::Full 在 native 下未注入时会自动使用它
let agent = Toolkit::new(".")
    .skills(Arc::new(ratom::FsSkillRegistry::new(".")))
    .preset(Preset::Full)
    .install(Agent::ask("按技能给出的步骤做事"));
```

### 自定义来源

宿主注入自己的 `SkillRegistry` 即覆盖默认发现；`catalog()` 可用来拼 system prompt 目录：

```rust
use std::sync::Arc;
use ratom::{BoxError, SkillDoc, SkillRegistry, SkillSummary, SkillTool};

struct MySkills;

impl SkillRegistry for MySkills {
    fn get(&self, name: &str) -> Result<Option<SkillDoc>, BoxError> {
        Ok(Some(SkillDoc {
            name: name.to_string(),
            instructions: "# 步骤\n1. ...".to_string(),
            resources: vec!["references/api.md".to_string()],
            allowed_tools: vec!["read".to_string()],
            location: Some("/path/to/skill".to_string()),
        }))
    }
    fn catalog(&self) -> Vec<SkillSummary> { Vec::new() }
}

let out = Agent::ask("按技能给出的步骤做事")
    .tool(SkillTool::new(Arc::new(MySkills)))
    .run()
    .await?;
```

- 每次调用都返回全文（不去重）；超 20000 字符按头尾保留截断。
- 回执末尾附 `[可用资源：…]`、`[资源基准：…]` 与 `[可用工具：…]`。资源相对 `location` 解析，但内核不放宽 `read` 的路径策略——需要模型读技能资源时，宿主自行把技能目录加入 `FileState` 允许范围。
- 找不到技能或参数非法时按柔性异常返回错误事实、原因与「下一步我应该」（`tools::error` 模板）。

### MCP 清单

`ratom::mcp::discover(workdir)` 按 `.agents/mcp.json` → `~/.agents/mcp.json` 读取 `mcpServers`（项目覆盖用户），只返回清单，不启动子进程、不发起网络请求。生态包实现 `McpToolProvider::build(&config)` 产出 `ToolExecutor`，经 `Agent::executor(...)` 注入即可把远端工具接入内核；只应接入 `enabled_servers()`。

## 十五、常见坑

1. 重复 `.on_event` 只生效最后一个，多路消费在单个闭包内分发。
2. `MessageAppended` 不能当提交用，持久化只走 `Session`。
3. 多轮续聊时上一轮 `messages` 已含 system，不要再 `.system()`。
4. 工具输出会进入上下文并在每轮重发，工具自己截断；内核再按 25000 字符兜底。
5. 问人之后不要重发原问题：补 `Message::tool(&req.tool_call_id, …)` 再 `Agent::resume(…)`。
6. 严格端点（DeepSeek 一类）对 tool 配对敏感，别绕过内核自己拼请求。
7. `.registry(...)` 注入后要自己 `unregister`，否则条目会一直留在表里。
8. `RATOM_THINKING=0` / `.thinking(false)` 只是**省略** `enable_thinking`，不等于所有端点都停止思考。2026-12-26 本机 Ollama `0.40.25` 实测：`/v1/chat/completions` 上 `enable_thinking:false` 与顶层 `think:false`（后者是原生 `/api/chat` 的键）都未清空 reasoning；该 `/v1` 端点的有效开关是 `reasoning_effort:"none"`，经 `ModelParams.extra`（CLI：`RATOM_EXTRA_JSON='{"reasoning_effort":"none"}'`）发送后 reasoning 归零。不要把「没发 `enable_thinking`」当成「模型没思考」，以 `reasoning_content` 实际为空为准；端点/版本/模型差异见 [../CLI.md](../CLI.md)。

## 十六、WASM

- `cargo check --target wasm32-unknown-unknown --lib` 可编译；传输层在 wasm 下用浏览器 `fetch` + `ReadableStream`，`AbortController` 处理超时与取消。
- `Bash` 在 wasm 目标下不存在（浏览器无 shell），`file` / `ask_user` / `toolkit`、`skill::fs` 与 `mcp` 文件发现同样仅 native；内核、SSE 传输层与跨平台工具组件（`tools::error` / `hash` / `state` / `path`，`tools` feature 下还有 `task`，以及 `skill` 协议与 `mcp` 配置解析）可编译到 `wasm32`。
- `getrandom` 的 wasm 后端需要 `--cfg getrandom_backend="wasm_js"`；仓库 `.cargo/config.toml` 已配置，宿主自行引入时也要配置。
- 浏览器直连模型端点需端点允许跨域（Ollama：`OLLAMA_ORIGINS='*'`），或宿主经同源代理。
- 同源请求（含 `/api/ai-proxy` 这类相对 `base_url`）自动带 `credentials: 'include'`；跨源请求不带凭据，避免会话 Cookie 泄露给外部端点。
- `.api_key("")` 时不发送 `Authorization` 头，默认占位密钥 `ollama` 需要用空串显式覆盖。
- 公开 `Transport` trait 与 `ByteStream` 类型可由宿主注入：`OpenAi::new(model).transport(impl Transport)` 保留内置协议与 SSE 解析，只替换 HTTP 传输；`ratom-inpage` 借此支持自定义 JS `fetch` 钩子。真实密钥留在服务端或原生宿主，不进页面。
- 页内助手：独立项目 [ratom-inpage](https://github.com/DotNetAge/ratom-inpage) 是页内悬浮助手，以静态文件交付。宿主页面引入 `inpage.js` 并调用 `await mount({ baseUrl, model })`，即自动注入悬浮面板（状态栏、可展开的历史卡片、输入框）与默认页面工具（`read_page` / `click_element` / `input_text` / `select_option` / `scroll` / `ask_user`）；`mount({ tools })` 可用 JavaScript 注册额外工具，无需重建 wasm。支持多轮续聊、终止与「问人 → 补答复 → 续跑」。界面与工具文案中英双语，默认英文，`mount({ lang: 'zh' })` 或页面地址加 `?lang=zh` 切中文。鉴权支持同源代理 + HttpOnly Cookie（`auth: 'cookie'`）、短期范围令牌（`auth: 'bearer'`）与自定义 `fetch` 钩子三条路径，真实模型密钥无需进入页面。配置项与构建步骤见 [ratom-inpage 的 README](https://github.com/DotNetAge/ratom-inpage/blob/main/README.md)。已在真实 Chrome（headless）验证：一行挂载、JavaScript 工具桥接、流式追加、页面工具调用、问人续跑、终止、错误收尾与三种鉴权模式均正常。

## 十七、范围边界

以下能力明确不在 ratom 内：

- 摘要生成与语义压缩：库只提供视图游标（`window().base`）与阈值事件，摘什么、滑多少由宿主决定；历史行本身不改写。会话级范围操作只有两个显式入口：`rewind`（回收，物理截断到某一轮起）与 `fork`（分叉，复制前缀）
- 多供应商 SDK：内置一种协议（OpenAI 兼容 SSE），其余后端实现 `Llm` trait

## 十八、模型面文案

发给模型的文本有英文（`Lang::En`）与中文（`Lang::Zh`）两套：工具描述、参数 schema 的 `description`、错误回执、结果标记（`[共 N 项]`、`[已截断 …]` 一类）。默认英文，一次链式调用切中文：

```rust
let out = Agent::ask("…").tool(Bash::new()).use_zh().run().await?;
```

- 语言在构造期决定，之后的每次 `run()` 都用它；不做运行期热切换。
- 库不推断「哪种模型配哪种语言」：模型命名、网关改写、新模型出现都是应用端知识，库只提供两套文字和一个开关。中文模型调 `use_zh()`，英文模型不调。
- 自定义 `Tool` 的 `description(&self, lang)` / `parameters(&self, lang)` 收 `Lang`，由实现自己决定是否两套。
- CLI 输出、`Error` 的 `Display`、日志属宿主可见面，不进模型上下文，不做双语。

这套开关的判据见 [../AGENTS.md](../AGENTS.md) 文案段与 `src/lang.rs`。

## 十九、配套示例

| 示例 | 内容 | 运行 |
|---|---|---|
| `examples/usage_guide.rs` | 最小循环、事件订阅、工具与终局处理 | `cargo run --example usage_guide` |
| `examples/model_params.rs` | `ModelParams` 限长、采样参数、`extra` 端点专有键透传与 `usage` 打印 | `cargo run --example model_params` |
| `examples/stream.rs` | 流式打印思考与回答增量 | `cargo run --example stream -- "你好"` |
| `examples/custom_tool.rs` | 自定义工具与 `cx.get` 取值 | `cargo run --example custom_tool` |
| `examples/tool_guide.rs` | 参考工具集装配（`Toolkit` / `Preset`） | `cargo run --example tool_guide -- --check` |
| `examples/hooks.rs` | 钩子基础示例 | `cargo run --example hooks -- "问题"` |
| `examples/hook_guide.rs` | 钩子优先级、Append / Abort / Fail | `cargo run --example hook_guide -- --abort` |
| `examples/session.rs` | `session.run(agent)` 与会话恢复 | `cargo run --example session -- 你好` |
| [ratom-inpage](https://github.com/DotNetAge/ratom-inpage) | 独立项目：页内助手 `mount()` 一行挂载 + 悬浮面板 + 页面与 JS 工具（wasm 目标） | 构建与运行见其 [README](https://github.com/DotNetAge/ratom-inpage/blob/main/README.md) |

真实端点运行示例：

```bash
RATOM_MODEL=qwen3.5:2b cargo run --example usage_guide
```

真机集成测试（不设 `RATOM_BASE_URL` 时各自跳过，不触网）：

```bash
RATOM_BASE_URL=http://localhost:11434/v1 cargo test --test live
RATOM_BASE_URL=http://localhost:11434/v1 RATOM_MODEL=minicpm-v4.6:latest \
  cargo test --features tools --test live_multi_agent -- --nocapture --test-threads=1
```
