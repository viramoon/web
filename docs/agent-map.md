# Web 模块、数据与验收地图

从 [Fertile 总览](https://github.com/viramoon/fertile/blob/main/docs/agent-map.md) 找部署、采集、存储与发布，从 [Finance 模块地图](https://github.com/viramoon/finance/blob/main/docs/agent-map.md) 和[数学索引](https://github.com/viramoon/finance/blob/main/docs/math-index.md) 查研究、时点及交易算法，从 [Frontend 地图](https://github.com/viramoon/frontend/blob/main/docs/agent-map.md) 查页面和客户端。Web 负责 HTTP 网关、受限业务数据与 SPA。浏览器只访问 Web。初始化 issue #1 的纯文档范围只限初始化分支。

## 共用约定

下表省略 `src/` 和 API 前缀 `/api/v1`。可用表示本仓存在经测试的路径。需配置表示还依赖运行环境、许可、上游或数据。实验性和计划中均不能作为生产能力。逐操作的 schema、状态码和容量见 [API](api.md) 与[导出快照](../openapi/web.openapi.json)。默认值及环境覆盖见[配置表](../config/README.md)。角色、迁移与恢复见[数据库](database.md)和[运行手册](../RUNBOOK.md)。

* 管理员走 Bearer 或同源管理会话，受保护数据禁止缓存。Cookie 写入检查 Origin 和 CSRF，WebSocket 握手要求明确 Origin。管理员身份不能替代数据展示、记录或计算许可。阈值、时间窗、限额和拒绝响应以对应 API 条目为准。
* 金额、数量、价格、费率使用原有精确十进制类型或十进制字符串，长整数按契约保留文本。UTC 时间戳按字段区分 RFC3339、整秒与纳秒，交易日按指定市场日历。缺失为 `null` 或显式状态。Web 不用显示文本反推交易数值，不补零，不自行重建交易日、研究标签或显著性。
* 下表最后一列给出合成测试过滤词。仓库根目录用 `cargo test --workspace --locked -- 过滤词` 定位，再跑全套。涉及 PostgreSQL 的测试用普通用户、独立本机临时端口。Python 用例和命令见末节。所有外部配置、模拟上游及示例只用于隔离环境。

## 进程、身份与存储

| 状态和入口 | 调用、存储、权限与最小检查 | 失败与恢复 | 过滤词 |
| --- | --- | --- | --- |
| 可用 · `main.rs::run`、`lib.rs::router_with_market_reconciliation`、`config.rs`、`telemetry.rs::init` | `web serve` 载入基础配置和 profile，组装路由、限额、后台任务及退出信号。`GET /healthz/live`、`/healthz/ready` 和系统状态公开。日志限固定类别、请求 ID 和路由模板 | 数据库或静态入口失败时未就绪。Finance 默认可降级，`WEB_REQUIRE_FINANCE=true` 后必需。检查版本、配置和依赖 | `health` |
| 需配置 · `database.rs::Database::{monitor,migrate}`、`database/` | `web migrate` 或启动自动迁移。SQLx 连接 `DATABASE_URL` 指向的专用 PostgreSQL。时间戳 [migrations](../migrations/README.md) 单向增加，`.sqlx/` 为离线元数据 | 迁移失败保留审计。升级前保全一致备份，回退迁移需切换已恢复的独立实例 | `database` |
| 需配置 · `spa.rs::{serve,available}` | Web 托管 `WEB_STATIC_ROOT` 下的前端发布文件。浏览器导航读 `index.html`，静态资源与接口分开 | 入口缺失检查构建与当前发布指针。私有文件始终放树外 | `spa` |
| 需配置 · `auth.rs::{create_session,renew_session,delete_session,capabilities}`、`sse_session.rs::supervise` | 0600 管理秘密文件。会话、写额度仅内存，默认 TTL 3600 秒（1–86400），主动操作滑动续期、后台轮询不续期。`GET /me/capabilities` 区分匿名和管理身份并返回剩余秒数，登出或轮换立即撤销。受保护长连接复查会话 | 401 重新鉴权并清理失效 Cookie，403 核对 Origin 与站点，429 等待限额恢复。重启需重新登录 | `session` |
| 需配置 · `finance.rs::Finance::{probe,read,write}`、`circuit.rs` | 路由经生成客户端访问 `FINANCE_BASE_URL`，默认回环。研究、行情和账户熔断边界分开，雷达可独立。`GET /system/status` 先查依赖，`finance.circuits` 给出四路阶段与连续失败数。幂等读按配置重试，写入单次转发 | 502 核契约，503 查熔断和读源，504 先回查再决定重试。不上送未知认证材料 | `finance` |
| 可用 · `blog/mod.rs::routes` | 公开 `GET /blog/posts?limit=1`、按 slug 读正文。受控数据库角色维护已发布、定时或撤下文章，UTC 发布时点，纯文本 | 404 核状态与发布时间，503 恢复数据库 | `blog` |
| 需配置 · `accounts.rs::read`、`portfolio.rs::portfolio` | 组合与账户页管理员只读 `/accounts` 和组合快照。双方 `FERTILE_ENABLE_ACCOUNTS=1` 才启用，要求回环。上游负责采集、币种、估值、账户日和持仓 | 断开状态也可返回 200。核对双端开关、账户范围、最后可用余额与时间，禁止推导实时交易能力 | `account` |
| 需配置 · `subaccounts.rs::account_routes`、`subaccounts.rs::execution_routes` | 双端启用账户后，管理员可[调整分配、绑定、模式与策略或停发新单](api.md#多账户虚拟子账户父子双层风控与三级停发新单围栏)。Live 还需有效授权，网关不直接下单或撤单 | 写入超时先按账户和幂等键查详情与审计，停发后另查在途单和持仓 | `subaccounts` |
| 需配置 · `strategy_lab/account_strategies.rs::read` | 持有者读 [账户策略与回执](api.md#账户执行回执)。同一摘要可用于 Paper 和 Live。绑定与换绑须核对完整摘要，启用还须核对修订号 | 未核验或观察受阻时保留原状态和原因，检查私有实验室、主机授权及对应账户详情 | `account_strategies` |
| 需配置 · `subaccounts/audit.rs::audit` | 管理员读 `GET /accounts/subaccounts/audit`，按幂等键聚合 `app.subaccount_execution_audit` 并只返回白名单字段，支持账户、子账户、动作筛选与 `before` 游标。编译期 SQLx 查询登记在 `.sqlx/` | 403 核对双端开关，400 核对筛选，503 恢复数据库。读取不改台账 | `subaccounts::audit` |

## 行情、期权与消息

| 状态和入口 | 调用、存储、权限与最小检查 | 失败与恢复 | 过滤词 |
| --- | --- | --- | --- |
| 需配置 · `market.rs::status`、`market_reads.rs::wal_page`、`market_types.rs`、`market_event.rs`、`market_reads/` | 行情页读公开状态。管理员按许可读产品、WAL、投影、分钟历史、指标等。`GET /market/products` 先查许可，WAL 固定 `through` 上界。原始事件归 Finance，保留 schema 版本与精确文本 | 断档回查已提交偏移及来源。版本不支持拒绝解码，避免混用页边界 | `market_gateway` |
| 需配置 · `watchlists.rs::routes`、`market_preferences.rs::reconcile` | 自选写入 PostgreSQL，深度焦点按当前状态转发。管理员读 `/market/subscriptions`，后台定期对账 Finance 的订阅需求 | 名额不足核对拒绝项。需求转发失败核对实际订阅后接续 | `watchlist` |
| 需配置 · `market_options.rs::routes`、`market_options/{flow,interest,radar}.rs` | 管理员读期权链、希腊值、历史、深度、场所、预算、流观察和市场雷达。数据与展示许可归上游，见 [W8](api.md#w8-期权场所深度与券商线路) | 区分未授权、缺分区、未接读源及无记录。按产品和时间范围复查，不能用最新快照回填历史 | `market_options` |
| 需配置 · `market_stream.rs::routes`、`option_flow_stream.rs::routes`、`option_flow_stream/sse.rs`、`events.rs::routes` | 行情 WS、期权流 WS/SSE 与恢复快照、运维 SSE。管理员行情流以 [schema 和合成帧](api.md#w16-期权流推送与续传) 验证。事件通道逐源应用权限 | 过期会话重新登录。序列中断按重置原因取新快照，整帧校验后才展示 | `stream` |
| 可用 · `market_calendar.rs::calendar`、`market_calendar/schedule.rs` | 管理员读 `/market/calendar?from=2026-03-01&until=2026-03-04`。本地固定日历，UTC 半开区间与 IANA 换算。已核时点和规则提示分开 | 查 `coverage`。超出核验区间不猜假日或到期例外 | `market_calendar` |
| 需配置 · `web macro-evidence`、`calendar_ai/evidence.rs` | [独立事件检索与本机复核](macro-evidence.md)，与常规日历按 UTC 日汇总用量 | 默认关闭。先核对费率、域名、许可、快照幂等键与交接目录 | `calendar_ai` |
| 需配置 · `calendar_ai.rs::{run,external_calendar}`、`calendar_ai/openai.rs` | 后台读取已启用的外部提供方，按四小时间隔刷新缓存。管理员读 `/market/calendar/external`，与本地确定性日历分开 | 查断开、空、过期和上游余额耗尽状态。未经授权勿开启外部付费请求 | `calendar_ai` |
| 可用 · `web openai-usage` | [前 30 个完整 UTC 日的用量](macro-evidence.md#查询最近-30-天) | 只读 `app.openai_usage_30d`，先核对未知尝试数 | `postgres_openai_usage` |

### 合约名称与核验路径

- [名称投影](../src/market-names.json) 仅含公开语法、历史兼容名和策略摘要，不含持有者清单。按 `openapi/finance.commit` 检出 Finance 后运行 `python -B ../finance/scripts/export_market_reference.py --check src/market-names.json`。需更新时用相同导出器去掉 `--check`。`scripts/gen-finance-client.sh from-finance` 一并生成上游客户端和名称表，CI 从同一提交复核。
- [逐笔及金额](../src/market_options/radar/terms.rs) 和[时点叠加](../src/market_options/radar/watermarks/series.rs) 核对实际系列、底层、规格、可用时间和金额覆盖。见 [API 说明](api.md#本地期权研究与时点一致pit叠加)。回归可分别执行 `cargo test --locked watermarks_overlay`、`cargo test --locked market_controls`、`cargo test --locked exact_contract_amount`。
- [受限管理操作](api.md#受管生产机配置页) 由主机处理。可选的[上市事件候选核对](macro-evidence.md#上市事件) 使用本机命令。两处均不提供新的游客接口。

## 研究与回测

| 状态和入口 | 调用、存储、权限与最小检查 | 失败与恢复 | 过滤词 |
| --- | --- | --- | --- |
| 需配置 · `scripts/research_library.py`、`research/library.rs::research_library`、`research/library/evidence.rs` | [合成导入](library.md) 产出 v1 或 v2 私有文件。`WEB_RESEARCH_LIBRARY_FILE` 默认未设。管理员页面 `/research-library` 经 `GET /research/library` 读显示值。v2 研究卡和标签定位须等新版客户端与页面验证后启用 | 检查许可时效、完整性和固定状态。核对后重发或显式回滚。撤权先关闭读取 | `research::tests::library` |
| 需配置 · `research/studies.rs::index`、`research/studies/{page,drive,v4,telemetry,trials}.rs` | Google Drive 唯一下发研究任务。管理员经 `GET /research/plans` 查看分源补数、云端同步、分片、试验及独立处置，按课题与状态筛选续页。Web 不接受计划提交、预览或控制 | 按任务原始摘要核对同名冲突。旧写入口返回 404 或 405。状态异常时查上游和[生产快照](api.md#生产机状态) | `studies::drive` |
| 需配置 · `research.rs::{validate,register,validate_paper,register_paper}` | 策略和 Paper 页面由管理员发送受限 JSON/YAML 文档。上游编译、登记和按版本读取。单独的 Paper 策略不授予账户执行权限 | 先用合成文档验证，按错误位置修改。登记超时核对版本与内容摘要 | `research` |
| 需配置 · `research.rs::{factors,evaluations,evaluation}`、`research/factors/series.rs`、`research/correlations.rs` | 因子页 `/factors?view=screener` 经 `GET /factors`、评价、筛选与固定引用矩阵接口读取 Finance 许可快照。公式、时点、显著性、审批归上游 | 缺分区或未发布则查上游状态和证据。事件报告不生成伪截面指标 | `factor` |
| 需配置 · `strategy_lab.rs`、`strategy_lab/{studies,curve,feedback}.rs` | 管理员在[策略实验室](api.md#查阅和复跑研究)按整轮翻页，按需读取已复核的增强曲线、模型诊断和补采摘要。本机 SDK 保管完整资料 | 原摘要过时则重读，权限失效则清空。旧轮次按原预览读取 | `strategy_lab`、[真实进程合成测试](../tests/api/strategy_lab_evidence.py) |
| 需配置 · `backtests.rs::{submit,by_key,datasets,list,detail}`、`backtests/` | 回测与复盘读取 Finance 作业和 `backtest-review/v1`。原有可公开作业按可见性读取，策略包及按键查询限管理员。`POST /backtests` 带幂等键。管理员读 `GET /backtests/worker-status`，同源写 `POST /backtests/{id}/cancel` 单次转发 | 超时先按原键查作业，取消超时先读作业详情。复盘不可用查数据范围、可见性及旧作业字段 | `backtest` |
| 需配置 · `research/study_scope.rs`、`research/library/evidence.rs::bind_permissions` | [历史模板](studies.md)按代号、卡版本、摘要、截止纳秒和费用定位。发布工具在密封索引内维护 `derivable` | 资料不可用时核对发布与读取凭据。无卡仍可查独立任务摘要 | `studies::evidence` |
| 需配置 · `decisions.rs::signals` | 管理员读 `GET /decisions/signals`（`limit`、`after`），透传 Finance 已发布决策包的信号页，十进制、整数与日期保留原文 | 404 `decision_not_published` 等待发布，502 核对许可、游标和契约 | `decisions` |
| 可用 · `research/studies.rs::checked_key`、`research/studies/events.rs`、`research/factors.rs` | 生成客户端读取同修订摘要。分开日线、配对事件与无评分诊断。已出版的日线报告按 `study:<摘要>` 关联因子审核史 | 502 核对上游版本、许可、流水和计数。无评分时按阶段补证，不能推断审核或晋级 | `factor_evidence`、`studies` |

~~~mermaid
sequenceDiagram
    participant S as 授权读取器
    participant W as Web 与本机发布工具
    participant B as 管理员浏览器
    participant F as Finance
    participant D as Google Drive
    participant R as 研究执行端
    S->>W: 结构化导出与独立许可
    W->>W: 对账、增量发布、回读
    B->>W: 按已支持的版本读取资料
    D-->>F: 读取 research-in 任务
    F->>F: 按任务锁定版本、分区缺口与授权核对补数来源
    F->>D: 上传并读回验证 research-data
    F->>R: 满足放行条件后启动 Colab
    R-->>D: 回写 research-out
    D-->>F: 核对回执
    B->>W: 只读查询任务与历史研究
    W->>F: list_studies
    F-->>W: 返回阶段、覆盖计数和报告摘要
    W-->>B: 返回经校验的受限摘要
~~~

宏观数据由 Google Drive 单独维护。按[任务版本与补数阶段](studies.md#核对-drive-任务)核对实际来源，保留旧任务的原始标记。Web 没有直连研究机、写行情分区、生成审批或向券商下单的接口。端到端部署与回退时序见[总仓地图](https://github.com/viramoon/fertile/blob/main/docs/agent-map.md)。

## 集成、告警与恢复

| 状态和入口 | 调用、存储、权限与最小检查 | 失败与恢复 | 过滤词 |
| --- | --- | --- | --- |
| 需配置 · `integrations.rs::routes`、`integrations/{store,market_probe,local_probe}.rs`、`credentials.rs` | 管理员配置页从 `/integrations` 查版本与测试。PostgreSQL 存生命周期和审计，本机密文目录与公钥成对配置。行情、SMTP、Drive、本机工具分开测试 | 配置缺失不开启。只允许最近通过测试的指定版本启用，回退核对凭据引用和测试证据 | `integrations` |
| 需配置 · `notifications.rs`、`notifications/{http,business,store,model}.rs` | 管理员告警页按规则、实例、静默和确认读取。业务条件见[告警来源](business-alerts.md)。事件、规则、静默、审计、待投递记录落 PostgreSQL | 核对来源、时间、目标、静默及幂等状态，写超时先回读 | `notifications` |
| 需配置 · `bin/web-notifier.rs`、`notifications/{worker,channel}.rs`、`delivery_attempt.rs` | 独立邮件进程消费 outbox，通过受控 SMTP 配置投递。与 Web 共用数据库。使用测试替身验证，禁止无授权发信 | 查队列、快照、超时与不确定投递，回退后先对账再恢复发送 | `notifier` |
| 需配置 · `ops/production.rs`、`finance.rs::radar` | [生产机状态](api.md#生产机状态)只读主机汇总，雷达单独走 Unix 套接字。配置由总仓提供 | 检查本机目录权限和快照时间 | `cargo test --lib production`、`cargo test --lib supervised_radar` |
| 需配置 · `ops.rs::routes`、`ops/{publish,quality,connections,backup}.rs` | 运维页按许可读取独立备份状态（含当前覆盖与异地灾备点摘要）、采集质量与探测结果。`web publish-quality INPUTS` 从核准清单产出本机质量快照。路径默认未设 | 区分未配置、缺失、过期、超限和失败，复核生产者及时间后原子重发。状态文件不能替代备份 | `quality` |
| 实验性 · [站点 watchdog](../ops/site-watchdog/README.md) | `watchdog.py`、`watchdog_host.py`、`watchdog_notify.py` 独立候选，使用合成配置测试，凭据与正式接管配置隔离 | 未按手册交接不启用。核对进程归属，避免重复通知 | `test_site_watchdog*.py` |

## 契约、构建与验证

* 上游固定在 [finance.commit](../openapi/finance.commit)。`scripts/gen-finance-client.sh` 根据 OpenAPI 和锁定工具生成 [crates/finance-client](../crates/finance-client/Cargo.toml)。`bash scripts/gen-finance-client.sh --check` 与 `tests/finance_client_wire.rs` 分别检查再生成和线上格式。流 schema 和合成帧在 `openapi/`。禁止直接修改生成物。
* `lib.rs::openapi` 和 `main.rs::browser_contract` 生成浏览器契约。`cargo run --locked -q -- export-openapi | cmp - openapi/web.openapi.json` 必须一致。Frontend 只从已合入的 Web SHA 再生成客户端。总仓锁定发布版本和组件提交。`build.rs` 负责构建标识，子仓不单独打发布标签。
* `src/{routes,startup,domain,idempotency,static,openapi,finance_client}/` 等 README 是职责索引。实际装配以 `lib.rs`、`main.rs` 与模块源码为准。三方依赖由 `Cargo.lock` 和生成器版本维护，不在 Web 复制交易引擎或修改外部 vendor。
* 先在隔离 PostgreSQL 执行 `cargo sqlx migrate run` 和 `cargo sqlx prepare --check -- --all-targets`。再按 [service.yml](../.github/workflows/service.yml) 检查格式、Clippy 和全套锁定测试。`tests/api/{core_http,finance_resilience,finance_writes}.py` 用构建出的 `WEB_BIN` 测真实本机进程、故障及写入回查。[study_evidence.py](../tests/api/study_evidence.py) 验证单文件发布、登录失效、撤权和双进程联调。`tests/quality_publish.rs`、`tests/telemetry_cli.rs` 检查 CLI 和日志。
* `python3 -B -m unittest discover -s tests -p 'test_*.py'` 覆盖资料、守护、文档与防护。`scripts/install-data-guard-hooks.sh`、`scripts/data_guard.py` 和 `scripts/ci-data-guard.sh` 保护提交与 CI。按[数据防护](data-guard.md) 修复输入，不关闭检查。
* 安装、备份、升级与回退由 [Fertile deploy](https://github.com/viramoon/fertile/tree/main/deploy) 接管。切换前保全一致快照，核对构建、路径、权限、迁移与静态入口。切换后检查就绪、版本、授权和只读回查。需还原数据库时遵循[迁移回退](../RUNBOOK.md#含新增迁移的发布回退)。

### 生产机行情状态

持有者的生产机状态接口接受 `databento` 组件和同名历史覆盖产品。组件仅表示进程状态。覆盖按获准数据流的标的交易日分区计数，归档列统计账本中的归档回执。名录计数 `symbols` 兼容旧主机，新增可选 `symbols_known`。为 false 时计数必须为 0 且页面显示未知，为 true 时 0 表示已核对的空名录。账户、密钥、文件路径和原始记录仍不在状态响应中。
