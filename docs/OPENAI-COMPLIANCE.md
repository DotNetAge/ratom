# OpenAI Chat Completions 合规审计（ratom 0.3.0）

> **2026-12-29 重查**（内核退避重发与 `Event::LlmRetry` 落地之后）：线格式面没有新增不合规项——退避只改「何时重发」，不改任何请求/响应字段。本轮补了两条此前表里没有的行：`tools[].function.strict`（不做，见下）与 `finish_reason` 的判定边界（不是线格式问题，是语义归属）。逐条依据仍是下面五个类型文件 + 本仓代码，未凭记忆。

这份表回答一个问题：**ratom 的 `llm` 与 `message` 两面，对 OpenAI `chat.completions` 线格式还有哪些没对齐、哪些刻意不做。** 逐字段列出，不写「大概支持」。

审计依据是一手类型定义，不是记忆或二手文档。以下字段名逐字取自 `openai-python` 仓库里由 OpenAPI spec 生成的类型文件（2026-12-29 抓取）：

| 文件 | 用途 |
|---|---|
| `types/chat/completion_create_params.py` | 请求参数全集 |
| `types/chat/chat_completion_chunk.py` | 流式分片 |
| `types/chat/chat_completion_message.py` | 非流式 assistant 消息 |
| `types/completion_usage.py` | 用量与明细 |
| `types/chat/chat_completion_content_part_image_param.py` | 图片分片 |

来源前缀：`https://raw.githubusercontent.com/openai/openai-python/main/src/openai/`。

状态标记：

- **已支持**：有类型化字段，能编码/解码，有测试。
- **本轮补齐**（0.3.0）：以前缺，现在有。
- **经 `extra` 透传**：仍是顶层键，但内核不为它建类型（非标准或极少用）。
- **不做**：刻意不实现，理由写在表下。

## 一、请求参数

| 参数 | 状态 | 说明 |
|---|---|---|
| `model` | 已支持 | `ChatRequest.model` |
| `messages` | 已支持 | `Vec<Message>` |
| `tools` | 已支持 | `Vec<ToolSpec>`，空则不发送；线形 `{type:"function",function:{name,description,parameters}}` |
| `tools[].function.strict` | 不做 | Structured Outputs 的「参数一定合法 JSON」保证。内核的工具参数本来就按「可能坏」处理：`parse_args` 失败会作为工具错误回给模型并让它改（`agent.rs` 的 `invalid_tool_arguments_are_reported_without_calling_tool`）。真要 strict，得先给 `ToolSpec` 加字段、再假定所有端点都支持它——Ollama/vLLM 多数不认，开了反而 400。宿主确需可经 `extra` 之外的自家工具定义自己拼（内核不拦 `parameters` 里的 `additionalProperties:false` 写法） |
| `tool_choice` | **本轮补齐** | `ToolChoice`：`auto`/`none`/`required`/`function{name}` |
| `parallel_tool_calls` | **本轮补齐** | `Option<bool>` |
| `temperature` | 已支持 | `ChatRequest.temperature` |
| `top_p` / `top_k` / `seed` / `stop` / `presence_penalty` / `frequency_penalty` | 已支持 | `ModelParams`；`top_k` 为厂商扩展 |
| `logit_bias` | **本轮补齐** | `BTreeMap<String,i32>` |
| `max_tokens` | 已支持 | OpenAI 已弃用，仍发送 |
| `max_completion_tokens` | **本轮补齐** | 独立键，不与 `max_tokens` 互替 |
| `response_format` | **本轮补齐** | `text` / `json_object` / `json_schema{name,schema,strict,description}` |
| `reasoning_effort` | **本轮补齐** | `none`/`minimal`/`low`/`medium`/`high`/`xhigh`/`max` |
| `verbosity` | **本轮补齐** | `low`/`medium`/`high` |
| `service_tier` | **本轮补齐** | `auto`/`default`/`flex`/`scale`/`priority`/`fast` |
| `store` | **本轮补齐** | `Option<bool>` |
| `metadata` | **本轮补齐** | `BTreeMap<String,String>` |
| `safety_identifier` | **本轮补齐** | `Option<String>` |
| `prompt_cache_key` | **本轮补齐** | `Option<String>` |
| `stream` / `stream_options` | 已支持 | 恒 `stream:true`，`stream_options.include_usage:true` |
| `enable_thinking` | 厂商扩展 | 非 OpenAI 字段，`thinking(false)` 时省略 |
| `n` | 不做 | 内核一轮只消费一条 assistant 消息（`choices[0]`）。多候选要么落成新消息类型，要么让宿主自己跑多次；两者都不该由内核替宿主选 |
| `logprobs` / `top_logprobs` | 不做 | 概率数据在 `Chunk` 里没有承载位。加了就要连 `Message` 一起改（概率属于「这一次生成的证据」，不属于消息正文），等有真实需求再设计 |
| `modalities` / `audio` | 不做 | 音频输出需要音频分片通道（`delta.audio`），内核目前只处理文本/思考/工具/拒答 |
| `prediction` | 不做 | 推测输出（predicted outputs）与 `accepted/rejected_prediction_tokens` 配对使用；内核只记后者的计数，不构造前者 |
| `prompt_cache_options` / `prompt_cache_retention` | 不做 | 缓存策略属端点运营参数，`prompt_cache_key` 已足够表达「同一份前缀」 |
| `web_search_options` | 不做 | 端点能力开关，跨厂商语义不一致；宿主需要就经 `extra` 透传 |
| `moderation` | 不做 | 请求侧审核配置，与内核的「一次生成」语义无关 |
| `user` / `functions` / `function_call` | 不做 | 官方已标记弃用，分别由 `safety_identifier`+`prompt_cache_key` 与 `tools`/`tool_choice` 取代 |

