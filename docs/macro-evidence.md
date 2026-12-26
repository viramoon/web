# 公告前候选证据与共用额度

根据 [ADR-0006](adr/ADR-0006-macro-evidence.md)，Web 通过独立本机命令收集有公开来源的候选材料，默认关闭。常规外部日历仍由 Web 服务每四小时至多刷新一次。事件命令由 Fertile 根据已核实的官方日程唤醒。两者共用 PostgreSQL 账本、Responses API、网页搜索和结构化输出。Finance 官方采集、手工导入、历史回放和研究节点独立运行。

## 开启前核对

1. 用 Web 专用运行账户及独立数据库。在迁移前保全一致性快照，用 `web migrate` 追加迁移 `20261226010000`。新表 `app.macro_evidence` 记录快照幂等键、请求摘要、执行租约、尝试次数和候选缓存。既有 `app.market_calendar_budget` 及当月预留原样保留。候选可能包含受限证据，先核实采集、保存与备份许可。
2. 核对采集域名白名单和公开可用性，禁止绕过付费墙。按[官方费率](https://openai.com/api/pricing/)核对获准模型、不打折的最高输入和输出单价、网页检索费、模型单轮计费输入上限及检索附加费用。无法核实则保持关闭。程序不购买数据。
3. 常驻 Web 和事件命令用同一个数据库、费率及项目外预留。事件命令可接收独立 Web 环境文件，要求本用户所有、0600、实体单链接文件，每行一个 `KEY=VALUE`，无需引号或 shell 展开。给出该路径后，命令只读取文件中的设置。Fertile 只传绝对路径，不读取 Web 凭据正文。

| Web 设置 | 含义 |
| --- | --- |
| `DATABASE_URL` | 已迁移的同一 Web 专用 PostgreSQL。禁止在日志或候选包保存。 |
| `WEB_OPENAI_CALENDAR_KEY_FILE` | 本用户所有的 0600 实体单链接密钥文件绝对路径。 |
| `WEB_OPENAI_CALENDAR_MODEL` | 经批准的精确模型名。 |
| `WEB_OPENAI_CALENDAR_RESERVE_MICROUSD` | 每次请求的保守预留，整数 1 到 100000000。实际取它与下面公式的较大者。 |
| `WEB_OPENAI_RATE_CARD` | 单行 JSON，必填 `model`、`valid_until`（RFC3339）、`input_per_million_microusd`、`output_per_million_microusd`、`search_microusd`、`max_input_tokens`。金额及数量须为正整数。模型不符、到期不足一分钟、费用未知或溢出时，两种付费任务均停用。 |
| `WEB_OPENAI_OTHER_RESERVED_MICROUSD` | 项目内其他用途的月预留，默认 0。仅能限制经过此账本的调用，项目侧仍须监控。 |
| `WEB_MACRO_EVIDENCE_ENABLED` | 仅 `1` 开启事件命令。 |

费率单位为微美元，两项 token 费率均按一百万 token，检索费按单次。输入上限须覆盖整轮可计费上下文及检索内容。按三次搜索和至多四轮上下文、总输出上限 6000 token 预留。采用整数向上取整，失败、超时、限流、进程中止均保留预留。HTTP 客户端禁止自动重试和重定向。

~~~text
输入费分子 = 4 × max_input_tokens × input_per_million_microusd
输出费分子 = 6000 × output_per_million_microusd
保守估值 = ceil((输入费分子 + 输出费分子) / 1000000) + 3 × search_microusd
~~~

UTC 自然月上限 100000000 微美元，先扣除其他用途预留。幂等核验和条件累加在同一事务执行，账本不可用时不调用。达到 80% 告警，低优先级汇总不能使用最后 20%。新月份按新行累计，部署和重启不会清零。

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
- 事件、系列、目标期、窗口、任务和带时区的计划时刻共同固定快照；`weekly` 对应纽约当地周一开始的一周，其他非 `pre_release` 窗口按纽约当地日期区分。改期保留原快照，同键变更白名单或单位返回 `binding_conflict`。重复成功命中原缓存，捕获时间不变。并发或过早重试返回 `busy`。中断后等待两分钟租约到期，明确失败至少等一分钟。每次重试重新预留，过期尝试不能覆盖新结果。
- 标准输出仅报告状态、脱敏错误、已预留额、可用额、告警与可得用量。未找到证据为 `missing`，不补零。预期检索仅发现改期或撤回时也报告缺失，保留这类材料待复核。余额不足为 `budget_exhausted`，低优先级延后为 `deferred`，过期为 `late`，上游异常为 `failed`。配置、密钥、账本或交接文件异常时非零退出。常规日历及事件任务相互独立。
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

使用临时 PostgreSQL 运行 `cargo test --locked --lib calendar_ai` 和 `cargo test --locked --test api postgres_integration_migration_upgrades_existing_schema`。合成并发例将既有预留设为 99.70 美元，日历和事件各请求 0.20 美元，最多放行一个。不得用真实密钥测试。获权主机还要独立验证域名许可、检索引用、实际账单、限流与送达时延。

停用时先停止调度和 Web 外部拉取，保存本月累计、未决尝试及授权快照。新表为增量迁移。回退按[含新增迁移的发布回退](../RUNBOOK.md#含新增迁移的发布回退)恢复到独立实例。恢复旧库后暂停付费请求，核对备份后新增预留，确保累计不低于停机前再启用，防止月内重复消费。撤权后按来源条款处理私有候选、缓存及备份，通知 Finance 核对受影响绑定。
