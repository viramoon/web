# web 架构

web 是 fertile 的后端网关，负责网络入口、frontend 静态托管、面向浏览器的 API、finance HTTP 客户端及博客。技术栈为 Rust axum + sqlx + PostgreSQL，借鉴 Zero To Production 的分层配置、startup、telemetry、idempotency 与 tests/api，不引入完整 loco。

```text
浏览器 → web（axum）
           ├─ static：frontend Vite 产物
           ├─ routes → auth / domain / idempotency → finance_client → HTTP → finance api
           └─ blog / 业务持久化 → PostgreSQL（app / blog）
                                └─ 通知 outbox → web-notifier → SMTP
```

main.rs 组装进程，lib.rs 管理路由、请求边界与健康检查。backtests.rs 转发回测请求，market.rs 转发行情并汇总新鲜度。认证层从本地 0600 文件载入管理员 Bearer，可建立短期同源会话。管理写请求先鉴权并应用共享滑动窗口限额，再读请求体。回测提交检查 Idempotency-Key，并向 finance 发送一次，由 finance 保存幂等结果。受管模式要求管理员身份才能读取系统状态、回测作业及行情状态。仅非受管开发模式允许匿名查看这两项状态及旧版作业。StrategyBundle 作业、按键查询和集成配置限管理员读取。生成的 finance-client crate 独立于手写适配层，金融数值按契约保留精度。目录入口见 [src](../src/README.md)。

会话鉴权优先采用配置的规范 HTTPS Origin。未配置时，REST、SSE 和 WebSocket 共用回环同源策略，校验唯一的请求 `Host`、明确的端口及 `Origin`。省略 `Origin` 的 REST 与 SSE 读取要求 `Sec-Fetch-Site: same-origin`。登录、WebSocket 握手、显式续期和 Cookie 写入要求明确的 `Origin`，续期与 Cookie 写入还校验会话 CSRF token。有效会话默认持续 3600 秒，在主动写操作、生产机主动管理操作及显式用户交互续期时滑动延长有效期并刷新 Cookie，常规读取、流内复验与后台状态轮询均不续期；到期、退出或令牌文件轮换失效后立即撤销且不会延长实盘委托许可。

web 故障不影响 finance 交易核心，finance 不依赖 Tunnel。规划中的 Webhook 需先落盘再幂等处理。回测写请求超时后的查询与重试见 [运行手册](../RUNBOOK.md)。