**保留键**：上述所有已类型化顶层键（26 个）不允许经 `extra` 出现，发请求前本地报 `LlmError::Protocol`。`extra` 只留给端点专有键（如 Ollama 原生 `/api/chat` 的 `think`）。

## 二、消息（请求侧与响应侧共用 `Message`）

| 部分 | 状态 | 说明 |
|---|---|---|
| `role` | 已支持 | `system`/`developer`/`user`/`assistant`/`tool` |
| `content`（字符串或分片数组） | 已支持 | 单个 `Part::Text` 发字符串，混合内容发数组 |
| `content[].type=text` | 已支持 | `Part::Text` |
| `content[].type=image_url` | 已支持 | `Part::Image` → `data:{mime};base64,...` |
| `content[].type=input_audio` | 不做 | 需端点音频端点与 `modalities` 支持；内核无音频承载位（`Chat` 走文本+图） |
| `content[].type=file` | 不做 | 需 OpenAI 文件上传通道（`purpose=user_data` 换取 `file_id`）；本地文件内核已用 base64 图片/文本直读 |
| `image_url.detail` | **本轮补齐** | `auto`/`low`/`high`/`original`；`None` 时整个 `detail` 键省略 |
| `tool_calls` | 已支持 | `id` / `type:"function"` / `function{name,arguments}`，`arguments` 原样字符串 |
| `tool_call_id` | 已支持 | `role=tool` 必带 |
| `refusal` | **本轮补齐** | 与 `content` 分列；`delta.refusal` 不并进正文 |
| `reasoning_content` | 厂商扩展 | DeepSeek/Qwen 回传要求，`.echo_reasoning(false)` 时不发 |
| `annotations` | 不做 | 引用标注需要额外的引用模型（来源、区间），内核没有承载位；有需求应做成宿主侧装饰 |
| `audio`（消息内） | 不做 | 与 `modalities: audio` 同批 |
| `name` | 不做 | 多参与者场景（`name` 区分同名角色）内核不用；`role` 已足够 |

## 三、流式分片

| 分片字段 | 状态 | 说明 |
|---|---|---|
| `delta.content` | 已支持 | `Chunk::Content` → `ContentDelta` |
| `delta.reasoning_content` / `delta.reasoning` | 已支持 | serde `alias` 同时接受，`Chunk::Thinking` |
| `delta.refusal` | **本轮补齐** | `Chunk::Refusal` → `RefusalDelta`；以前被错映射成 `Content` |
| `delta.tool_calls[]` | 已支持 | 按 `index` 合并，`id`/`name` 覆盖，`arguments` 追加 |
| `delta.role` | 忽略 | `WireDelta` 不声明该字段，serde 丢弃未知键（角色由上下文决定，用不上） |
| `delta.function_call` | 不做 | 官方弃用，用 `tool_calls` |
| `finish_reason` | 已支持 | `stop`/`length`/`tool_calls`/`content_filter`/`function_call` 原样透传；**判定权在 `AfterLlm` 钩子**（`AfterLlm.finish_reason`），内核不据它改流程——下一轮走不走只看有没有 `tool_calls`。`length`（被截断）与 `content_filter`（被拦）内核不会报警，钩子不处理就是静默；`length` 且参数被砍半时，工具侧会以「参数解析失败」回给模型让它重写，所以不会崩、但会多烧一轮 |
| `finish_reason` 为空串 | 已支持 | 流未给 `finish_reason` 时按正常结束处理 |
| `usage`（尾帧） | 已支持 | `stream_options.include_usage` 时出现，`Chunk::Done.usage` |
| `id` / `created` / `model` / `object` | 不解析 | 响应信封字段，`WireChunk` 只声明 `choices` / `usage` / `error`，其余键由 serde 丢弃。要留证（例如记 `id` 做对账）就在 transport 层抓原始字节，内核不替宿主存这段话 |
| `system_fingerprint` | 不做 | 属「端点侧模型版本指纹」，内核不做模型版本判定 |
| `service_tier`（响应侧） | 不做 | 响应里回报实际档位；内核只发请求，不用回读值做决策 |
| `obfuscation` | 不解析 | 分片混淆字段，只为流量混淆存在，对语义无影响，serde 直接丢弃 |
| SSE `error` 帧 | 已支持 | → `LlmError::Protocol` |
| `[DONE]` | 已支持 | 归一化为 `Chunk::Done` 恰好一次 |

