# 公告候选检索与 OpenAI 每日用量

Web 的外部日历每四小时至多刷新一次。独立命令 `web macro-evidence` 默认关闭，由 Fertile 根据已核实的官方日程唤醒。两者通过 Responses API 搜索公开信息，按 UTC 日合计用量。Finance 官方采集、手工导入和研究节点独立运行。

[Web #190](https://github.com/viramoon/web/issues/190) 取消本地每月 100 美元上限、预留和 80% 低优先级限制，无需切换模式。旧账本满额也不再阻止请求。启用前请核对提供方项目的可用余额和费用告警。

## 开启前核对

1. 先暂停两类请求、备份数据库并执行 `web migrate`。核对迁移 `20261228000000` 及[数据库权限](database.md#公告候选和每日用量)。升级后，旧月限导致的日历暂停解除。
2. 核对来源域名、采集和备份许可及[官方费率](https://openai.com/api/pricing/)。禁止绕过付费墙。费率或授权无法核实时保持关闭。
3. 常驻 Web 和事件命令使用同一数据库、模型和费率。事件命令可接收独立的私有环境文件，要求本用户所有、0600、实体单链接文件，每行一个 `KEY=VALUE`，无需引号或 shell 展开。传入路径后只读取该文件中的设置。

| Web 设置 | 含义 |
| --- | --- |
| `DATABASE_URL` | 已迁移的 Web 专用 PostgreSQL。禁止在日志或候选包保存。 |
| `WEB_OPENAI_CALENDAR_KEY_FILE` | 本用户所有的 0600 实体单链接密钥文件绝对路径。 |
| `WEB_OPENAI_CALENDAR_MODEL` | 经批准的精确模型名。 |
| `WEB_OPENAI_RATE_CARD` | 单行 JSON，必填 `model`、`valid_until`（RFC3339）、`input_per_million_microusd`、`output_per_million_microusd`、`search_microusd`、`max_input_tokens`。必填费率和数量均为正整数。可选 `cached_input_per_million_microusd` 取 0 到普通输入单价之间的整数，缺省按普通输入单价。 |
| `WEB_MACRO_EVIDENCE_ENABLED` | 仅 `1` 开启事件命令。 |

旧配置可保留 `WEB_OPENAI_CALENDAR_RESERVE_MICROUSD` 和 `WEB_OPENAI_OTHER_RESERVED_MICROUSD`，Web 忽略这两项。模型名不符、费率有效期剩余不超过一分钟或单次费用上界计算溢出时停止付费请求。上界按最多三次搜索、四轮输入和总输出 6000 token 校验，每轮输入上限须覆盖检索内容。HTTP 客户端禁止自动重试和重定向。

## 查询最近 30 天

仅需设置只读角色的 `DATABASE_URL`，运行 `web openai-usage`。命令查询 `app.openai_usage_30d`，不发起外部请求。JSON 数组按日期升序列出前 30 个完整 UTC 日，今天不在其中。没有记录的日期保留 `day`（`YYYY-MM-DD`），其他字段为 `null`。

| 字段 | 如何解读 |
| --- | --- |
| `attempts`、`measured` | 按 UTC 日登记的尝试数、收到可计量回执的次数。请求发送前先登记，命中本地缓存不计。 |
| `exhausted` | 提供方明确返回 HTTP 429 且错误码为 `credit_balance_exhausted` 的次数。其他 429 按普通失败处理。 |
| `unknown_attempts` | 尝试数减去可计量数和余额耗尽次数。超时、中断或回执不完整时可能大于零，此时费用只覆盖已计量部分。 |
| `input_tokens`、`cached_input_tokens`、`output_tokens`、`search_calls` | 输入总量、其中命中缓存的输入量、输出量和网页检索次数。 |
| `estimated_microusd`、`estimated_usd` | 按次累计的微美元数和美元十进制字符串。有未知尝试且无可计量回执时两者均为 `null`，当天全部因余额耗尽被拒时为零。 |

每次请求先合计普通输入、缓存输入、输出和检索费用，向上取整到微美元后再计入当天。token 单价按每百万个 token 计，检索单价按次计，两者单位均为微美元。

~~~text
普通输入量 = 输入总量 − 缓存输入量
单次估算 = ceil((普通输入量 × 普通单价 + 缓存输入量 × 缓存单价 + 输出量 × 输出单价) / 1000000)
         + 检索次数 × 检索单价
~~~

费用按回执统计，候选解析失败也可能产生费用。统计只覆盖该数据库中两类 Web 请求。核对项目总支出时以提供方账单为准。旧月度预留无法推算历史用量。

## 任务与回执

~~~sh
web macro-evidence /private/job/JOB.json /private/job/OUT.json /private/web.env
~~~

任务为 0600 JSON，输出所在目录须本用户所有、0700。省略末尾的环境文件路径时仅使用当前 Web 进程的环境变量。下例域名保留给合成测试。

~~~json
{
  "event_id": "synthetic-01",
  "window": "pre_release",
  "task": "expectation",
  "series": "SYN",
  "period": "2026-11",
  "unit": "percent",
  "scheduled_at": "2026-12-31T13:30:00Z",
  "allowed_domains": ["publisher.invalid"]
}
~~~

- `window` 为 `pre_release`、`pre_market`、`after_close`、`follow_up` 或 `weekly`，`task` 为 `expectation`、`review` 或 `summary`。Fertile 在重要公告前 15–30 分钟安排 `pre_release`。命令对事前预期和发布前窗口分别核对派发及收到材料的时刻，达到计划发布时间即拒绝作为事前材料。
- 事件、系列、目标期、窗口、任务和带时区的计划时刻共同固定快照。`weekly` 对应纽约当地周一开始的一周，其他非 `pre_release` 窗口按纽约当地日期区分。改期保留原快照，同键变更白名单或单位返回 `binding_conflict`。重复成功命中原缓存，捕获时间不变。并发或过早重试返回 `busy`。中断后等待两分钟租约到期，明确失败至少等一分钟。重试发出新请求时单独计量，过期尝试不能覆盖新结果。
- 标准输出含 `status`、`reason` 和 `usage`，已移除预留额、可用额和预算告警。未找到证据为 `missing`，不补零。预期检索仅发现改期或撤回时也报告缺失，保留材料待复核。过期为 `late`。提供方余额耗尽时返回 `failed`，原因为 `credit_balance_exhausted`。配置、密钥、数据库或交接文件异常时非零退出。
- 成功或明确缺失时，Web 原子发布 0600 `macro-candidates.v1` 文件，已有不同内容禁止覆盖。输出含 `snapshot_id`、`job`、`captured_at`、`review=pending`、`usage` 和 `candidates`。候选含发布方、经搜索结果引用且域名获准的 HTTPS 链接、原始数值文本、单位、目标期、口径、可空的原发布时间与证据摘录。限定无查询参数、无片段和无凭据的链接。冲突候选并存。`evidence_sha256` 是候选记录的摘要，不能证明原网页内容。不得把候选、模型预测或未核日历直接写成首报、市场共识或交易信号。

## 人工复核与 Finance 交接

复核人员核实原件、时区、许可、来源、目标期、原始单位、调查口径和实际发布时间，核对捕获时间严格早于真实发布。若提前公布，错过的事前预期保持缺失。明确区分问卷、模型预测、事后回查和计划变更。逐条形成 0600 `macro-evidence.v1` 文件，独立保留原始证据摘要和复核记录。

| 复核后字段 | 核对规则 |
| --- | --- |
| `source / series / measure / period / release_id / snapshot_id` | 分别为授权源、登记系列、口径、目标期、原事件 ID、原快照标识。 |
| `kind / value / unit` | 区分 `forecast`、`retrospective`、`survey`、`nowcast`，保留原始精确十进制文本与单位。事后材料只归入 `retrospective`。 |
| `method` | 按原件独立复核。候选的 `basis=forecast` 或 `review` 不可直接用作方法。Finance 的 `forecast` 仅接受 `consensus`、`analyst_consensus`、`survey_consensus`、`market_consensus` 或 `estimate`。 |
| 改期与撤回 | `schedule_moved` 必须填写原计划 `details.previous_scheduled_ns` 与不同的新 `scheduled_ns`。改期与 `withdrawn` 的 `value` 均填 `null`。 |
| 缺失证据 | 搜索无结果时保留缺失，禁止自动生成中断事件。只有独立复核确认缺报才提交 `kind=estimate_missing` 和 `value=null`。 |
| `source_ref / publisher / evidence_sha256` | 公开原始来源链接、发布方和复核过的原件摘要。 |
| `captured_ns / scheduled_ns / published_ns` | 捕获、计划和可选的公开时刻，分别用带时区原始值换算 UTC 纳秒文本。已知公开时刻不能晚于捕获，预期捕获必须早于计划公布。首次入库时刻由 Finance 记账。 |
| `license / review_ref / reviewed / details` | 登记许可、独立复核凭据、审核结果为真、可选文本字典。EPS 对齐时还需核实发行人、财期、币种、拆股及 EPS 口径。 |

由 Finance 专用运行环境执行 `scripts/finance-macro --config CFG --series ALIAS import-evidence --archive PRIVATE_JSON`，沿用受控收件和后续发布、恢复流程。预期缺失不阻塞实际数值或修订。跨来源不直接计算意外值。

## 离线验证与回退

在临时 PostgreSQL 和本地替身上运行以下测试，核对满额旧账本、并发请求、缓存命中、缺失回执、余额耗尽和 UTC 日期边界。禁止使用真实密钥。

~~~sh
cargo test --locked --lib calendar_ai
cargo test --locked --test api postgres_openai_usage
cargo test --locked --test api postgres_integration_migration_upgrades_existing_schema
~~~

回退前停用外部拉取和事件调度，保存每日用量、未决尝试和授权快照。按[含新增迁移的发布回退](../RUNBOOK.md#含新增迁移的发布回退)恢复到独立实例。旧版仍依赖原预留设置，且无法看到升级后的请求。对照提供方账单核实费用及未决请求，再决定是否恢复调用。撤权后按来源条款处理私有候选、缓存及备份，通知 Finance 核对受影响绑定。

## 上市事件

主机优先读取官方名录和获准的证券定义。常规新增、换月、到期及行权价变化由确定性规则处理，无需模型。只有主机单独获准检索、确定性规则无法核对的公开事件，才可从本机调用 `web listing-candidate WEB_ENV`。没有公开 HTTP 路由。

专用配置文件沿用上述密钥、数据库、模型、费率和预算核验，另需显式设置 `WEB_SECURITY_EVIDENCE_ENABLED=1`。缺失许可、费用未知或无法预留时保持关闭。标准输入最多 1024 字节，仅含公开的 `symbol`、`issuer`、`market` 和 `day`。不接受持仓、策略、凭据或任意网址。

候选核对使用限定官方域名的必需搜索和严格结构回包。拒答、日期冲突、伪造来源、市场不符、歧义及额外字段均不能通过。模型结果只作候选，主机还须用独立官方原文、证券身份和生效日期核对。任何失败都不能据此删除此前的证券、授予权限或生成交易信号。停用专用开关即可关闭此项，不改变日历服务。运行 `cargo test --locked calendar_ai::listings` 用进程内合成样例复核，无需真实密钥或外部请求。