账户组合、明细和收益均为管理员只读视图。多实体账户（Paper 与 Live 并排）与虚拟子账户分配归因、父子双层事前风控绑定、显式确认保护的执行模式切换、安全策略切换状态机及三级 `stop_new_orders` 停发新单围栏均默认关闭；双端启用 `FERTILE_ENABLE_ACCOUNTS=1` 时仅通过回环生成客户端访问本机 finance 私有账本。子账户视图同时以精确十进制字符串校验并透传上游可选的只读券商估值（`broker_valuation`）、初始资金核验（`initial_funding`）、双对账状态（`internal_tree_status`、`broker_reconciled`、`broker_status`）与持久交易授权状态（`live_grant_persistent`、`live_grant_mode`），与 `verified_capital` 及执行风控严格分离，且绝不将旧短期临时许可静默升级为持久授权。子账户写入须通过管理员鉴权。浏览器会话须提供同源 `Origin` 与 `X-CSRF-Token`，Bearer 请求带有 `Origin` 时也会核对来源。网关在调用上游前向 PostgreSQL `app.subaccount_execution_audit` 追加幂等意图并在结算后追加结果；上游写超时返回结构化 `504` 先查后试指引，重试前先回查上游实际状态，避免盲目重复提交。原始券商凭据、IBKR 密码、SQLite 与委托连接留在受管主机侧。Web 不接收直接委托，首次默认关闭 Live 且不将登录会话生命周期与持久交易授权耦合。[集成配置](api.md#集成配置)可单独接收目录允许的 API 令牌并加密保存，不能用于券商登录或授权交易。独立账户组熔断、同源鉴权和 `Cache-Control: no-store` 覆盖成功与失败响应。[组合接口](api.md#只读账户组合) · [虚拟子账户与围栏接口](api.md#多账户虚拟子账户父子双层风控与三级停发新单围栏)

frontend 不独立运行，由配置指定的静态目录提供资源，按 fertile tag 验证来源、切换与回滚；缓存和 SPA 回退见 [static](../src/static/README.md)。所有路径配置化并默认 /home/box 下，配置层分 profile，运行模式与 profile 独立。

契约从代码导出，见 [api.md](api.md)；数据库 schema 与迁移见 [database.md](database.md)。部署与发版唯一入口是 fertile deploy/ 和 docs/release.md，web service.yaml 记录组件接口与配置。

## 核对 Rust 运行依赖

Web 锁定 serde_json 1.0.157，保留 `raw_value`。升级时用 `cargo audit --file Cargo.lock` 检查完整锁文件，再运行 `cargo tree --locked -p web --target x86_64-unknown-linux-gnu --edges normal,build` 核对 Linux 服务的实际依赖。JSON 变更要复测金融数值、上游响应和 OpenAPI 导出。

SQLx 0.8.6 关闭默认特性，只启用 PostgreSQL 驱动。完整锁文件也记录可选 MySQL、SQLite 驱动及其依赖 rsa、libsqlite3-sys。当前 Linux 构建的依赖树不包含这两个驱动及这两项依赖。保留锁文件审计结果，若升级 SQLx、改变目标平台或启用新驱动，须重新检查依赖树及对应公告。

## L2b Rust 核心依赖

行依赖列，`■` 为对角线，空白表示无直接依赖。每个生产 Rust 文件对同一目标域的直接引用计一次，排除测试。`openapi` 列包含 HTTP 契约共用的错误类型与构造函数。`main.rs` 和 `lib.rs` 的服务组装、契约汇总及 `AppState` 注入在矩阵之外。

| 生产域 | 1. openapi | 2. auth | 3. ops | 4. config | 5. database | 6. finance | 7. integrations | 8. notifications |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1. openapi | ■ | | | | | | | |
| 2. auth | 1 | ■ | | 1 | | | | |
| 3. ops | 2 | | ■ | 1 | | | | |
| 4. config | | 已移除 | 已移除 | ■ | | | 已移除 | |
| 5. database | | | | | ■ | | | 已移除 |
| 6. finance | 1 | | | 1 | | ■ | | |
| 7. integrations | 1 | 1 | | 2 | 1 | 1 | ■ | 已移除 |
| 8. notifications | 2 | | | 4 | 5 | | 1 | ■ |

原审查标记的 `config → integrations` 和 `database → notifications` 上三角边已经消失。`config → ops` 同时移除，`ops → config` 在原列序中位于上三角，是运维读取纯配置的单向依赖。配置保存本机探测参数、运维参数和会话 Origin 校验。运行时的文件探测留在 integrations，F3 快照发布留在 ops。数据库仅发布就绪状态，通知 worker 轮询通知健康，由 HTTP 层读取同一数据库就绪周期内的缓存。[配置](../src/config.rs) · [数据库就绪与通知健康](database.md)

核对 `9bab406` 时另见两个生产环。`config → auth` 来自会话 Origin 验证调用，迁入配置后仅保留 `auth → config`。`integrations → notifications` 来自 SMTP 投递尝试类型，移动共享值类型后仅保留 `notifications → integrations` 的 SMTP 候选结算。`finance → config` 也是生产依赖，适配器直接读取 finance 配置和配置错误类型。以上八域无生产环。[认证](../src/auth.rs) · [投递结果](../src/delivery_attempt.rs) · [候选结算](../src/notifications/worker/store.rs) · [finance](../src/finance.rs)

按依赖在前的顺序重排为 `openapi`、`config`、`database`、`auth`、`ops`、`finance`、`integrations`、`notifications` 后，所有计数均落在下三角。

## W2 契约来源

从本地 Finance 提交导出时，`scripts/gen-finance-client.sh` 在临时目录解包源码，使用本次解包的文件时间。即使多个历史提交共用 Cargo 缓存，切换提交也会重新构建对应的导出程序。用 `scripts/gen-finance-client.sh --check-from-finance ../finance` 对照记录的提交核对 OpenAPI、六份读流文件与生成客户端。

W2a 使用从 [finance 来源提交](../openapi/finance.commit) 生成的客户端，浏览器可访问管理员专用的 WAL、投影、产品和质量读取。现有系统与行情状态保持原权限，W2b 接入 F10b 的策略编译、版本登记、因子报告与幂等队列。W8 使用独立路径接入 F10c 场所深度和券商预算。W9 按 F10d 分别查询期权流观察和已有历史核验，并校验两类产品及覆盖的展示许可。[契约版本](api.md#finance-契约版本)

- F1 行情协议 `1.0`。标的、事件与能力的 JSON Schema 及样本 `examples.json` 来自 [`protocol/v1/`](https://github.com/viramoon/finance/tree/b21f24150dae968a147b57eefbe4ffde0f3b4809/protocol/v1)。
- F10a 的市场 WS 数据帧使用 finance 导出的 [1.0 schema](../openapi/finance.market-ws.schema.json)。浏览器订阅命令和 web 控制帧由网关契约定义。
- F2 StrategyBundle v1，`apiVersion` 为 `fertile.finance/strategy/v1`。F6 在 Bundle schema 与组件注册表中补充了指标类型及参数规则。[锁定版本的策略 schema 和注册表](https://github.com/viramoon/finance/tree/fc5e153e9727181f5748659c0610b2fbc2b49769/strategies/schema)
- [研究计划](api.md#研究计划)复用研究组熔断和 `strategy_research` 管理员权限。Web 仅调用生成客户端的 `list_studies`，核对 Drive 摘要及历史版本的修订流水、参数范围和结论类型。[设计及回退](adr/ADR-0006-drive-study-status.md)
- PaperStrategy 固定计划使用 `fertile.finance/paper-strategy/v1`，角色模板使用 `fertile.finance/paper-strategy/v2`。模板的开发标的与逐次回测分配仅供核对，运行绑定和审批留在部署机。网关复用 `strategy_research` 管理员权限，经生成客户端把文档交给 finance 编译器。仅 finance 持有私有缓存。云盘同步独立运行，登记不会启动同步、决策或下单。[接口与写入核对](api.md#paper-分钟策略库)

`web export-openapi` 在根级声明常用的管理员 Bearer 或会话认证，逐操作保留例外。原先没有凭据要求的操作显式输出 `security: []`。具备匿名与管理员分支、单一凭据或不同顺序的操作保留各自声明。导出时共享完全相同的响应对象和标量约束，保留不同的说明、响应头和媒体类型。OpenAPI 3.1 的非空纯字符串枚举已限定类型，仅在定义与分支中省略这类重复的字符串类型。混合枚举、空集合、可空类型和示例保持原状。生成式契约快照大小上限与总仓策略对齐为 1 MiB（普通文件仍为 256 KiB）。导出测试还原共享引用、枚举及继承关系，逐操作核对有效权限和完整响应。运行时鉴权仍由每条路由独立执行。

运维 SSE 按需轮询已有 finance 作业、PostgreSQL 告警及备份状态，仅保留这三类的有限状态数据。局部回放在内存中，使用进程代际和事件序号。重连、回放和单帧发送均校验 W1 身份。自选使用 PostgreSQL revision 条件写入，focus 为进程内盘口选择。WAL 视图保留单页覆盖，盘口要求同一分区存在可用快照和连续增量。客户端经 Axum WebSocket 进入市场流会话，按单管理员分配订阅额度，再按 finance 产品许可回放已提交 WAL。W8 的 F10c 转发在 web 授权后检查上游显示许可，并透传原始 JSON。[W2a 接口](api.md#行情自选与推送)

盘口与报价共用一次请求内的 [WAL 折叠逻辑](../src/market_reads/views/book.rs)。单页最多扫描 128 条记录，每侧最多保留 1,024 个价位。价位索引以精确十进制数为键，引用本次读取的价量文本。快照中同侧数值相等的价位即使小数位数不同也会被拒绝。连续增量可以按同价替换文本或以零数量删除价位。生成响应时只复制最后一次有效观测及要返回的档位，买档降序，卖档升序，报价只取两侧首档。请求结束后释放索引和输入页。详见[盘口回归](../src/market_reads/views/book/tests.rs)。

HTTP 监听器在接入 TCP 连接时设置 `TCP_NODELAY`，避免 WebSocket 升级后小控制帧的延迟确认阻塞后续行情。操作系统不支持时记录警告，继续使用原套接字。行情回放在同一 WAL 页内合并传输写入，保留各消息的边界与顺序。每批在 256 KiB 写缓冲上限内为帧头和自动 Pong 预留空间。保活和定时权限复核均沿用在途读取。

受管生产机仅在 Web 保存自选和盘口焦点，返回 `X-Finance-Subscription-State: local-only`。显示偏好不会改变采集范围。独立开发环境的W15 在自选条件写入或 focus 更新后，将全量自选并集和当前 focus 通过生成客户端交给 finance F15。两类更新共用进程内锁以保持快照发送顺序，finance 负责注册表校验和行情所有者调度。转发失败后可读取本地保存结果。[W15 接口](api.md#w15-订阅需求转发)

两类 SSE 共用 `sse_session` 管理生命周期。每个响应保留一个按需读取的流和一个定时复核任务。复核任务只使用弱引用，每秒检查身份并监听停服通知。HTTP 响应体按需轮询，完整帧交付前复核身份。下游停读时不额外预读或排队。注销、会话到期、停服或 45 秒无交付进展时一起丢弃读源和额度，唤醒等待中的响应体。运维事件沿用共享日志与最后已应用的事件 ID，期权流沿用 256 KiB 单帧上限和 finance 的游标。

W16 经生成客户端建立 finance 的 F16 WebSocket 和 SSE，恢复快照使用同一 finance 地址。web 在授权后以有界方式逐帧校验和转发，保留上游游标和数据正文。活跃连接定期复验 W1 身份，SSE 只转发可完整解析的上游帧。finance 管理保留窗和恢复位置，web 维护连接与速率额度。[W16 接口](api.md#w16-期权流推送与续传)

## 受权阅读与研究计划

[研究任务](studies.md)仅通过 Google Drive 的 `research-in` 下发。上游负责校验、按需补数、云端回读和 Colab 执行。Web 只读获取 Finance 的受限摘要，不提供提交、预览或控制入口。状态查询独立于阅读副本。网关不接收任务载荷，不读取行情分区、同步凭据或私有报告。生产机状态仍由独立快照提供。

发布工具将来源、列类型和单位绑定到卡片，动态派生许可绑定到索引与读取凭据。锁仅覆盖阅读副本的一致性检查。历史日线、事件和矩阵报告仍逐修订核对动作和尝试数，按版本复核缺口、分片和精确数值。从报告不能推导因子晋级或交易授权。见[历史证据规则](adr/ADR-0005-study-evidence.md)。

## 集成控制面

catalog 确定 connector、可用字段及允许的标的或部署配置槽。创建、修改和凭据轮换均形成草稿版本。连接测试绑定候选版本并保存类型化证据，通过后由管理员显式启用。启用与回滚在 PostgreSQL 事务内切换活动版本并记录审计。行情适配经本机 finance 行情所有者观察，只发送固定标的和测试标识。SMTP 候选使用 notifier 的既有队列，并在首次发送前保存加密配置快照。正式投递读取活动版本的快照引用。文件适配和 Drive 本机加密预检在 web 发起。[行情探测契约](market-probes.md) · [本机文件与 Drive 测试](local-integration-probes.md)

web 用部署接收方的公钥封装凭据，持久化后才提交 PostgreSQL 引用。将来由授权消费者依据活动配置或对应待定候选取得引用并在各自边界内解封。接收路径、权限、轮换和故障恢复见[运行手册](../RUNBOOK.md)。

管理员运维端点消费 T2b 的备份状态与授权的 F3 缺口快照。部署可用 `web publish-quality` 采样 F3 并发布其快照。web 读取文件并在响应前裁剪至类型化字段。备份观察时间、已验证截点与隔离恢复时间分别导出。[接口文档](api.md#备份与采集质量) · [F3 发布配置](quality-publishing.md)

## finance HTTP 调用

生成客户端持有一个复用连接的 reqwest Client。web 的 Finance 适配层为 GET 和写请求提供独立的调用入口。对连接失败、超时、无效响应和 5xx，GET 按 profile 的次数进行有限重试；每次延迟在指数增长的上限的一半与上限之间随机选取。客户端关闭自动重定向和底层自动重试。finance 地址为数字 IPv4 或 IPv6 回环时，普通调用与集成探测直接连接 finance。业务 4xx 保留状态和统一错误结构。写请求只发送一次。

Web 根据请求身份为匿名列表固定传 `visibility=legacy`，管理员和受保护的作业事件源省略该参数。F14 在 SQLite 部分索引 `jobs_legacy_id` 上按 `id > cursor` 查找公开策略，最多读取 `limit + 1` 个可见作业。每个浏览器页对应一个 finance 分页查询，私有历史不会增加 Web 请求次数。[回测接口](api.md#作业与行情)

Web 在返回公开页前核对策略类型、作业 ID 顺序和游标。非空游标必须等于该页最后一个可见作业的 ID，上游返回私有记录或无效游标时按 `502 finance_invalid_response` 处理。合法游标可在进程重启后继续使用。[finance 契约](../openapi/finance.openapi.json)

Finance 按路由组维护独立熔断器。行情组处理期权与行情读取、市场 WS 的握手探测、期权流建立与恢复快照以及订阅需求转发。研究组处理回测、策略、因子、作业事件源和 web 的就绪探测。每组复用 profile 的阈值和冷却时长。该组最终调用连续失败达到阈值后进入 `open`，即时拒绝同组请求。冷却后每组只放行一个 `half_open` 试探，其余同组请求立即返回 503。试探成功或收到有效业务 4xx 恢复 `closed`。试探失败或取消后重新冷却。请求按进入时的状态代际登记，旧并发响应不能覆盖新的熔断状态。

`GET /api/v1/system/status` 的 `finance.circuits` 返回研究、行情、账户和雷达四路熔断的当前阶段（`closed`、`open`、`half_open`）与连续失败数；原有 `finance.circuit` 仍为研究组阶段。雷达未独立配置时复用行情组熔断，`independent` 为 `false`。快照只读，不触发探测，也不改变熔断状态。

[可选行情读源](api.md#finance-路由组熔断)共用 `Finance::read_optional_market`。浏览器读取和业务告警轮询都在每次请求结束时识别 finance 明确返回的未接入状态。调用层以可达结果结束重试和熔断计数，然后将缺失读源映射回原有 HTTP 503。普通行情读取、订阅需求写入和流握手继续使用各自的错误判定。

就绪探测只用一次独立的短时限。`finance.circuit` 显示研究组状态，JSON 状态转换日志的 `group` 字段标记 `market` 或 `research`。集成行情测试克隆同一个直连数字回环的 reqwest 客户端，与常规请求共享底层连接池。探测流程独立执行，使用固定探测期限和有界结果查询。[行情探测契约](market-probes.md)

## 告警与 SMTP

内部生产者通过 [告警写入接口](../src/notifications/store/ingest.rs) 写入条件、阶段、事件时间和不透明业务键。写入在同一个 PostgreSQL 事务中更新事故状态、保存事件并入队。notifier 生成 SMTP 健康事件。业务告警轮询器读取已有 finance 作业、已提交的行情 WAL、期权观察或已生成的历史核验，以及敞口报告。检查由 web 进程发起，独立于浏览器访问。业务数据权限和缺数边界见 [业务告警](business-alerts.md)。

业务告警的配置解析与校验由 config 管理。通知轮询器读取经过校验的配置并沿用已有事件入队接口。[业务告警配置](../src/config/business_alerts.rs)

`web-notifier` 以 PostgreSQL 会话锁协调单个发送者，在 SMTP I/O 前持久化发送尝试，并在 SMTP 返回后独立结算。静默、冷却、滚动额度和恢复汇总使用同一队列和审计。渠道边界提供 `validate`、`test`、`send`，v1 注册邮件。模板根据类型化条件生成固定说明和私有 `/alerts` 入口，汇总只含计数，付费行情正文和凭据没有进入模板或告警持久化的字段。

## 市场日历外部提供方

管理浏览器通过 `GET /api/v1/market/calendar/external` 读取缓存，权限沿用私有行情。接口返回 `events`、本次可用结果的 `fetched_at`、`status` 以及 `budget_exhausted`。浏览器 GET 只读缓存。模型返回的时区按 IANA 数据库校验，德国使用 `Europe/Berlin`。模型返回的日期和来源会经过格式检查，事件始终标为 `unverified`，保留来源链接和拉取时间。拉取失败时，接口保留上次事件并显示 `stale`。仅提供方以 HTTP 429 明确返回 `credit_balance_exhausted` 时，`budget_exhausted` 为真。

OpenAI 是第一个可替换的 `EventProvider`，通过 Responses API 的搜索与结构化输出读取公开发布的宏观、公司与加密事件候选。程序生成的交易时段与节假日走规则日历，不由模型推断。工作进程每四小时最多启动一次拉取。提供方缺少运行配置时不拉取，老缓存仍可显示为过期。

日历和独立公告检索都校验费率表、模型和密钥，按 UTC 日统计用量，不再按月限制请求。事件命中已有候选缓存时不重复计量，候选仍须在本机复核。见[计量决策](adr/ADR-0008-openai-usage.md)和[操作手册](macro-evidence.md)。