## 四、用量（`Usage`）

| 字段 | 状态 | 说明 |
|---|---|---|
| `prompt_tokens` / `completion_tokens` / `total_tokens` | 已支持 | 三条总数 |
| `prompt_tokens_details.cached_tokens` | **本轮补齐** | `usage.cached_tokens()`；计费打折依据 |
| `prompt_tokens_details.cache_write_tokens` | **本轮补齐** | 缓存写入计价 |
| `prompt_tokens_details.audio_tokens` / `image_tokens` / `text_tokens` | **本轮补齐** | 分模态计量 |
| `completion_tokens_details.reasoning_tokens` | **本轮补齐** | `usage.reasoning_tokens()` |
| `completion_tokens_details.audio_tokens` / `text_tokens` | **本轮补齐** | 同上 |
| `completion_tokens_details.accepted_prediction_tokens` / `rejected_prediction_tokens` | **本轮补齐** | 推测输出计价 |

明细全部是 `Option<u32>`：**`None` 表示端点没报，不等于 0**。计费侧在 `None` 时按全价算，不能假设「没报就是没缓存」。跨轮累加走 `AddAssign`，逐字段相加（`None + Some(x) = Some(x)`，`None + None = None`）。

## 五、刻意不做的边界（汇总）

三类分明：

1. **协议里没有的概念**：工具执行输出的增量。OpenAI 的 `role=tool` 消息是整段，流式只发生在模型侧。ratom 的 `ToolOutputDelta` 是**事件层**能力，给观察者看过程，不进消息、不落盘（`DESIGN.md` 决策 19）。把它塞进 `role=tool` 就是伪造协议。
2. **需要新增承载位的**：`n`、`logprobs`/`top_logprobs`、`modalities`/`audio`、`prediction`、`annotations`。每一项都要在设计里加一个新维度（多候选、概率、音频、推测、引用），不是「补个字段」的事，所以明确列出不做，而不是含糊地经 `extra` 发过去让端点忽略。
3. **端点运营/厂商语义的**：`prompt_cache_options`/`prompt_cache_retention`、`web_search_options`、`moderation`、`system_fingerprint`、响应侧 `service_tier`、`obfuscation`。宿主需要就直接经 `extra` 透传或自己读原始流，内核不为它们建类型。

## 六、怎么复核这张表

1. 取当前官方类型文件（上面五个 URL），对照本表逐行看字段名是否一致；官方改名或加字段时，本表要在同一个提交里更新。
2. 请求侧：`cargo test --all-features --lib llm::openai` 里的 `openai_typed_params_serialize_in_the_documented_shapes` 对 19 个键逐个断言线形；`empty_extra_emits_no_key_and_keeps_legacy_key_set` 守护「缺省请求体与旧版逐键等价」。
3. 响应侧：`refusal_chunk_and_usage_details_are_normalized` 断言拒答走独立通道且 `cached_tokens` / `reasoning_tokens` 可读；`image_detail_is_sent_only_when_set` 断言 `detail` 只在设置时上线。
4. 保留键：`validate_extra` 的单测逐键拒绝 26 个保留键与空键。

未实测的项：`tool_choice` 的 function 形式、`response_format` 的 `json_schema`、`reasoning_effort` 的 `xhigh`/`max`、`service_tier` 的 `flex`/`scale`/`priority`/`fast` 只做到「线形正确」，**没有在本机 Ollama 上逐个打过**（`CLI.md` 的实测表也只覆盖七个采样键与 `reasoning_effort:"none"`）。标「未验」，不等于端点支持。
