# Web HTTP API

默认地址为 http://127.0.0.1:8090。每个响应都有 X-Request-Id。调用者传入合法 UUID 时保留，否则服务生成新 UUID。tracing 的 JSON 日志记录请求 ID、HTTP 方法、匹配的路由模板、状态码与耗时。

请求日志使用匹配的模板，未匹配时记录 <unmatched>，自定义方法统一记录 OTHER。请求头、查询参数和正文都留在请求处理边界内。上游错误的 HTTP 响应按下文既有转发规则返回，日志只记录状态和固定错误类别。请求处理 panic 返回 500 与 error.code 为 internal_error 的通用错误。参见[日志、样本与 CI 防护](data-guard.md)。

## 生产游客看板

导出的 OpenAPI 按受管模式声明权限。系统状态、行情状态和回测读取（含示例、数据集、列表、详情及复盘）要求管理员 Bearer 或同源会话，鉴权或来源核对失败返回 `401` 或 `403`。仅在非受管开发模式下，以上状态、示例、数据集和旧版回测可匿名读取。复盘 K 线始终要求管理员身份。

Fertile 在生产 Web 启动时指定 `WEB_GUEST_BOARD_DIR`。目录须为本用户所有的绝对路径（0700），放在静态目录外，不得使用链接。它独立于雷达套接字和行情源。只要配置了此目录、`WEB_PRODUCTION_DIR` 或 `WEB_HOST_SETUP_DIR` 中任何一项，Web 就按受管模式保护业务数据，即使没有单独配置游客看板。三项均未配置时保留原独立开发环境的访问策略，禁止直接公开该环境。

- 受管模式在首页和深链的 HTML 写入 `<meta name="fertile-guest-board" content="v1">`，用于在挂载工作台之前核对身份。服务端按允许列表独立保护所有业务接口，包括历史回测、系统、行情、下载、流、HEAD 和异常响应。匿名能力返回空产品列表，只开放会话入口、公开博客和独立看板。网关应仅在内部保留健康检查。HTML 与业务响应均禁止缓存。
- `GET /public/board` 拒绝查询参数。响应含 `accounts`、`strategies`、`kol`、`events`。账户按原币种分别提供 `currency`、`equity`（含持仓市值）、`valued_at` 和截至估值日的 90 个 UTC 日期 `days`。每日字段为 `day`、`percent` 和近七日 `pnl`，沿用 Finance 已扣除净出入金的定点字符串。无值返回 null，零值保留。
- 匿名策略按独立序列列出 `opened`、`closed` 和 `percent`，只纳入获准策略在该账户最近 100 个交易组中已完整配对平仓的记录。若活动页与账户总览的别名或 `view_id` 不一致，仅跳过该账户的策略序列。缺少组归属、部分平仓、币种冲突、尚未估值的交易都跳过。KOL 为持有者单独审核的公开纯文本。
- `events` 取含当日在内的 31 个 UTC 日中，开始时间严格晚于当前时刻的前 16 条通用事件。按开始时间、稳定 ID 排序，只返回时间和标题。服务端复用[确定性市场日历](#确定性市场日历)规则，生成候选时跳过资金时点和 VX 到期事件，也不生成覆盖信息。返回前仍会排除关联标的的事件、资金时点、外部事件和未经核验的事件。
- 管理员通过 `GET /manage/publication` 读取 `current` 和可选账户及策略 `choices`，`PUT` 同源携带 CSRF 完整替换 `{"accounts":{},"kol":[]}`。每个账户别名映射到批准的策略名列表，空列表只允许该账户的净值和日收益。选择项仅存在私有的 `guest-publication.json`（0600）中，文件缺失默认不公开。新增策略和游客收益图共用同一资格判断。策略必须有该账户原币种的独立统计，账户有可公开的估值，且最近 100 个交易组中至少有一笔符合上述条件的完整平仓。活动页暂不可用、快照不同步或没有合格记录时，该策略不列入新候选。旧选择保留在 `current` 中，可随时取消。保存时重新检查新增项目，已失效的新增项返回 409。Finance 离线时仍可取消。GET 和 PUT 成功时返回当前公开设置的 `ETag`。编辑时将原值放入 `If-Match`，过期设置返回 409，旧客户端仍可省略。写入和看板响应发出前均复核公开范围，期间更改返回 409。私有配置损坏时停止展示。

| GET | 状态与返回值 |
| --- | --- |
| /healthz/live | 200，进程可提供 HTTP，status 为 ok |
| /healthz/ready | 检查 database、static_index 与 finance 并返回 checks（name、ok、required）。数据库不可用或静态目录缺 index.html 为 503 / not_ready；finance 不可达默认返回 200 / degraded，设置 WEB_REQUIRE_FINANCE=true 后返回 503。全部就绪为 200 / ready |
| /api/v1/system/status | 受管模式需管理员身份。200，含 web.version、web.commit、web.started_at、database.ok / latency_ms、finance.ok / latency_ms。下游不可用时仍能读取各依赖状态 |

总仓构建时把所选提交的 `VERSION` 通过 `FERTILE_BUILD_VERSION` 传给 Cargo。该值应为三段十进制数字，各段除零本身外不带前导零。独立编译时省略此变量，沿用 Web 包版本。状态中的 `web.version` 和请求 Finance 使用的 `web/<版本>` 标识均在编译期确定，重启时设置环境变量不会改写它们。`web.commit` 对应 Web 源码提交。整个系统仅总仓 `fertile` 对外携带 `vX.Y.Z` 发布标签，Web 等子仓不单独打标签而由总仓 gitlink 锁定；版本记录准备、对合入提交打 `vX.Y.Z` 标签、GitHub Release 签名发布与主机部署分别独立授权（见 [fertile 发版规则](https://github.com/viramoon/fertile/blob/main/docs/release.md)）。OpenAPI 的接口版本独立于本次部署。

在同一个工作树内切换版本或回退时，按目标提交重新构建并核对状态。手工并行维护多个 Git 工作树时，为每个工作树使用独立的 `CARGO_TARGET_DIR`。否则 Cargo 可能复用另一个工作树中构建时间较新的产物，包括旧版 `build.rs`。若版本或提交不匹配，请从独立目标目录重新编译，再核对版本和完整提交号。

含新增迁移的发布回退后，先核实旧进程连接由迁移前快照恢复的独立数据库，再使用上表的就绪和状态接口验证旧版服务。[回退流程](../RUNBOOK.md#含新增迁移的发布回退)

OpenAPI 由 handler 注解和输出类型生成。执行下列命令可在不启动服务或数据库的情况下导出 JSON。

    cargo run --locked -q -- export-openapi > openapi/web.openapi.json

导出时完全相同且频繁使用的参数会引用 `#/components/parameters/` 下的公共定义。名称相同、范围或必填性有差异的参数仍独立。单元测试展开全部引用并逐操作核对源契约，客户端由快照生成。

CI 对同一提交导出两次，并与仓库中的[快照](../openapi/web.openapi.json)逐字节比对。正式集成时将本提交的生成物交给 fertile/contracts/web.openapi.json，再由 frontend 使用 Hey API 生成客户端。生成物只能经导出流程更新。

导出时使用 OpenAPI 的 `components.responses` 表示重复的通用错误响应，保留各操作的状态码、专用说明和响应头。相同的 U64Text 约束与重复参数使用组件引用。只有响应和参数的内部引用名使用短键，不改变字段名、参数名、模型名和操作 ID。仅查询参数的可选标记使用 OpenAPI 缺省值，必填参数与操作权限仍显式声明。导出测试将引用和默认值还原后与原对象逐项比对。

浏览器导出器最后将每个完全相同的通用 JSON 错误引用指向本文件根扩展 `#/x-error`。扩展值为完整的 OpenAPI Response Object。原有响应组件保留，以维持生成类型名。含专属描述、响应头或其他 schema 的响应独立保留。导出器测试逆向展开短引用后逐项比对，另用锁定的 Hey API 生成客户端核对类型与调用。详见 [ADR-0004](adr/ADR-0004-library-sources.md)。

本仓 CI 在临时目录校验导出内容，校验结果只显示状态。web 导出使用排序键和紧凑 JSON，保留上游 JSON Schema 关键字并符合 WG 的 256 KiB 文件上限。OpenAPI 中的 example、examples 和生成客户端的样例须登记合成来源。生成快照与客户端仍使用各自的既有导出和再生成流程。

## finance 契约版本

当前锁定包含回测复盘契约 `fertile.finance/backtest-review/v1`，HTTP 快照由 finance 紧凑导出。先前锁定的 `e1c77c8abe12969247817a266c3bdbd3f3efcb87` 包含 F15 订阅需求与 F16 期权流。W15 增加 finance 的订阅需求 GET 与 PUT，六份读流产物与 W16 的 `676dee8480ec998302282c86592fe8ab8c020482` 逐字节一致。W14 使用的 `7b874d78501b861a9bde527a7df644f748fec2d1` 已包含 F14 回测可见性筛选与 FCI2 同步 Parquet 读取修复。[来源提交](../openapi/finance.commit) · [finance OpenAPI](../openapi/finance.openapi.json)

W8 接入 F10c 的期权和行情所有者读取，W9 接入 F10d 的期权流观察与核验。W2b 使用 F14 的可见性筛选，非受管开发模式的匿名回测列表将 `visibility=legacy` 传给 finance。浏览器的 bars 和指标沿用 W2a 的 WAL 视图。[W8 接口](#w8-期权场所深度与券商线路) · [W9 接口](#w9-期权流观察与历史核验)

WAL 与投影 REST 保留 W6 的 1.0 与 2.0 `Event`、`Message` 和 `SchemaVersion`。上游返回 3.0 的 `option_history_trade` 或 `option_history_quote` 时，整条请求返回 `502 finance_invalid_response`，以保留原分页和旧客户端解码行为。原始记录仍须通过本机记录与显示许可检查。浏览器按每条事件的 `schema_version` 和 `kind` 解码，保留十进制与大整数文本。市场 WebSocket 只发 1.0 数据帧。web 运维 SSE 使用下文的 `/events` 契约。

既有三个 1.0 读流产物与 W6 逐字节一致。F16 为期权观察新增独立的 1.0 流产物。[市场 WS schema](../openapi/finance.market-ws.schema.json) · [行情状态 SSE schema](../openapi/finance.market-status-sse.schema.json) · [原合成回放样本](../openapi/finance.read-stream-examples.json) · [W16 期权流契约](#w16-期权流推送与续传)

W2b 使用 F10b 提供的策略校验、版本注册与选择、因子评价和回测接口。作业取消、worker 状态和决策信号由当前锁定的 finance 契约提供，web 以管理员接口对外开放，见[作业治理与决策信号](#作业治理与决策信号)。

web 合并后，frontend 用已合并的 web SHA 更新 `openapi/web.commit`、快照及生成客户端。frontend 合并后，fertile 更新相应 gitlinks 和契约快照，用配套的 finance、web 和 frontend 提交运行 T3 契约比对与隔离复测。[生成及校验流程](../src/finance_client/README.md)

## 请求与静态资源

路由未命中时，解码后首段为 `api` 或 `healthz` 的路径返回 JSON 404，判断时忽略空段和 `.` 段。错误结构为 `error.code`、`error.message`，日志由 `X-Request-Id` 关联。

静态文件以 `WEB_STATIC_ROOT` 为根提供，许可证和声明的 URL 为 `/third-party/lightweight-charts/LICENSE` 和 `/third-party/lightweight-charts/NOTICE`。解码并忽略空段和 `.` 段后，恰为 `/NOTICE` 的 GET 返回同一声明文件的原始正文，声明文件缺失时返回 404。对静态资源和页面，解码后含 `..` 段的 GET、HEAD 在读取文件前返回 404。缺失的 `/assets`、`/static`、`/third-party` 及其子路径返回 404。有效的 `/strategies/{id}` 允许策略 ID 含点，按页面处理。其他末段含 `.` 或恰为 `LICENSE`、`NOTICE` 的缺失路径返回 404。页面 GET 在未命中时回退到 `index.html`，包括 `/backtests?job=<id>`。[静态托管](../src/static/README.md)

GET /api/v1/backtests/sample 使用锁定版本的 finance 客户端转发回测摘要。pnl 始终是十进制字符串，原始精度与尾零保留。已有示例返回 200，缺失示例保留 finance 的 404 与错误结构。finance 连接失败或熔断打开时返回 503 / finance_unavailable，超时返回 504 / finance_timeout，无效响应或其他上游故障返回 502。所有错误均使用 error.code、error.message。

## 只读账户组合

IBKR 首次接入时，若只读回报未能确认现金或保证金属性，账户总览与组合快照均保留 `account_type: "unknown"`。账户所有权类别不能推断保证金权限。该值不影响展示已核实的余额与持仓，也不授予交易权限。

以下接口使用管理员 Bearer 或同源会话，管理员能力包含 `portfolio`。管理员令牌文件必须是权限为 `0600` 的普通文件，创建时就要限定权限。所有响应返回 `Cache-Control: no-store`，通用请求日志不记录查询参数和账户内容。接口无写方法，不接收券商凭据。账户功能默认关闭。需在 web 与 finance 同时设置 `FERTILE_ENABLE_ACCOUNTS=1`，`FINANCE_BASE_URL` 必须使用回环 IP。未启用时直接返回断开状态，不发出账户上游请求。采集由 [finance 只读账户进程](https://github.com/viramoon/finance/blob/main/docs/accounts.md) 单独负责。

- `GET /api/v1/accounts` 返回已配置的各账户和资料时间，支持 `account` 本地别名筛选。模式、资产类别、账户性质与结算币种分别保留。账户摘要包括净权益、余额、持仓、保证金、历史、按维度统计、资金与费用、对账差异和缺失原因。仅汇总可比范围，实盘与试跑、不同货币分别查看。无来源时 state 为 disconnected。来源存在时，各账户单独标注 ready、stale 或 error。错误时允许附上一次成功值，不能将其当作最新余额。
- `GET /api/v1/accounts/activity` 需要 `account` 与 `kind`。trade 为 FIFO 匹配批次，fill 为成交，flow 为资金流水，group 为显式标注的组合，order 为 Paper 核验。以 UTC 毫秒 `from_ms`（含）、`until_ms`（不含）、`symbol`、`strategy`、`group_id` 筛选。时间和事件号降序。保持筛选条件并将 next_cursor 原样传回 cursor，limit 为 1～100，默认 50。明细缺失或未启用时为 404。客户端必须核对总览与明细中的账户别名及 `view_id`。后者是本地随机标识，切换同名账户的账本或配置后会变化。
- `GET /api/v1/portfolio` 兼容单账户组合与风险视图。多账户时用 `account` 显式选择，无选择时返回 account_selection_required。未接入时为 account_source_unconfigured。失效、过期或缺少必要余额为 account_unavailable。所有这些响应均为 200 和 disconnected。缺数据的场景请在总览核对状态与最后快照。
- `history` 和 `snapshot.equity_history` 按估值时刻升序。每个账户最多保留 1,500 个读数，同一 UTC 日可有多次估值。组合仅投影有权益值的点。`net_cash_flow` 为本段经核对的外部净流量，入金为正。`twr_return_pct` 是从首个估值开始几何链接的累计时间加权收益百分数。两个值都按上游精确文本返回，未知时留空，不能用相邻权益差推断。
- 非法查询返回 400，权限失败返回 401 或 403。上游响应格式、账户、过滤结果错误返回 502，不可达或超时分别返回 503、504。账户读取有独立熔断器，禁用代理、跳转和应用重试，不转发上游错误正文。

`state: available` 的快照契约包含已估值时刻、账户交易日、净权益、现金及保证金、当日及累计的已实现和未实现盈亏，以及按时间升序的净权益历史。持仓含带符号数量、成本、价格、市值、权重和盈亏，并按资产类别和行业提供敞口。账户金额、金额敞口和盈亏使用账户本位币；单价使用标的报价币。权重以账户权益百分比表示，方向由符号区分。不可用值以 `null` 表示，零保留为十进制零。期权 Greeks 属于可选数据，只有授权上游提供单合约值时才可附带。所有交易数值使用精确十进制字符串。

持有者查子账户持仓时，先核对 `quantity_unit`、`multiplier` 和 `mark_price`。股票及 ETF 用股，乘数为 1。期货、期权及期货期权用整数合约数量。`mark_amount` 是带方向的数量 × 报价 × 点值或权利金乘数，按上游定点精度核算。期货不把整份合约名义金额写到 `market_value`，也不能将它当作逐腿保证金或已支付的本金。账户保证金只沿用账户快照，缺逐腿证据就保留未知。旧记录没有单位和乘数时保留原始字段。网关不会据此生成新单或开启衍生品权限。

### 多账户虚拟子账户、父子双层风控与三级停发新单围栏

以下接口与只读账户组合共用 `FERTILE_ENABLE_ACCOUNTS=1` 双端开关、回环 `FINANCE_BASE_URL` 约束、独立账户组熔断器（零自动重试）、管理员鉴权（`adminBearer` 或 `__Host-web_admin_session`）与 `Cache-Control: no-store`。普通或匿名请求统一拒绝（`401` / `403`），所有写接口对浏览器会话强制校验同源 `Origin` 与 `X-CSRF-Token`（携带显式 `Origin` 的 Bearer 写请求同样校验 `Origin`）。全部金额、资金分配、比例、数量、价格、手续费、盈亏与风控限额均采用精确十进制字符串（`PortfolioDecimal` / `MoneyText`）或精确整数，拒绝 JSON 浮点或数值型金额，并拒绝原始 IBKR `DU`/`U` 账户号。

- `GET /api/v1/accounts/subaccounts`（可选 `account`、`environment=simulate|paper|live`）与 `GET /api/v1/accounts/subaccounts/{account_id}`：并排返回 Paper 与 Live 实体账户视图（脱敏别名、连接与预检状态、已核验本金 `verified_capital`、已分配/未分配/预留/可用现金、策略与父子风控配置版本摘要、最新信号、父子双层事前风控占用 `risk_utilization` 与阻断原因、执行状态 `disabled | signal_only | execution_enabled`、协调母单与在途预留单、最近分摊成交、`external_unassigned` 手工交易隔离项及 Paper+Live 对账状态 `reconciliation`）。详情额外返回 `signal_hypothetical`、`backtest`、`simulation`、`paper`、`live` 五桶归因：`signal_hypothetical` 恒定 `counts_toward_realized_pnl: false` 且 `net_realized_pnl: null`，绝不把未成交信号计入已实现收益；手续费、行情或对账未完备时标记 `completeness_status: "unknown"`、`net_realized_pnl: null` 并列出 `unknown_reasons`。未启用账户功能时总览返回 `200` 与 `state: "disconnected"`，详情返回 `404`。
- `POST /api/v1/accounts/subaccounts/{account_id}/allocations`（必填 `Idempotency-Key`）：创建或更新虚拟子账户的定额（`fixed`）或比例（`ratios`，可选 `quantum`）资金分配。新建虚拟子账户默认 `execution_mode: "disabled"`、`execution_enabled: false`。超额分配或低于在途预留加锁仓成本时分别返回 `409 over_allocation`、`409 allocation_below_committed`。
- `POST /api/v1/accounts/subaccounts/{account_id}/bindings`（必填 `Idempotency-Key`）：为实体账户绑定父级版本化风控配置，或为虚拟子账户绑定子级风控配置与策略版本（支持 `dry_run: true` 预检）。强制核验父子风控支配约束（子限额放松父限额或超出分配资金返回 `409 parent_child_dominance_violation`）。首次绑定策略自动进入 `signal_only`（`execution_enabled: false`），已有策略只接受原三元组的重试，其他目标须走策略切换状态机（`409 strategy_switch_required`）。
- `POST /api/v1/execution/subaccounts/{account_id}/mode`（必填 `Idempotency-Key`）：在 `disabled`、`signal_only`、`execution_enabled` 间切换。降级至 `disabled` 或 `signal_only` 无需确认载荷，Live 切换至 `disabled` 保持幂等并立即撤销当前交易授权。夹带 `live_grant` 返回 `400 live_grant_requires_enable`。启用 `execution_enabled` 必须在 `confirmation` 中显式提交与当前上游预检状态逐项一致的确认摘要（`environment`、`masked_account_id`、子账户必填的 `sub_account_id`、`strategy_version_ref`、`strategy_digest` 和正整数 `binding_revision`、精确十进制 `capital`、当前绑定风控 `risk_limits_digest` 及 `max_order_notional`/`max_gross_exposure`/`max_daily_loss`/`max_drawdown_bps`），不一致返回 `409 confirmation_mismatch` 且不向上游转发。Live 还需提供预授权引用 `live_grant_ref`：当实体已持有持久交易授权（`live_grant_persistent: true`、`live_grant_mode: "persistent"`、`live_grant_expires_ns: null`）或非受管模式显式传入 `live_grant.persistent: true` 时，`confirmation.expires_ns` 须省略/为空，不设 8 小时固定到期且不受管理员登录会话过期影响；旧短期临时许可（`persistent: false`）继续强制校验 `ttl_ns` 在 `1..=8h` 内且与 `confirmation.expires_ns` 完全一致，绝不静默升级为持久授权。此接口不接收券商密码，首次默认关闭且不跨账户转移授权。
- `POST /api/v1/execution/subaccounts/{account_id}/strategy-switch`（必填 `Idempotency-Key`）：执行安全策略切换状态机（`begin`、`complete`、`abort`）。三种动作都提交当前正整数 `binding_revision` 和完整目标 `new_strategy`，其中包括 ID、版本和摘要。仅已绑定并处于 `steady` 时可发起。完成和中止时，目标应与 `pending_strategy_ref`、`pending_strategy_digest` 及原修订号完全一致。收到 `409 switch_state_changed_read_first` 先读详情并重新确认。`begin` 立即暂停旧绑定新单并返回 `in_flight_orders`、`residual_positions` 及保留中的当日风控占用。在途单未结清前 `complete` 返回 `409 in_flight_orders_pending`。结清后按显式 `handoff_mode`（`retain_legacy` 隔离保留旧仓或 `transfer_to_new_binding` 移交新绑定）递增 `binding_revision` 并落入 `signal_only`（`execution_enabled: false`），不静默平仓、不重复开仓、不重放旧信号、不重置当日风控配额。即使目标审批已撤销，仍可确认中止并回到原绑定的 `signal_only`，历史上无原绑定时回到 `disabled`。完成与中止均清除旧信号并推进修订号，须重新确认才能启用。
- `POST /api/v1/execution/stop-new-orders`（`Idempotency-Key` 可选，紧急一键触发省略时由网关自动生成）：随时可用的三级 `stop_new_orders` 停发新单围栏（`sub_account`、`entity`、`global`，支持 `trigger` / `clear` 与 `allow_close_only`），响应同时返回生效围栏、当前仍在途未结订单 `in_flight_open_orders` 与残余持仓 `remaining_positions`（明确区分停发新单与撤单/平仓）。

- `GET /api/v1/accounts/subaccounts/audit`：只读执行控制审计台账，见下文[审计台账读取](#审计台账读取)。路径段 `audit` 为保留字，不能作为 `{account_id}` 读取。

配套版本的 Finance 对虚拟子账户启用和策略换绑要求明确确认绑定修订。旧请求缺少确认字段时会被拒绝。网关不会用最新读取的版本或摘要冒充持有者确认。先查详情，核对 `binding_revision`、`strategy_version_ref`、`strategy_digest` 及适用的 `pending_strategy_ref`、`pending_strategy_digest`。在使用支持完整确认的配套版本前不要反复提交。关闭、降为仅信号及停发新单仍使用各自原有的权限检查。

每次受控写请求先在 PostgreSQL `app.subaccount_execution_audit` 追加 `intent`，结算后追加最终状态、版本与确认元数据。相同 `Idempotency-Key` 与相同载荷在已成功结算后重放原结果而不重复调用上游；不同目标或载荷复用同一幂等键返回 `409 idempotency_key_conflict`。若上游写超时，网关记录 `timeout_unknown` 并返回 `504 finance_timeout` 与明确回读路径；调用方应先读取 `GET /api/v1/accounts/subaccounts/{account_id}`（或总览）核实状态，且同键重试时网关也会先回读上游实际状态，回读失败不会再次提交，回读成功后由同一幂等键串行决定是否重试。比例分配按 Finance 的资金和最小单位精确向下取整。能核实已落账并恢复完整结果时，追加 `reconciled` 后返回 `200`。若策略切换状态已有变化或已观察到目标围栏状态，缺少原始回执时返回 `409`，应核对详情和在途单。相同键的冲突记录不覆盖原结果。

启用子账户前及重放时，Web 核对最近账本中的实体、通道、子账户、资金、风控、策略版本、完整摘要和绑定修订号，拒绝切换中的目标。Web 将版本引用、摘要和修订号一并交给 Finance，再由其在写事务内核对。受管主机还须核对已授权通道和目标子账户，不符返回 `403 host_channel_mismatch`。实体级确认不带三项策略字段。若资本、策略参数或修订号已变化，返回 `409 confirmation_mismatch`，保留原操作终态和回执。核对再次一致时可同键重放。绑定回执恢复仅核实并返回原请求指定的字段，未提交的策略或风控字段仍为 `null`。

原写入者仍持有数据库会话锁时，同键请求返回 `409 write_in_progress_read_first`。若外层超时取消请求，或 Finance 已确认成功而网关未能保存回执（`503 audit_outcome_unknown`），先回读账户状态，再携原键和原请求核对。对已失去写入者的 `intent`，网关仅允许核实后结算。证据不足时返回 `409 write_outcome_unknown_read_first`，不会再次提交。

在受管主机上或已配置私有实验室时，策略绑定、预检、开始与完成换绑、启用子账户均须命中[账户策略目录](#账户执行回执)的完整三元组。审批撤销或摘要不存在返回 `409 strategy_approval_required`。查询失败时停止这些写入，仍允许降级、停发新单或中止换绑。受管主机缺少实验室时返回 503。只有未受管且未配实验室的独立旧账本保留原有管理路径，不能据此推断策略可以执行。

策略绑定、预检与换绑按 `strategy_id`（最多 79 个 ASCII 字符）和 `strategy_version`（最多 32 个 ASCII 字符）分别校验。组合引用 `ID@v版本` 最长 113 个字符，当前、待交接、保留旧仓及历史记录均按此规则回读。超过任一分段上限的写入返回 400。金额字符串的整数部分最多 48 位，除零外不得有前导零，小数部分如存在须为 1 至 32 位。精度超限时拒绝请求。

账户总览在任一端关闭时返回 `disconnected` 和空列表。双端启用但没有实体或筛选未命中时返回 `unconfigured` 和空列表，保留仍生效的全局围栏。仅 `available` 携带实体。总览按唯一别名校验全部实体，保留响应体字节限制。状态与内容冲突、重复账户、筛选不符或围栏无效返回 `502 finance_invalid_response`。

未成交信号使用 `hypothetical_unfilled`，兼容旧拼写 `hypothetical`。该桶不得包含实际成交或已实现收益。缺失报价、费用或已实现收益分别由 Finance 标为 `missing_quote`、`missing_fee`、`missing_realized_pnl`。所有 `unknown` 归因均须附原因且已实现净额为空，缺失不补零。旧版 Finance 如仍在未知状态返回净额或省略原因，网关继续拒绝该响应，需配套升级 Finance。

实体详情的 `daily_attribution_series` 只列实际发生事件的 UTC 日期和子账户。每天独立保留假设信号、回测、模拟、Paper 和 Live 五桶，未实现盈亏不按日期摊派。迟到记录会更正原日期。累计 `attribution` 不随日序列筛选变化。

只读查询 `daily_limit` 为 1 至 1,500，默认 1,500。`daily_sub_account_id` 可指定单个子账户别名。首页返回最近一批，每页按日期与子账户升序排列。保留筛选并将 `daily_attribution_next_cursor` 原样 URL 编码传回 `daily_after`，向更早的记录续读。同一日期可能跨页。无别名代表实体自身，不能和其他子账户合并。切换实体或别名时重置游标。

在总览、详情及返回 `EntityAccountView` 的写接口（`allocations`、`mode`）中，配套版本的 Finance 会在每个实体账户附加只读券商估值 `broker_valuation`、初始资金核验 `initial_funding`，并在 `reconciliation` 附加双对账状态 `internal_tree_status`、`broker_reconciled` 与 `broker_status`，以及可选的持久授权状态 `live_grant_persistent` 与 `live_grant_mode`（`none` / `temporary` / `persistent`）。旧版 Finance 省略新增字段时保持向后兼容；新版返回时须通过严格校验（精确 `MoneyText` 字符串支持正/零/负 `net_liquidation` 及负 `cash_balance`/`available_funds`/`excess_liquidity`，拒绝浮点或 `NaN`/`Infinity`；核对 `freshness`、`as_of_ms`、`complete` 与 `missing_fields`、`initial_funding.verified` 与 `status`/`reason`、`internal_tree_status`/`broker_reconciled`/`broker_status` 以及 `live_grant_mode`/`live_grant_persistent`/`live_grant_expires_ns` 的一致性），非法或矛盾载荷返回 `502 finance_invalid_response`。券商净值与流动性分项仅用于管理员只读核验，绝不混入可分配本金 `verified_capital` 或放宽执行预检；未完成美元现金初始资金核验（`409 initial_funding_unverified`）、存在待对账不确定挂单（`409 reconcile_open_orders_required`）以及 Live 授权过期或因账户/父风控变更失效（`403 live_authorization_expired`、`live_authorization_account_changed`、`live_authorization_profile_changed`）均按原码透传，游客与公开看板始终不可见上述私有估值与授权状态。

#### 审计台账读取

`GET /api/v1/accounts/subaccounts/audit` 需要管理员 Bearer 或同源会话，返回 `Cache-Control: no-store`，与其他子账户接口共用 `FERTILE_ENABLE_ACCOUNTS=1` 开关（未启用时 `403 subaccounts_disabled`）。它只读本机 PostgreSQL，不调用 finance。

- 查询参数：`account_id`、`sub_account_id`（均为脱敏别名，规则同账户别名）、`action`（`allocate`、`bind_dry_run`、`bind`、`set_execution_mode`、`strategy_switch`、`stop_new_orders`）、`limit`（1～100，默认 50）和 `before`（正整数）。未知参数或不合规值返回 `400 invalid_audit_query`；数据库不可用返回 `503 database_unavailable`。
- 台账按阶段逐行追加。读取时把同一 `Idempotency-Key`、请求摘要、动作和目标的各行合并为一次操作，按 `audit_id` 降序返回 `{items, next_before}`。`audit_id` 为该操作首行的编号；下一页把 `next_before` 原样传给 `before`，末页为 `null`。
- 每项只含 `audit_id`、`action`、`target_account_id`、`target_sub_account_id`、`idempotency_key`、`request_sha256`、`outcome_status`、`http_status`、`error_code`、`created_at` 和 `completed_at`。`outcome_status` 取最近一条非 `replayed` 行的阶段：`intent` 表示尚无结果，其余为 `succeeded`、`rejected`、`timeout_unknown` 或 `reconciled`。`error_code` 仅在 `rejected`、`timeout_unknown` 时给出稳定结果码，其余为 `null`。`completed_at` 为该结果行的时间，仍处于 `intent` 时为 `null`。
- 操作员、请求 ID、认证方式、确认元数据、版本标签和响应快照均不返回。全局围栏的 `target_account_id` 为空字符串，未指定子账户时 `target_sub_account_id` 为空字符串。

### finance 路由组熔断

期权、行情 REST（含状态、WAL 与指标）、行情 WS、期权流的建立与恢复快照，以及订阅需求转发共享行情组熔断器。回测、策略、因子、作业事件源和就绪探测共享研究组熔断器。打开的熔断器只拒绝同组的 finance 请求，错误为 `503 finance_unavailable`。

W8 期权链、敞口、历史、场所深度、券商预算与覆盖，W9 期权流观察与核验，以及 W16 恢复快照可能尚未接入对应读源。若 finance 返回 HTTP 503 且错误正文符合契约，错误码为 `market_read_source_unavailable`，web 仍向客户端返回 `503 finance_unavailable`。此时 web 确认 finance 可达，停止重试并清零行情组连续失败次数。半开试探收到该响应也会关闭熔断器。其他 503、无效错误正文和网络故障沿用原有重试与熔断策略。

`/api/v1/system/status` 的 `finance.circuit` 显示研究组的 `closed`、`open` 或 `half_open`，为兼容旧客户端保留。`finance.circuits` 同时给出四路熔断器的快照：`research`、`market`、`accounts` 和 `radar`，每路包含 `phase`（`closed`、`open`、`half_open`）与 `consecutive_failures`（自上次成功以来连续不可达次数，成功后清零）。`radar.independent` 为 `true` 表示配置了独立 Unix 套接字，雷达读取使用自己的熔断器；为 `false` 时雷达读取与行情组共用熔断器，`radar` 与 `market` 数值相同。快照只读取内存状态，不发起 finance 请求。打开的熔断器在下一次同组请求到达且冷却期已过时才进入 `half_open`，因此快照可能在冷却期结束后仍显示 `open`。`/healthz/ready` 的 finance 探测使用研究组且只尝试一次。系统状态中的 `market` 在探测可达后读取行情组。行情组不可用时，`market.state` 为 `unavailable`。仍可读取 web 和数据库状态。

## 博客

| 方法与路径 | 请求及响应 |
| --- | --- |
| `GET /api/v1/blog/posts` | 公开读取文章页。`limit` 默认为 20，范围 1 至 100。`offset` 默认为 0，范围 0 至 10000。返回 `{items, next_offset}`。 |
| `GET /api/v1/blog/posts/{slug}` | 公开读取一篇文章，返回列表字段及纯文本 `body`。 |

每条列表记录包含 `slug`、`title`、`summary`、`author` 和 UTC RFC3339 `published_at`，按发布时间降序及 slug 升序排列。下一页传回 `next_offset`，到达末页或偏移上限后为 `null`。发布或撤下文章可能移动后续页。slug 最长 80 字符，使用小写 ASCII 字母、数字及分隔词段的单连字符。

列表和详情只读取已发布且已到发布时间的记录。草稿、计划发布、撤下和不存在的详情都返回 `404 blog_post_not_found`。非法分页返回 `422 invalid_blog_pagination`，数据库不可用返回 `503 blog_unavailable`。响应带 `Cache-Control: no-store`。渲染正文时保留换行并按文本显示。运维通过受控 PostgreSQL 角色维护文章。 [发布与撤下](../RUNBOOK.md#维护博客文章)

## 作业与行情

| 方法与路径 | 请求及响应 |
| --- | --- |
| POST /api/v1/backtests | 管理员 Bearer 或同源会话。Idempotency-Key 必填，1 至 128 个可见 ASCII 字符。JSON 请求接受原 `JobRequest` 或 `BundleSubmission`。返回 202 与 id。每次最多向 finance 发送一次 |
| GET /api/v1/backtests/{id} | 返回状态、请求、结果摘要及错误。仅非受管开发模式允许匿名读取旧版作业，StrategyBundle 作业仅管理员可见。找不到或不可见时返回 404 |
| GET /api/v1/backtests | 受管模式需管理员身份。按 id 递增分页。limit 默认 20，范围 1 至 100。将上页的 next_cursor 原样传给 cursor。请求和响应游标沿用 JSON 整数，终页的 next_cursor 为 null |
| GET /api/v1/market/status | 受管模式需管理员身份。读取行情来源、状态、快照时间、最大年龄及逐合约的 stale 与 age_seconds |

POST 写入关闭返回 403，鉴权失败返回 401，超过 token 的滑动窗口限额返回 429 并提供 Retry-After。幂等键冲突保留 409，参数错误返回 422。504 的提交结果未知，同一请求可用原始键重交，已知 id 可直接查询。GET、POST 仅调用内部 finance，不将管理员 token 传给 finance。

作业列表、详情、提交和按键查询返回 `Cache-Control: no-store`。

Web 从当前请求的管理员身份决定列表范围。仅在非受管开发模式下，匿名请求和无效凭据使用 finance 的 `visibility=legacy`，只列出 `DemoStrategy`、`SmaCrossover`。管理员读取完整队列。浏览器可传 `limit`、`cursor` 和 `include_summary`。`include_summary` 默认 `true`，设为 `false` 时每条作业的 `summary` 为 `null`。浏览器可打开作业详情读取完整报告。后台事件和通知的列表轮询也请求 `include_summary=false`。

滚动升级期间，旧版 finance 若因新增查询参数返回 `422 invalid_request` 和 `Invalid pagination`，web 会省略该参数重查一次，并在返回轻量页之前清空报告字段。

`cursor` 接受从 0 到 `9223372036854775807` 的任意整数。finance 在可见作业中按 `id > cursor` 升序查询。还有可见作业时，`next_cursor` 等于本页最后一个作业的 ID，末页为 `null`。相同公开作业之间、之前或之后的私有记录均不改变匿名页的内容与游标。

提交、按键恢复、详情和列表均保留完整的 `int64`。JavaScript 客户端读取大于 `2^53−1` 的 JSON 整数时应使用无损整数解析，并将原十进制值传回。[分页实现](architecture.md#finance-http-调用)

system/status 的 market 字段包含 state、fresh、source、updated_at、instrument_count 与 stale_count。仅在状态为 ready、存在合约且均未过期时 fresh 才为 true。finance 可回复但尚未 ready 时，web 仍可读取行情以展示过期原因。应用层不可达时，state 为 unavailable，fresh 为 false。

## 作业治理与决策信号

| 方法与路径 | 请求及响应 |
| --- | --- |
| `GET /api/v1/backtests/worker-status` | 管理员 Bearer 或同源会话。返回 finance 的 `WorkerStatus`：`queue_present`、`queued`、`running`、`leased_running`、`unleased_running` 和 RFC3339 `as_of`。计数只描述队列与租约，不代表 worker 进程存活 |
| `POST /api/v1/backtests/{id}/cancel` | 管理员 Bearer 或同源会话，会话须带同源 `Origin` 与 `X-CSRF-Token`，计入写入限流。取消排队或运行中的作业，返回取消后的 `Job` |
| `GET /api/v1/decisions/signals` | 管理员 Bearer 或同源会话。读取 finance 当前发布计划中的已批准决策信号，返回 `DecisionSignalPage` |

三个接口均返回 `Cache-Control: no-store`，匿名或无效凭据返回 401，不把管理员凭据转发给 finance，都使用研究组熔断器。

worker 状态可按研究组读取策略重试。web 校验 `running = leased_running + unleased_running`、队列不存在时计数为零且 `as_of` 可解析，不满足时返回 `502 finance_invalid_response`。

取消请求的 `id` 必须为正整数，否则在本地返回 `422 invalid_request`，不转发。合法请求只向 finance 发送一次，不自动重试。finance 的 `404 job_not_found`、`409 job_already_finished` 和 `422` 原样返回。取消后的作业沿用 `failed` 状态，`error` 为 `job_cancelled`，以便旧客户端解码；对已取消的作业再次取消返回 200 与同一作业。返回作业的 `id` 与请求不一致时为 502。超时返回 `504`，取消结果未知，应先读取 `GET /api/v1/backtests/{id}` 再决定是否重试。

决策信号的 `limit` 为 1～100（默认 20），`after` 为 1～256 字节的不透明游标，其他参数或越界值在本地返回 `400 invalid_decision_query`。web 原样保留 `schema_version`、`plan_sha256`、`access`、`items` 和 `next_cursor`。`target_shares` 为精确十进制文本，`replay_offset`、`seq`、`epoch` 与各纳秒时间戳为无符号整数文本，均不转为数值。终页的 `next_cursor` 为 `null`；下一页把 `next_cursor` 原样传给 `after`。游标以 `<plan_sha256>@` 开头，计划变更后旧游标由 finance 返回 400。

finance 未发布已批准计划（缺少 `read-v1.json` 或许可不满足本机记录要求）时返回 `404 decision_not_published`，web 原样返回，客户端应显示「尚未发布」。其他 404 视为契约不符，返回 502。web 还校验响应的 `schema_version` 为 1、`plan_sha256` 为小写十六进制、`access` 允许本机记录和派生且禁止再分发、条目数不超过 `limit`、同页信号种类一致、游标前缀匹配当前计划，以及十进制与整数文本格式，任一不符返回 `502 finance_invalid_response`。

## 策略实验室

持有者登录管理会话后，在策略实验室查看研究文档、因子及策略的版本关系，修改参数并提交离线回测。所有入口都要求管理员 Bearer 或管理会话。游客不能查询目录。读写响应和错误均带 `Cache-Control: no-store`。

| 方法与路径 | 操作 | 成功后怎样核对 |
| --- | --- | --- |
| GET `/api/v1/strategy-lab` | 读取 `strategy-lab.v1` 目录、数据区间、各版策略的参数及可用状态 | 数据缺失时查看 `dataset` 和策略的 `ready`。核对版本、因子顺序及 `best` 与 `active` 对应的运行摘要 |
| GET `/api/v1/strategy-lab/studies` | 读取已发布的研究问题、轮次、验证结果、证据和模型摘要 | 按轮次摘要核对预期、方法、反例及前后轮关联，空列表表示尚无记录 |
| GET `/api/v1/strategy-lab/study-curve` | 按当前课题、轮次、完整摘要和试验索引取已复核的增强曲线 | 核对 `curve_digest`、方案、原始点数、验证分界和预览点 |
| GET `/api/v1/strategy-lab/feedback` | 汇总框架、数据核查与纯行情请求进度 | 核对仍受阻、已续做、计划期限和已验证的交易日数 |
| POST `/api/v1/strategy-lab/backtest` | 提交 `strategy_id`、`version` 与完整 `config`，只用主机已配置的数据 | 核对 `run_id`、原参数、指标、因子五分组和验证段夏普。缺失指标为 `null` |
| POST `/api/v1/strategy-lab/activate` | 确认选用指定版本和 `run_id` | 返回 `active`，核对账户策略目录中的完整摘要 |
| POST `/api/v1/strategy-lab/deactivate` | 撤销指定版本和 `run_id` 的选用 | 返回 `inactive`，重新读目录确认指定摘要已移除 |
| GET `/api/v1/strategy-lab/account-strategies` | 只读账户可选策略、输入标的与最近回执 | 核对通道、实体、子账户、策略版本、摘要和修订号 |
| GET `/api/v1/strategy-lab/execution` | 查看历史独立窗口预先绑定的策略、运行、通道、当前状态和最近一次执行回执 | 未绑定时 `status=unbound`，标识和回执为 `null` |
| POST `/api/v1/strategy-lab/execution/start` | 兼容原有独立窗口的启动确认 | 检查 `enabled` 与新的 `binding_revision`。等到执行进程生成回执后再核对成交 |
| POST `/api/v1/strategy-lab/execution/stop` | 确认停止后续执行 | 核对 `enabled=false`，如需对账则由持有者处理未决订单和持仓 |

接口成功均为 200。研究记录仅允许一个分页游标，增强曲线要求四项定位参数，其余接口拒绝查询参数。五项写入复用管理写限流，必须提交 JSON 和唯一的 `Idempotency-Key` 请求头（1 至 128 个可见 ASCII 字符）。Cookie 写入还须附同源 `Origin` 与 `X-CSRF-Token`。同一 Web 进程在 10 分钟内将键绑定到动作和规范化请求，改动请求后复用键返回 409。同一版本的本机信号收到新切换确认后，重放已被取代的旧请求键也返回 409。Web 不缓存授权或回测结果，重试仍由 Finance 根据内容核对运行与当前状态。进程重启后先读目录或执行状态再决定是否重试。

本机信号的启用与停用只接受 `strategy_id`、`version`、64 位小写十六进制 `run_id` 和 `confirm: true`。安装方还需允许本机信号。信号与执行分别启停。切换信号不会提交订单、切换账户、申请 Paper 或 Live 权限。接口不接收路径、脚本、模型文件、行情记录或交易凭据。

### 账户执行回执

已登录的持有者通过 `GET /api/v1/strategy-lab/account-strategies` 查询 `account-strategies.v1`，无需查询参数、请求体、券商连接或历史执行窗口。Web 向本机 Finance 的 `account-strategies` 传递空对象，不读取账户数据库或真实账号。账户功能未启用（未设置 `FERTILE_ENABLE_ACCOUNTS=1`）或未配置实验室返回 503。非预期字段、重复回执或无效数值返回 502。合法空页的 `strategies` 和 `receipts` 都是空数组。已审核的策略在首次分配账户前即可查看。仅观察、暂停新单、未获得临时许可或策略已撤销时仍可读取现有回执。

- `strategies` 最多 512 项。Paper 和 Live 共用同一个目录，包含已选回测（`lab`）、独立批准的声明（`declaration`）和分钟计划（`minute`）。同时核对 `strategy_id`、`strategy_version`、`strategy_digest`。回测的摘要为 `run_id`，同一版本可并存不同参数，`active` 仅表示当前预览。撤销一个摘要不影响其他摘要。检查目标 `instrument`、全部 `inputs`、`frequency` 与可能为空的 `holding_bars`，通过[原有账户控制接口](#多账户虚拟子账户父子双层风控与三级停发新单围栏)预检、绑定或换绑后刷新详情。每个通道由持有者单独授权和启用。
- `receipts` 最多 512 项。仅当 `channel`、`account_id`、`sub_account_id`、上述三元组及整数 `binding_revision` 全部吻合才展示在当前绑定下。保留未知的 `reason` 机器码并提示核实。按 UTC 纳秒文本 `at_ns`、`signal_ns` 标注时效，`held` 与 `target` 为整股数，`stop_price` 为精确十进制文本。缺失值保留 `null`。未解析标的时 `inputs` 为空。
- `disabled`、`signal_only`、`waiting`、`holding`、`blocked` 与 `reconcile_required` 分别表示停用、仅观察、等待、持有、受阻与待对账。`submitted` 表示已提交，`ioc_remainder_cancelled` 表示余量已撤销，`filled` 表示全部成交。回执记录观察时的状态。当前许可、真实持仓和成交仍需查主机授权与对应账户账本。研究计划始终只读。
- 可选的 `last_order` 独立保留该绑定最近一笔已结委托的 `side`、申请股数 `requested`、成交股数 `filled`、结果 `status` 和纳秒时间文本 `at_ns`。全成、部分成交后撤余单、零成交撤单分别为 `filled`、`partially_filled_cancelled`、`cancelled`。旧回执可能缺少该项。最新观察可能已经变为持仓、等待或阻断，不应覆盖已有的委托结果。过期回执不证明进程在线。
- 实际佣金超过预留时，已入账的成交返回 `status=reconcile_required` 和 `reason=commission_over_reserve`。先核对成交、费用与资金，再重新授权。缺少佣金等情况仍按普通待对账处理，不能把缺失值当成零或重发旧单。
- 受阻时，`invalid_fee_reserve` 和 `insufficient_cash` 表示费用预留无效或资金不足。`wrong_quote_source`、`quote_changed`、`quote_changed_before_send` 表示行情来源不符或报价已变。`position_changed` 和 `stale_signal_before_send` 表示持仓已变或发单前信号过期。

### 历史独立执行窗口

旧窗口的启停还要原样带回 `channel` 和 64 位小写十六进制 `binding_revision`。主机预先选择通道、标的和预算并核验回测。通道仅允许内部模拟 `simulate` 或独立授权的 `paper`，不支持实盘。`ready` 表示当前主机条件允许，`enabled` 表示允许执行进程处理该窗口。窗口已完成时两者都可为假。成功启停会更换确认版本，重复旧确认或运行、版本、通道不匹配返回 409。不能通过修改请求改绑。未授权的 Paper 启动返回 403，撤销权限后仍可停止。账户绑定使用独立的整数修订号，不能混用窗口确认。已有子账户绑定时，即使处于停用或仅观察状态，也不要通过旧窗口尝试发单。

`armed` 和 `waiting` 表示等待执行。读取 `last_receipt` 中的交易日 `date`、阶段 `phase`、状态 `status` 和纳秒时间文本 `at_ns` 核实结果。`executed` 可能表示已入场并仍在持仓，也可能表示该窗口已结束。模拟结果为 `simulated`，实际 Paper 成交为 `filled`。`unchanged` 表示目标未变化，`pending` 需等待核实，`blocked` 表示条件不满足。停用不撤单、不平仓。遇到 `reconcile_required` 需在主机核对持仓或未决委托，不自动重发。

### 回测结果与调用限制

回测的 `metrics` 是全期统计。`validation_metrics` 单独给出验证期收益、夏普、回撤和交易数，保留负值和十进制精度。`validation_sharpe` 与验证期夏普一致。`training_periods`、`validation_periods` 为训练和验证的日线收益期数，两者相加等于日线数减一。旧版缺少这三项拆分字段时不要用全期数据填补验证期。

直接回测的 `equity_curve` 与 `validation_start` 同时出现时，曲线从全期首根收盘开始，累计收益、回撤初值为零。每条最多 1,500 点，保留验证分界两侧、首尾及完整十进制原文。`total_return` 是全期累计净收益，末点与全期指标相同。`benchmark_return` 是从同一起点买入并持有标的的累计毛收益，缺失时保持空缺。分界处不重算起点。

目录中 `gate_only=true` 的因子只作过滤条件，不决定方向。每个因子可返回 `cutpoints`。四个十进制字符串依次对应训练段的第 20、40、60、80 百分位，按非递减顺序排列。验证段沿用这些边界，等于边界的观测归入左侧分组。重复的边界可能产生空组。旧结果未提供该字段时只显示五组统计，不反推边界。

回测参数的权重、门槛、费用、资金与比例用十进制字符串，最多 18 位整数、16 位小数。线性、顺序及神经网络三种模式均需提交完整参数。向量按所选版本的 `factor_ids` 顺序排列，最多 32 个因子、64 个隐层节点。完整字段见[导出契约](../openapi/web.openapi.json)。

请求体上限 64 KiB，受全站更低上限约束。每个 Web 进程最多并行两个任务，账户策略和回执共用 6 MiB 子进程输出上限，其他动作上限 4 MiB，最长等待 12 秒，且受 HTTP 请求截止时间约束。身份、来源和许可拒绝返回 401 或 403。未找到版本或运行返回 404，状态冲突返回 409，超限返回 413，格式不正确返回 422，繁忙或限流返回 429。服务未启用或运行条件不具备时返回 503，无法核实响应时返回 502，超时返回 504。写入结果不明时先回读目录或执行状态与最近回执核对运行，不自动重试。

### 查看研究反馈与行情补采

管理员可单独打开「研究反馈」，无需先发布策略目录。`GET /api/v1/strategy-lab/feedback` 不接受查询参数。Web 用空对象调用 Finance 的 `feedback`，只读本机实验室中已导入的核查摘要、已有的研究记录和行情进度。此入口不能发起采集、下载行情、编辑意见或下单。

`lab-feedback.v1` 按课题和轮号统计轮次。同轮可同时含中断记录和完成记录，分别核查框架、数据。未核查、受阻、发现问题、通过、已续做的合计应等于记录数的两倍。后续记录确认该轮能继续时，原中断标为已续做，问题是否修复仍需核对。按类别及问题码合并相同问题，无码时按规范化描述归组。先列仍受阻和反复出现的问题，每组显示影响较大的状态，最多列 12 条来源，仅本机匹配的 SDK 轮次可跳转。详情受 100 组和字节上限约束，总计覆盖全部记录。

最多列出 100 项补采进度，未就绪的优先。核对请求编号、期限、原因和核验项数。已发布只说明持有机核验完成，研究端还要按原编号复验开发数据。旧记录只有总量时不推测来源。旧单标的记录的来源、状态与数量须对应整份请求。反馈关闭或尚未导入时请同时检查 Agent 的本地记录。服务未配置、数据异常和权限失效都不能解释成「没有问题」。

扩展范围带有 `coverage_unit="partition"`。同一交易日的标的、数据集、产品、频率或版本不同，按不同项核验。例如两项分钟行情和同一天的两类期权数据共四项。前两项就绪、期权尚未交付时可读到以下摘要。

| 字段 | 例值或核对方法 |
| --- | --- |
| `frequency`、`instrument_count` | `mixed`、3。频率另支持 `1d`、`1m`、`event` |
| `verified` / `required` | 2 / 4。列出起止日期，不按数量推断交易日历 |
| `source_coverage` | Databento 和 IBKR 参考行情各 1 / 1，ThetaData 为 0 / 2。最多三种来源，各来源的两项合计都须匹配总体 |
| `state`、`code` | `pending`、`missing`。同一来源部分核验时标 `partial`，逐源保留受阻原因 |

等待中的来源可继续核验。没有等待项时，任一来源受阻则整体受阻。所有来源均完成才能显示已发布。同状态的多个原因按代号字典序取首项。已取消、未获订阅许可和供应商重试用尽分别为 `cancelled`、`not_entitled` 和 `retry_exhausted`。不返回标的名称、用户数据目录、交易明细或数据集凭据。

### 查阅和复跑研究

持有者在策略实验室进入「研究记录」。Web 清空子进程环境并调用 Finance 的 `studies`，首页输入为空对象。按整轮从新到旧分页，每页最多 3 MiB，返回非空的 `next_cursor` 时用 `?cursor=<64 位小写十六进制值>` 请求下一页。旧游标返回 409 时从首页重新核对，不能将变更前后的研究拼接。结果必须符合 `strategy-studies.v1`。每轮的 `registered_at` 是本机登记时间，不能排除研究者此前已看过样本。`data.clock` 为 `public` 时按公开时间回放，可能包含假定的可见时间，`recorded` 表示按记录时间回放。`simulated_colab` 仅表示本地模拟，不构成托管 Colab 的运行证明。

接收机没有可用的版本目录时，持有者仍可独立请求研究记录。此时按当前许可展示存档，不能凭旧绑定复跑或启用策略。目录和研究接口分别校验权限。

同一课题可跨页，逐页依次保留每一轮。首轮的 `parent` 为空，后续轮次必须提供上一轮的完整摘要。网关按同页可见的轮号和摘要双向核对，与返回顺序无关。只有部分历史时，允许前一轮暂未出现，阅读端在拼页后继续核对。相邻轮次不匹配时拒绝该页并返回 502。核对 `object_ref` 的 `kind`、`id`、`version` 与 `digest` 四项。课题标识摘要固定在课题头，不能代替具体轮次摘要。目录因子、策略和模型也可提供各自的固定引用。当前启用、可用或最佳运行不参与定义摘要。缺少固定引用时不凭名称认定是同一版本。每轮可提供 `plan_digests` 和 `transfer_requests`，各最多 128 个互异的完整小写十六进制摘要。只按全值与计划或补采请求关联。

当训练与验证期数均已提供时，验证成交数不得超过验证期数或全期成交数，全期成交数也不得超过总期数。验证段没有成交时，排名字段 `validation_sharpe` 必须为空，即使路径统计中报告了零值。有成交时它必须与验证段的夏普值一致。

轮次的 `parent` 指向上轮摘要。复核会改变该轮摘要，请重新确认最新版本。每轮最多 24 项附表，每项最多 10 列、120 行，受单页字节限制。更长或更宽的附表按说明查看预览，完整内容留在本机 SDK。研究可以只提供表、折线、柱形或指标，不要求每项研究都有策略试验。空单元格表示缺失。日期、比例、基点与计数均以文本传输。仅接收受控的证据字段和模型输入、架构、训练截止日与输出用途。未声明的字段、原始交易路径、凭据或模型文件不得通过该接口提供。

同费率对照通过已有的表格证据交接。配套 Finance 可同时提供「成本敏感性」和「不同成本下的同日收益差」。前者列示各方案单独的累计净收益与风险，后者固定单边费率、信号与结算日，显示主方案减对照的日均净差、近似区间及剔除极端日期后的均值。空值保持缺失。Web 不从抽样曲线反推这些指标，也不接收额外行情数据。旧轮次没有这张表时继续显示已有证据。跨轮对照按名称及有序因子独立匹配。核对「同日配对复核」的说明，了解新增、移除或输入变更的未配对方案。

验证数据可分别包含 `first_signal`（首个信号日）、`first_settlement`（首次策略结算日）和 `first_target`（首个预测到期日）。有结算日时 `validation_start` 对应结算日。纯预测时取首个信号日。缺少这些可选日期的旧记录按原区间展示，不推测缺失的交易日。

独立预测的 `strategy_id` 与 `strategy_version` 同为空，输出角色为 `forecast`。`effects` 可选，说明哪些预测在开发对照中用于分数、仓位限制或回撤过滤。与目录绑定的模型给出策略 ID 和版本，角色包括 `feature`、`score`、`risk_cap` 与 `risk_filter`。管理员可查输出、期限、阈值和训练截止信息，权重保留在 Finance 主机。

模型摘要按训练环境 `venue`、验证期 Huber 损失 `validation_loss` 和损失上限 `loss_limit` 复核 `meets_threshold`。未达到阈值或使用本地模拟环境时仅供研究。达标也不构成执行授权。评分输出以系数加入手工得分，风险上限按波动率缩仓，风险筛选在预测回撤越限时否决，特征输出仅作为因子。

有诊断证据时，`loss_curve` 最多 1,500 个递增训练轮次，末项有验证损失时须与模型摘要一致。`feature_importance` 最多 32 个已声明输入，保留正负贡献。`calibration_bins` 最多 80 组，按输出分别核对样本数及递增预测值。观测均值和预测值使用原目标单位。不从权重、预算或阈值补造诊断。

每轮都需分别填写框架和数据反馈。待核查时不填写结论，核查通过须说明检查内容，发现问题或阻塞须同时给出具体观察、影响及后续处理。存在阻塞时不能保留假设。`failure_count` 记录重试或终止前的失败次数，不包含异常日志。中止的轮次仅保留申请范围及失败说明，不提供验证结果。

旧试验缺少 `result.validation_start` 时，`curve` 仅含验证段预览，最多 120 点。新试验的 `curve` 覆盖全期，若有重复的 `result.equity_curve`，两者必须一致。分钟数据另有纳秒 UTC 时刻 `at`、`start_at`、`validation_start_at` 和 `end_at`，同一日期内按时刻排序。纯事后观察标有 `observations_only=true`，不提供策略试验。

有 `curve_digest` 且轮次已复核时，按需查询 `study-curve`。只传课题 `study`、轮号 `number`（1 至 999999）、该轮 `digest`（64 位小写十六进制）和 `trial`（从 0 起的试验索引，最多 31）。Finance 逐次核对当前许可、轮次和预览点。Web 校验 `strategy-curve.v1` 的定位参数、分界、点数和曲线摘要。增强曲线返回 `min(original_points, 1500)` 点，原始点数为训练与验证期数之和加一。读取端再按当前选中的试验核对标签、摘要、分界、点数和预览，切换会话、课题或轮次后丢弃旧请求结果。旧证据缺失或摘要已变时保留有权读取的预览并提示重新核对。身份或权限失效时撤下相关私有内容。

基准路径需要当前展示许可。上游遮蔽逐点 `benchmark_return` 时仍保留研究摘要、策略净值、原轮次 `digest` 与 `curve_digest`。此时轮次或增强曲线另带 `projection_digest`。核验时仅移除此字段，将其余展示内容按键排序，序列化为紧凑 UTF-8 JSON 并附加换行，取 SHA-256 小写十六进制。受限投影中的每条曲线及重复预览都不得带基准。原摘要用于跳转和绑定，展示摘要不能代替它。若复算许可或依赖身份无法复核，增强曲线仍不可读。权限变化后清除旧基准并重新查询。

`holding_bars` 是持有期，与预测期 `horizon_days` 独立，二者均以行情条数计。验证期数减去缺信号的 `missing_signals` 等于每项因子的五分组样本数之和。到期标签数为 `max(0, periods - horizon_days + 1)`，再减去 `missing_labels` 得到预测分组样本数。缺省按原完整样本核对。试验还提供分段统计、筛选计数和止损笔数。`primary_factor` 必须对应本次输入的精确版本。`horizon_groups` 按训练段边界分组，统计下一期开盘到第 `horizon_days` 期收盘的原始收益。窗口可重叠，不能当作策略回报或独立留出结果。未通过、待复核及证据不足的轮次也可查询。

当前目录和研究快照的 `scope` 标识本次数据登记。仅当当前样本、策略与因子版本匹配且 `replayable=true` 时从历史记录载入参数。回测请求应带目录返回的非空 `scope`，变更后 Finance 拒绝旧值并返回 409。字段允许旧客户端省略，显式传入空值不合法。历史记录本身不会启用信号或执行，用户需单独确认新的回测和后续操作。

## 历史回测

GET /api/v1/backtests/datasets 返回标的日历、来源和首尾日期。SmaCrossover 参数和详情的 research 字段复用 finance 的生成契约。GET /api/v1/backtests/by-key 接收管理员 Bearer 或同源会话，以及原请求头 Idempotency-Key，返回已知 ID 或 404。它独立于写入限流，返回 `Cache-Control: no-store`。网页只有查不到原提交后才允许重试同一键与参数。finance 上游只收到幂等键。

`research.windows` 透传 finance 的 `50y`、`10y`、`5y` 和 `longest_sample` 窗口。`Window` 仅要求 `coverage`。窗口标识、标签、日历边界和诊断、覆盖原因、请求年限及会话计数等字段可省略或为 `null`，web 保留上游写法。`coverage: insufficient` 时，上游缺少有效指标，响应中的 `metrics: null` 表示不可用。

`Window.metrics` 引用 `WindowMetrics`。收益率和最大回撤是精确十进制字符串，年化收益率、夏普比率、波动率和换手率也使用十进制字符串，并允许省略或为 `null`。报告级 `research.metrics` 仍使用 `Metrics`。fertile 更新 web 契约快照后，frontend 应重新生成客户端，处理窗口和指标字段的省略及 `null`，并将不可用指标显示为「不可用」。

## 回测复盘

| 方法与路径 | 请求及响应 |
| --- | --- |
| `GET /api/v1/backtests/{id}/review` | 读取逐会话净值、回撤和基准净值，附账户类型和价格口径。无逐会话基准时，基准列为空并返回原因。 |
| `GET /api/v1/backtests/{id}/review/fills` | 读取成交与决策快照。可按 `instrument_id`、`start`、`end` 缩小范围。日期为 `YYYY-MM-DD`，包含边界。 |
| `GET /api/v1/backtests/{id}/review/blocked` | 读取被阻止或削减的订单。可按 `reason` 筛选，包括保证金相关原因。 |
| `GET /api/v1/backtests/{id}/review/bars` | 提供 `instrument_id` 查询回测快照中的日线。可同时指定 `start` 和 `end`，并用 `padding` 扩展两边各 0 至 20 根。沿用行情读取权限和限流。 |

成交和受阻订单按记录顺序分页。`limit` 默认 100，范围 1 至 500。用上页的 `next_cursor` 继续查询，保持筛选条件一致。终页游标为 `null`。金额、价格、数量和收益率保留 finance 提供的精确十进制文本。缺失的决策字段由 finance 标为不可用。

复盘继承回测详情的可见性。受管模式下需管理员身份。非受管开发模式下匿名请求只能看到公开作业，隐藏的 StrategyBundle 作业返回 `404`。K 线另需管理员 Bearer 或同源会话。web 根据已验证身份选择上游可见性，浏览器请求无此参数。所有复盘响应均带 `Cache-Control: no-store`，管理员凭据仅在 web 验证。

finance 返回 `state: unavailable` 和原因时，旧作业、尚无成功结果、研究数据源限制和没有 K 线各自保持可辨。`state: available` 的空列表表示筛选范围内没有记录。现有详情仍保留 `recent_fills`。web 的连接、超时和无效响应沿用 `503`、`504`、`502` 错误。

## 策略与研究

### 私有研究资料库

`GET /api/v1/research/library` 返回策略研究和 KOL 复核的只读快照。GET 和 HEAD 沿用研究区管理员 Bearer 或同源会话检查，任何响应均带 `Cache-Control: no-store`。无鉴权返回 401，来源不符返回 403。接口不接受查询字符串，带查询返回 422。未设置路径返回 503 `library_unconfigured`，文件缺失、超限、解析失败或并发读取已满返回 503 `library_unavailable`。错误响应不含路径或正文。资料库的可用性不影响策略接口。

版本 1 的 `as_of` 是资料截止日，`published_at` 是生成快照的 UTC 时刻。`documents` 和 `tables` 各最多 100 项，跨两组共用唯一的 `id`。分类 `kind` 取 `strategy` 或 `kol`。`sections` 按阅读顺序保留标题、纯文本及带表头的二维表。`columns` 与 `rows` 保存原表的列名及显示字符串，`date_column` 和 `category_column` 为可选筛选列名。金额、小数位和长编号保留原文。客户端只能按文本呈现正文及单元格。资料来源只允许固定 Google Docs 或 Sheets 编辑路径，工作表可带数字 gid。

版本 2 保留相同的文档、表格与容量约束。文档链接要求显式标签，表格链接要求数字 gid。新增 `sources` 按 `entry_id` 指向文档或阅读区，带修订、摘要、UTC 纳秒截止、角色、列规则和 `locator`。正文定位为 `sections:起序-止序`，表格为 `A1区域@表头行号`。`cards` 按 `research_id`、`version` 和 `card_digest` 绑定假设、出处和历史复核状态。研究任务只经 Google Drive 下发。`valid_until` 到期即拒绝。若刷新失败但旧副本仍获准，响应可能含 `stale_reason`，应显示旧版本和原因。受管 v2 同时核对 `DEST.readable`、完整快照、当前索引和归档。撤权、凭据缺失、不可识别状态、发布独占锁、待恢复事务、位置权限或摘要错误统一为 503 `library_unavailable`。

[版本化来源规范](library.md)提供独立工具、多批次合并发布（`--merge-batch`）、批次就绪诊断（`--inspect-batches`）、合成样例、回滚和撤权步骤。v1 的兼容导入保留如下。

可选的 `LibraryCard.study_scope` 按[受控映射](studies.md#为真实数据确认映射)绑定匿名来源、标的、可见性、窗口、比较基准和日期切分。费用另由卡片的 `cost_bps` 绑定。带映射的卡在 HTTP 响应中另有 `study_ready`，标记当前发布的资料与原表派生条件是否满足要求。未声明 `study_scope` 的卡在响应中不附带 `study_ready`（离线 `--inspect-batches` 会显式诊断缺失原因与阻塞条件，且磁盘文件不得自行声明 `study_ready`）。此值只用于核对阅读资料，不授予计算权限。未绑定的文字说明继续只读。

使用[离线导入说明](../RUNBOOK.md#私有研究资料库)生成快照。文件总量上限为 6 MiB，单表最多 48 列、20,000 条记录，全库最多 240,000 个数据单元格。入口不连接外部文档服务，不接收文件名、网址或凭据。

管理员或自动化 Agent 只需检索文档/表格目录、来源及研究卡元数据时，可调用轻量筛选接口 `GET /api/v1/research/library/summary`（可选查询 `kind`、`research_id`、`template`、`status`、`study_ready`、`entry_id`、`q` 与 `limit=1..100`），返回全库计数、文档章节计数、表格列定义与行数以及筛选后的 `sources` 和 `cards`（含实时核验的 `study_ready`），无需传输最高 6 MiB 的章节长正文和二维表 `rows`。原有的 `GET /api/v1/research/library` 保持零查询参数契约完全不变。

下表路径使用 `/api/v1` 前缀。所有请求使用 W1 管理员身份，响应带 `Cache-Control: no-store`。会话 POST 需要同源 Origin 和 CSRF token，脚本可使用 Bearer。POST 共用 W1 写入限额，写操作至多向 finance 发送一次。策略文档按原文交给 finance 编译或注册。

| 方法与路径 | 请求及响应 |
| --- | --- |
| `POST /strategies/validate` | 接受 `StrategyDocument`，即 `{format: "yaml" 或 "json", content: "<UTF-8 文件正文>"}`。200 返回 `StrategyBundlePreview`，包含策略 ID、版本、内容哈希和 `CompiledPlan` |
| `POST /strategies` | 接受同一文档，200 返回 `RegisteredStrategy`。同一 ID 和版本可重交同一规范化内容，异内容为 409 |
| `GET /strategies` | 可按 `id` 筛选，`limit` 为 1 至 100，默认 20，`after` 使用上页的 `next_cursor`。返回 `StrategyVersionPage` |
| `GET /strategies/{id}/versions/{version}` | 返回 `StrategyBundlePreview`，按该版本固定的输入元数据编译。未登记时返回 404 |
| `GET /factors` | 读取 `FactorReadPage`。可按 `factor_id`、`version` 筛选，使用 `limit` 和 `after` 翻页 |
| `GET /factors/screener` | 读取已发布截面因子排行榜 `FactorScreenerResponse`。支持按 `factor_id`、固定 `version`（拒绝 `latest` 等可变别名）、`review_state`、`universe`、`after`、`limit`（1 至 100）筛选。续页时将 `next_cursor` 原样 URL 编码传入 `after`，兼容 `rank@id@version` 和 `rank@id@version@kind`。研究索引标的最长 32 位，允许下划线。固定版本可含 `0.0.0-rc1` 及长数字修订次段，拒绝裸 `0.0.0`。Rank IC、ICIR、净收益、换手率、覆盖率及各股票池成分分位均为精确十进制字符串，零浮点，且绝不标记为可直接交易 |
| `GET /factors/correlations` | 按完整 `corr_matrix_ref` 读取已授权的固定版本相关矩阵。行列从 0 起，`row_start` 与 `column_start` 可独立指定，`limit` 默认 32，范围 1 至 64 |
| `GET /factors/{id}/evaluations` | 读取 `FactorEvaluationPage`。可按 `version` 筛选，使用 `limit` 和 `after` 翻页 |
| `GET /factors/{id}/evaluations/{evaluation_id}` | 必填查询参数 `version`，返回 `FactorEvaluationDetail`。未发布该版本评价时返回 404 |
| `GET /research/catalog` | 有界分页读取 `ObjectRef` 统一研究目录 `ResearchCatalogPage`（`limit` 1 至 200，支持按 `kind`、`category`、`id`、`instrument`、`topic`、`quality_status`、`review_state`、`visibility_partition`、时间窗及 `cursor` 筛选），附带结构化假设、公式 DAG、参数、出处、样本区间、数据缺口、相关性块、组合权重及验证/留出元数据 |
| `GET /research/lineage` | 按固定版本 `ObjectRef`（`kind`、`id`、`version` 及可选 `digest`，拒绝 `latest` 等可变版本别名）查询 `ResearchLineageResponse`，同时返回正向输入依赖 `forward_dependencies`、反向复用消费方 `reverse_consumers`、有向边及无环/许可完整性核验结果 |
| `GET /research/capacity` | 只读查询 Colab GPU 调度配额与 24 小时研究节点能力摘要 `ResearchCapacityResponse`（不接受查询参数）。兼容 `unconfigured`、`current` 与 `stale` 状态，剩余日算力额度 `remaining_daily_cu` 为精确十进制字符串，网关不读取研究机密钥或私有文件 |

文件正文上限为解码后的 256 KiB，以 UTF-8 字节数计。整个 JSON 请求另受 `server.max_body_bytes` 限制，默认 1 MiB。超过任一上限返回 413 `body_too_large`。finance 编译器的 422 响应携带诊断码、消息、JSON Pointer `error.path` 和从 1 起算的 `error.location.line`、`error.location.column`。带定位的注册冲突也保留诊断。校验只生成预览，注册绑定版本，finance 按固定版本和输入元数据读取计划。同一文件的预览与已登记版本在相同输入下返回相同的计划和内容哈希。

`BundleSubmission` 以 `strategy: "StrategyBundle"` 标识。用 `source: {kind: "inline", format, content}` 发送本次文件，或用 `source: {kind: "registered", id, version}` 选择版本。`start` 与 `end` 为 UTC 午夜的半开区间。数据集、成分和口径来自计划中的版本引用。finance 统一编译两种来源并固定回放，同一幂等键、计划内容及时间窗返回同一作业，不同内容或时间窗返回 409。作业详情中的 `BundleRequestView` 返回登记引用和内容哈希。

因子页的 `limit` 为 1 至 100，默认 50，`after` 使用上页的 `next_cursor`。目录和评价分页逐项核对请求指定的代号和版本。评价详情核对因子代号、版本与评价编号，返回其他身份的成功响应按 502 处理。发布快照提供 `as_of`、版本、覆盖、许可、成分范围和可用时间规则。没有已发布快照时，列表返回空 `items` 与 `as_of: null`。报告的成本、收益、IC 等精确数值保留十进制字符串，缺失指标保留 `null`。目录按原值返回 `state`、`tradable` 和 `selectable_for_backtest`，`research_only` 只用于研究展示。[web OpenAPI](../openapi/web.openapi.json)

即使当页不足 `limit` 条也要按 `next_cursor` 续页。网关核对目录与评价的顺序、末项游标和引用的同业因子权限。评价 `ic` 的期限是正整数，无需预设期限列表。评价指标沿用 `FactorDecimal` 原文，超过 32 位小数也不截断。

普通因子（`details.kind=factor`）的 `details.approval_horizon` 是首次登记时固定的验收期限，以输入的交易会话计，范围 1 至 4,294,967,295。缺省沿用 1。核对 `object_ref` 时保留原始字段的存在性，从 `details` 仅移除 `history`，再连同 `factor_id` 和 `version` 计算摘要。历史研究分支无此字段。报告仍可展示任意获准的评价期限，不能据此推断通过审批、选择回测或交易的资格。私有原始评价及分块由 Finance 保管，网关仅提供已批准的摘要和序列。

筛选页按名次、对象代号、版本、类型排序，同名次的定义与面板可分在两页。原有三段游标仍能续读。筛选、血缘和容量使用的 `ResearchDecimalText` 最多有 48 位整数和 32 位小数。网关按原始精度核对数值范围，筛选结果含撤销、过期或未获展示授权的条目时拒绝整页。

选择固定的 `factor_id`、`version` 和 `universe` 后再读取截面明细，最多 512 行。新版排行榜只给摘要和空 `rows`，旧快照可能带行。`histogram_bins` 统计完整截面的有效观测，常规 32 箱，各箱左闭右开，末箱含上界。缺观测不补零。常量可能仅有一箱非空，旧版单箱仍可读。

评价的训练和验证窗可有 `rolling_ic_series` 和 `quantile_equity_series`，分别按日期与期限、日期与组号升序。每个期限与每个分组分别保留最近 1,500 个有效点。任一序列被截短时标记 `series_truncated`。留出窗不提供逐点序列。分页可能因响应体积提前结束，单份评价不会被拆开。因子与报告若带 `object_ref`，网关核对类别、代号、固定版本和发布摘要。历史快照缺少引用时保留原始身份，不用裸代号拼装摘要。

矩阵引用按 `fertile://factor_corr_matrix/<id>@<version>#sha256:<64位小写十六进制>` 整体 URL 编码。响应包含固定引用、`factor_count`、全局偏移、`rows`、`columns` 和稀疏 `cells`。只返回上三角有值的单元，行列是全局序号。轴重叠时核对同一版本和摘要。缺失相关性保持未知。许可不足返回 403，指定版本不可用返回 404。

血缘相邻对象可附 `primary_metric`、`validation_score`、`deflated_score`、`combination_weight` 和 `gap_count`。只展示对应对象实际发布的值。依赖的 `metadata.gap_spans` 与行情覆盖的 `gap_spans` 用互不重叠的 UTC 左闭右开区间和原因描述缺口。不要用缺口总数反推具体时段。

### 研究计划

研究任务唯一投递入口是 Google Drive 的 `research-in`。Web 只提供 `GET /api/v1/research/plans`。GET 和 HEAD 均要求管理员 Bearer 或同源会话，成功和错误响应都带 `Cache-Control: no-store`。未登录返回 401，来源不符返回 403。计划提交返回 405，已移除的预览、控制路径返回 404。网关不会向 Finance 发送这些写请求。

可按 `schema`、外层 `state` 和 `study_id` 组合筛选。`limit` 为 1 至 64，默认 64。将上页 `next_cursor` 原样传给 `after`，更换条件时重新开始。`StudyEntry` 可另带 `title`、`hypothesis_summary`、`study_id`、`round_number`、`parent_plan_digest` 和 `object_ref`。同一课题可跨页，按完整计划摘要区分各轮和请求。这些外层字段不参与重写声明或计算原计划摘要。

`StudyIndex.items` 最多 64 条。读取不触发补数、同步或启动会话，也不访问任务载荷、云盘凭据、行情库或私有报告。网关核验每条 `plan.canonical` 的规范 JSON 和 SHA-256 小写十六进制摘要 `plan.digest`。每条上限为 16 KiB，历史矩阵任务 `research.v4` 上限为 64 KiB。嵌套的 `StudyPreview` 仅描述只读计划。

| 记录类型 | 身份与状态 |
| --- | --- |
| `colab-task.v1` | `plan.research_id` 为任务名。用规范文本内的 `manifest_sha256` 唯一定位原始任务，同名冲突可同时显示。进度必填，`state` 与 `progress.status` 一致。按任务锁定版本和[阶段与计数](studies.md#核对-drive-任务)核对补数来源、云端和 Colab 状态。可选回执仅含摘要 |
| `research.v2` 和 `research.v3` | 按研究代号和版本定位。保留日线 19 字段以及[七种历史事件模板](studies.md#为真实数据确认映射)的 30 字段。费用、UTC 纳秒和统计小数保留原始十进制文本 |
| `research.v4` | 四类矩阵或 GPU 研究保留固定版本的 `ObjectRef`，核对可选的 `schema_version`、`task_type`、`request_id`、`lifecycle_stage`。费用、容差和算力额度保留原始十进制文本 |

`stage_timestamps` 按完成顺序列出已知阶段的 UTC 秒，`held_reasons` 仅含受限原因代码。矩阵进度可带 `completed_shards`、`total_shards`、`failed_shards` 和租约中的 `active_venue_tier`、`lease_expires_at`。容量接口中的调度器与已验证节点按 `active_plans[].plan_digest` 关联实际租约，按资源档位和到期时刻分别计分片。缺少当前证据或租约过期时，不从历史阶段推测正在运行的设备。

`observed_trials` 表示实际观测试验数，最多 4,096，与 `accepted` 数量一致且不超过搜索预算。矩阵结果可带 `trial_score_histogram`、`top_trials`（最多 16 项）和 `loss_curve`。分箱和损失采用 `TrialDecimalText`，整数最多 48 位，小数最多 80 位。训练轮数与试验次数分别读取。`dispositions` 只按已产出对象的全部身份字段关联独立复核记录，缺省不推断采信。

以下规则仅适用于历史研究。先重放动作核对控制状态和当前修订。进度与控制状态冲突时省略该条的 `progress`，保留已核对的声明和控制流水。暂停后可以保留重新核验的已有报告。活动计划的尝试上限已降到零时，不接受排队或运行中的进度，已有终评与缺口仍可核对。取消后只保留不带报告、绩效或候选的取消、冲突和许可诊断。声明或控制流水不一致仍报 502。

进度显示同步时刻、已验收及待验的参数、失败与冲突、许可状态和匿名会话贡献。会话计数不提供设备身份。只有可核对的完成记录才显示报告引用和结论。指标保留十进制原文，缺失的 Rank IC 显示未知，模拟与真实输入分开。证据缺口和冲突需要另行复核。报告不能授予任何执行权限。

日线完成时只接受 `finding`。事件完成时只接受至少一条有效观察的 `event_finding`，连同来源、代码、开发和留出分区摘要及适用的事件检查点。若有效数不足滚动窗，`score` 为空。事件 `blocked/no_score` 只接受 `event_gaps` 的验证或留出阶段、数量和闭集排除计数，无绩效、报告或结论。矩阵任务完成时只接受 `matrix_finding`。核对分片数、绝对与相对误差上限、分配档位、显存和固定版本产出 `emitted_refs`。单资产不返回截面 `rank_ic`。见[匹配、回链与退化](studies.md#结果与退化)。

Finance 缺少列表接口或暂时不可用返回 503，读取超时返回 504。重复身份、摘要不符或不可信结果返回 502。网关仅返回固定错误，不回显上游诊断或文件位置。参见[只读接口决策](adr/ADR-0006-drive-study-status.md)。

### Paper 分钟策略库

与上表使用同样的 `/api/v1` 前缀、管理员和同源限制、会话写入 CSRF 校验及禁止缓存响应。只接受 `StrategyDocument` 的 `format` 和 `content`，解码后正文上限 **32 KiB**，整个请求仍受服务器上限约束。拒绝额外字段，不透传浏览器凭据。该库与日线回测版本独立，不能作为 `BundleSubmission` 发送。

| 方法与路径 | 请求及响应 |
| --- | --- |
| `POST /paper-strategies/validate` | 只校验，返回 `PaperStrategyPreview`。含 `strategy` 元数据和 `canonical` 规范 JSON 字符串 |
| `POST /paper-strategies` | 登记到本地私有库，返回 `PaperStrategyVersion`。同 ID、版本、摘要可重复登记，异内容返回 409 |
| `GET /paper-strategies` | 返回 `PaperStrategyIndex.items`，最多 512 份本机版本摘要，无正文 |
| `GET /paper-strategies/{id}/versions/{version}` | 读取指定版本的完整预览，未登记返回 404 |

`PaperStrategyVersion` 同时支持固定计划和可复用模板。v1 返回 `instrument_id`。v2 省略该字段，给出 `spec_sha256`（纯规则摘要）、`reference_count` 和 `backtest_count`。两版的 `asset` 都表示交易类型。开发标的、每次回测的全部角色、区间、输入摘要和指标只在受保护的校验预览或详情 `canonical` 内。客户端按完整内容摘要核对，不能从开发清单推导执行目标。参考角色只读。运行时角色绑定和实验选择在部署机单独固定，网关不接受绑定、审批或启停请求。先升级全链路，再在共用的私有库发布模板。

新版校验预览和指定版本详情可带 `supported_index_roots`。它表示当前 Finance 编译器能识别的现金指数根，供浏览器核对指数或证券角色。该字段位于规范正文外，与订阅、行情权限和运行授权分开，不进入内容摘要、版本列表或登记响应。网关不维护独立名单。旧版未提供时仍可读取正文，升级后再生成绑定草稿。

`content_sha256` 对 `canonical` 字符串的 UTF-8 字节求值，不带尾换行。`max_position_usd` 保持十进制字符串。`verified_at_ms` 为空表示没有云盘核对回执，有值仅表示上次成功核对的 Unix 毫秒。预览、登记、回执均不构成运行授权。云端同步、试跑固定版本和 Paper 授权独立操作。

两个 POST 要求 JSON 对象，`format` 与 `content` 都是字符串且各出现一次。位置数组、对象形式的枚举、重复或额外字段在转发前拒绝。过大、格式无效分别检查 413、422。登记只转发一次。发生超时、断连或 409 时，按原 ID、版本回查并逐字核对摘要。同摘要无需重交，不同摘要应检查来源并使用新版本。两个 GET 若返回 409（`paper_version_conflict`），应停止发布并核对本机重复版本。回查失败或尚无记录须先确认写入结果，禁止自动再次登记。排障仅记录请求号、状态和诊断码，避免复制正文或凭据。

## 管理会话与产品权限

| 方法与路径 | 请求及响应 |
| --- | --- |
| POST /api/v1/admin/session | 发送现有管理 Bearer 与允许的 Origin。201 返回 `csrf_token`、`expires_in`（秒），并设置 `__Host-web_admin_session` Cookie 与 `X-Admin-Session-Expires-In` |
| PUT /api/v1/admin/session | 发送有效会话 Cookie、Origin 与 `X-CSRF-Token`（拒绝携带 `X-Fertile-Background-Poll` 的后台轮询）。200 将会话有效期滑动续期至配置的完整时长，刷新 Cookie 并返回 `csrf_token`、`expires_in` |
| DELETE /api/v1/admin/session | 发送会话 Cookie、Origin 与 `X-CSRF-Token`。204 撤销服务端会话并清除 Cookie |
| GET /api/v1/me/capabilities | 200 返回 `subject`（`anonymous` 或 `admin`）及可见的 `products`。有效会话额外返回 `csrf_token` 与当前剩余秒数 `expires_in`（被动读取不续期；若携带已失效的会话 Cookie 则在响应中清除 Cookie） |

会话默认有效期 3600 秒（可通过 `WEB_ADMIN_SESSION_TTL_SECONDS` 配置 1 至 86400 整秒）。服务端权威判定会话到期：有效会话内的受保护写入、同站生产机主动操作、显式 `PUT /api/v1/admin/session`，以及附带有效 Origin、`X-CSRF-Token` 与 `X-Fertile-User-Action: 1` 的主动读取都会将会话到期时间滑动延长至距本次操作至少一个完整会话周期，并在响应头刷新 `__Host-web_admin_session` Cookie 与 `X-Admin-Session-Expires-In`。常规 `GET` 查询、SSE/WebSocket 周期复核、生产机 `status` / `research-status` 定时轮询及任何携带 `X-Fertile-Background-Poll: 1` 的请求均不续期。会话一旦达到到期时刻、主动登出或本机 `WEB_ADMIN_TOKEN_FILE` 轮换/失效，服务端立即清除会话并在响应头下发 `Max-Age=0` 清理认证 Cookie，迟到请求无法恢复过期会话。管理会话续期不会开启或延长任何实盘委托许可。

Cookie 使用 `HttpOnly; Secure; SameSite=Strict; Path=/`，作用域为当前主机。所有 Cookie 管理写入与显式续期都需 Origin 精确匹配，并发送会话的 CSRF token；新集成写接口收到显式 Bearer 和 Origin 时也校验 Origin。脚本可仅发送 Bearer。权限失败为 401 或 403，管理员登录及业务写入共享限流。会话、能力及集成接口返回 `Cache-Control: no-store`。

若设置了 `WEB_PUBLIC_ORIGIN`，会话登录和需要 Origin 的请求按该 HTTPS 值精确匹配。省略配置时，用于登录和 Cookie 会话的 Origin 仅允许 `http://127.0.0.1:<port>` 或 `http://localhost:<port>`，主机与显式端口须和唯一的 `Host` 头完全一致。代理转发头不参与判定。受保护的 REST 与 SSE 读取若省略 Origin，须有合法的回环 Host 和唯一的 `Sec-Fetch-Site: same-origin`。若请求携带 `Sec-Fetch-Site`，其值也须是 `same-origin`。WebSocket 握手、登录、续期与写入均要求明确的 Origin。Origin 校验失败返回 403 `origin_rejected`，能力查询按匿名处理。

受管模式下游客的 `products` 为空。非受管开发模式下匿名可见 `system`、`backtests`、`market_status`。管理员额外可见 `backtest_submission`、`integrations`、`restricted_market_data`、`notifications` 和 `strategy_research`。回测按原键查询、策略与因子、集成读取、通知读取和 W2a 行情网关使用 W1 管理员身份。

## 行情、自选与推送

### 确定性市场日历

`GET /api/v1/market/calendar?from=YYYY-MM-DD&until=YYYY-MM-DD` 使用现有受限行情读取授权，响应使用 `Cache-Control: no-store`。参数是 UTC 日界的半开区间，范围为 2007 至 2100 年且单次最多 93 天。区间事件与查询相交即返回，时点事件须在区间内。参数无效时返回 `400 market_query_invalid`。

响应包含按起始时刻和稳定 ID 排序的 `events`。各项包含事件种类及市场范围、用于显示的标题、UTC 起止时刻、来源时区、影响级别、适用标的和出处。空标的列表表示适用于所标市场。只有核验的公布时段标记为 `official`，依规则生成的提示标记为 `rule_derived`。区间末端排除。

| 范围 | 输出与覆盖边界 |
| --- | --- |
| NYSE 美股 | 2026 至 2028 年全天休市、13:00 美东早收盘及已核验交易日的常规时点。早收盘日省略常规 15:50、16:00 和 16:15 时点。 |
| 美元固定收益 | 2026 至 2027 年 SIFMA 建议休市而 NYSE 开市的日期。范围限 SIFMA 指定市场。 |
| 常规盘中参考 | 09:30 开盘、按伦敦 16:30 换算的欧洲收盘参考、NYSE 15:50 收盘竞价失衡时段、16:00 收盘及适用期权 16:15 收盘参考。欧洲参考时点未核验当地节假日或临时变更。 |
| 月度及季度期权 | 2026 至 2027 年第三个周五及季度集中到期提示。第三个周五适逢 Cboe 常规休市时，按此前最近的 Cboe 营业日推导。 |
| VIX | 标准月度 VX 按次月第三个周五之前 30 天的周三推导。该周三或对应周五逢 Cboe 休市时，改用此前最近的营业日。确认例外所需日历缺失的月份不出结果。时点是到期合约交易结束参考。 |
| 夏令时与季末年末 | 按美东规则计算夏令时切换和三个当地日之前的 09:00 提醒。季末、年末各取已覆盖的最后三个 NYSE 交易日。 |
| 永续资金时点 | 自 2026 年起按当前规则展示 Hyperliquid 每小时和 Binance 式 UTC 00:00、08:00、16:00。单一合约实际结算以平台为准。 |

`coverage` 分市场列出日历或规则的支持区间及来源。交易所日历未覆盖的日期不推定开市、休市或到期例外。服务运行时只使用固定核验的日历日期和 IANA 时区规则，无需实时行情、账户、远程日历或 AI 请求。[NYSE](https://www.nyse.com/trade/hours-calendars) · [SIFMA](https://www.sifma.org/resources/general/holiday-schedule) · [Cboe 期权日历](https://www.cboe.com/about/hours/us-options/) · [Cboe VX 规格](https://www.cboe.com/tradable_products/vix/vix_futures/specifications/) · [美国夏令时](https://www.nist.gov/pml/time-and-frequency-division/popular-links/daylight-saving-time-dst) · [Hyperliquid](https://hyperliquid.gitbook.io/hyperliquid-docs/trading/funding) · [Binance](https://www.binance.com/en/support/faq/detail/360033525031)

管理员通过 `GET /api/v1/market/calendar/external` 读取外部候选缓存。读取不会触发收费请求。`budget_exhausted` 仅在上游返回 HTTP 429 和 `credit_balance_exhausted` 时为真。其他 429 按普通拉取失败处理。两种情况均保留已有缓存，下一次拉取仍遵循四小时间隔。[本机用量查询](macro-evidence.md#查询最近-30-天)

以下路径使用 `/api/v1` 前缀。W2a 读取与流只允许管理员会话或 bearer，响应含 `Cache-Control: no-store`。浏览器会话的跨源请求被拒绝，WebSocket 会话握手还要求明确的同源 `Origin`。REST 行情和自选读取每分钟共享 120 次额度，超额返回 429 和 `Retry-After`。自选和 focus 写入沿用 W1 写额度，浏览器会话必须提供同源 `Origin` 和 `X-CSRF-Token`。

| 路径 | F10a 读取语义 |
| --- | --- |
| `GET /market/products` | 分页查询可记录产品和许可。来源可筛选。 |
| `GET /market/wal` | 以 `source` 和 `product` 读取已提交 WAL。使用 `after` 排除已读位置，使用 `through` 固定翻页上界。 |
| `GET /market/projection/latest` | 按 `source`、`product`、`channel`、`instrument_id`、`epoch` 和 `seq` 精确读取投影事件或修订。 |
| `GET /market/projection/market-partitions` | 按产品分页读取已投影的标的和通道，返回覆盖时间、最新位置、快照位置与当前投影水位。 |
| `GET /market/projection/market-partition-records` | 按标的和通道读取有界记录，使用 `through` 固定投影水位、`next_before` 向前翻页。 |
| `GET /market/watermarks` | 按源和产品读取 WAL 与投影水位。 |
| `GET /quality/finance-gaps` | finance F3 授权产品的缺口、覆盖和分页。按源、产品及可选频道、标的和窗口筛选。F10a 接受 UTC Unix 纳秒的半开窗口 `[from_ts, to_ts)`。 |
| `GET /market/instruments` | 从 finance 行情状态分页读取已观测的标的。可按来源筛选。 |
| `GET /market/bars`、`/market/trades`、`/market/derivatives` | 分别读取已提交的 bar、成交和永续上下文。保留 F1 数据与更正信封。 |
| `GET /market/chart` | 管理员读取 finance 已发布的图表投影和版本化指标。先核对当前产品的展示与本地留存许可，再校验返回的序列及许可。 |
| `GET /market/chart/indicators` | 管理员读取 finance 图表指标目录，包含版本、参数规则和默认值、输入、输出及绘图位置。目录内容与标的和周期无关，指标值通过 `/market/chart` 按来源查询。 |
| `GET /market/book`、`/market/quotes` | 对指定来源、产品、标的和频道按快照与连续增量还原盘口，可由同一盘口取得最佳买卖档。 |
| `GET /indicators`、`/indicators/values` | 列出 WAL bar 支持的 `close` 和 `volume` 数列，按 `indicator` 读取对应十进制文本。 |

图表投影请求包含 `instrument_id`、`source`、`product`、原生 `timeframe`（如 `1m`、`1h` 和 `1d`）、发布方的 `adjustment` 以及 UTC `start`（含）和 `end`（不含）。可传 `include_provisional`、`limit`（1–1000）和 URL 编码的 `indicators` JSON 数组，每项含 `use` 版本标识及 `params`。响应保留 finance 的 `series`、`provenance`、`coverage` 和 `next_start`。每根 K 线的 OHLCV 与指标值沿用精确十进制字符串，指标列按请求顺序返回，并保留预热与缺值状态。缺少投影返回 404。投影存在而缺少完整指标前缀时返回 422。此时可去掉指标请求以单独读取 K 线，或使用原有 WAL 读取。

直接查询保留 finance 的许可标签、源和产品、`as_of`、部分覆盖、可空字段、精确十进制值及大整数文本。WAL 和投影事件需通过本机记录与显示许可检查。既有 `GET /quality/gaps` 从 web 的获准质量快照读取。

WAL 视图使用 `source`、`product` 和 F1 `instrument_id`。盘口和报价还须指定 `channel`。视图每页最多扫描 128 条 WAL 记录，响应给出实际覆盖和继续游标。历史列表可用带时区的半开区间 `[from, until)` 筛选 bar 的开盘时间或事件的交易所时间，`as_of` 按首次可用时间筛选。盘口状态为 `observed`、`snapshot_required` 或 `unknown`，失同步后盘口及最佳档为空。报价为所选频道的观察。它的时效以观测时间与 WAL 覆盖为准。

`/market/book` 和 `/market/quotes` 逐条核验可见快照。单档快照也会完整替换两侧，缺少的一侧不会沿用旧报价。连接降级（`degraded`）、断开（`disconnected`）、缺口、重置或盘口修订都会使旧盘口失效。此时返回 `snapshot_required`，单独收到 `connected` 或后续增量仍不能恢复，须等同一分区的新快照。

finance 可因字节上限提前返回 WAL 页。直读 WAL 时沿实际 `next_after` 续读并固定 `through`。派生视图在本次扫描条数上限内读取后续短页，再用已校验的连续记录重建盘口和报价或筛选历史。`scanned_records` 统计过滤前的记录，匹配结果为空时也可能有下一页。

自选用 `GET /watchlists/{id}` 读取，用 `PUT /watchlists/{id}` 以 `{revision, instrument_ids}` 替换有序列表。未保存的自选返回 revision 0 和空列表。每次保存增加 revision，陈旧 revision 返回 409。web 接受最多 64 个不重复的 F1 标的 ID 并校验语法，finance 注册表验证见 [W15](#w15-订阅需求转发)。

`GET /market/depth-focus` 读取当前标的。`PUT /market/depth-focus` 接受 `action: set` 加 F1 标的 ID，或 `action: clear`，返回保存后的 `instrument_id`。盘口请求省略标的时使用该选择，清除后同一请求返回 `depth_focus_required`。自选和 focus 的 PUT 超过正文上限时返回 413 `body_too_large`。

`GET /market/subscriptions` 返回进程内单管理员额度 `web.limit`、`web.active` 与 `web.available`。浏览器会话与 bearer 共用 8 个 web 订阅槽。旧客户端可继续按原 schema 读取 `finance_lines: "finance_contract_pending"` 兼容字段。实际券商预算由 W8 的独立接口返回。

`GET /events` 返回 `text/event-stream`。事件数据为含 `schema_version: "1.0"` 和 `kind` 的 JSON，事件名称为 `job`、`alert`、`backup`、`permissions`、`reset`。作业、告警和备份来自现有只读来源，流只给最小状态字段。首次订阅收到权限状态与 `snapshot_required`；客户端通过 REST 取得初始快照。使用 `Last-Event-ID` 接续最近 128 个保留事件，ID 格式为 `<UUID>:<十进制序号>`。游标超出保留窗、进程代际变化、慢端掉队时返回 `cursor_unavailable`，告警窗口溢出返回 `alert_window_overrun`。收到重置后重取快照。流每秒检查空闲会话且在发送数据前重新鉴权，最多同时 16 条连接。

运维 SSE 和 [W16 期权流 SSE](#w16-期权流推送与续传) 在下游暂停读取时仍每秒复核 W1 身份，停服通知可提前结束流。会话失效、注销或连续 45 秒未向 HTTP 层交付完整帧时，web 释放连接额度，丢弃应用内尚未交付的载荷及订阅。运维 SSE 因权限失效而结束时，仍可收到不含游标的 `permissions` 撤权提示。已经交给 HTTP、代理或系统套接字的字节可能稍后抵达，客户端退出登录后应停止处理旧连接。

有订阅者时，Web 按三秒周期并发观察作业、告警和备份。已完成的来源在本轮结束时发布，尚在读取的来源跨周期继续，并保留自己的超时。同一轮的事件依次为作业、告警和备份。

事件流与业务告警共用作业读取逻辑，各自保存进度。每轮发现至多 32 个新作业，并轮流复查至多 8 个待跟踪作业。跟踪上限为 128 个。达到上限后仍读取列表并处理已结束的作业，遇到无法纳入跟踪的新作业时保留游标供下一轮重读。

告警按最近变更取 32 条，覆盖新增、确认与重复次数更新。两轮之间同一告警多次变更时推送最新状态。若有超过 32 条不同告警发生变更，先发送 `alert_window_overrun`，客户端需通过 REST 重取快照。

`GET /stream/market` 对有效的 WebSocket 升级返回 101。无效升级返回 400，身份或 Origin 校验失败返回 401 或 403，16 条连接已满时返回 429，finance 不可达时返回 503 `finance_unavailable`。finance 的就绪端点实际返回 HTTP 503 且正文符合健康检查契约时，web 将其视为可达但未就绪，仍允许客户端尝试订阅。升级完成后用文本帧发送 `subscribe`，选择源、产品、频道和标的，或显式设置 `use_depth_focus`。每条连接可持有一个订阅。八个共享槽位占满时，后续订阅收到 `subscription_quota_exceeded`。退订、断开、重置或授权失效均释放槽位。

数据帧沿用 F10a 的 F1 v1.0 事件格式。web 控制帧使用 `type` 区分 `checkpoint`、`reset`、`error` 和 `unsubscribed`。仅对通过当前展示许可的 WAL 发送数据。重连重新鉴权，提交最后确认的同分区 WAL `after` 游标。缺少可验证的盘口基线时收到 `snapshot_required`，消费者掉队时收到 `consumer_lagged`。重置后清空旧盘口，再建立订阅。连接内的上游、订阅及许可错误通过控制帧报告。

行情流与 REST 使用相同的盘口失效条件。客户端收到降级、断开、缺口、重置或盘口修订事件时应清空旧盘口。若新快照先于下一条盘口增量到达，可继续订阅。否则网关用 `snapshot_required` 重置订阅，不发送该页增量，也不推进该页确认位置。

连接建立或收到匹配的 Pong 后，服务端在 15 秒后发送 RFC 6455 Ping，每次携带新的 16 字节标识。无论是否订阅、是否有新行情，都需要在 30 秒内原样回复本次载荷。浏览器自动处理。主动发送的 Pong、过期的回复、其他命令和行情写入均不能续期。没有收到匹配回复时服务端中止在途读取，释放订阅并结束连接。客户端无需发送额外的 JSON 心跳。

服务端在各发送批次之间发起探测。等待回复时仍可并行写入和处理控制帧。发送中的一页连同末尾确认先完成，期间先到的业务命令按顺序暂存，最多 8 条，每条最多 4096 字节。队列满时暂缓读取并作废当前探测，避免将本端背压计入应答时间。发送完该页并依次处理已暂存命令后立即重新探测。收到这次匹配应答后才继续请求下一页。每批写入仍限时 1 秒，写入中断时直接释放连接。

Ping 和 Pong 不改变订阅或正在读取的 WAL 页。等待上游时每秒复核会话，收到页面及发送各帧前再次检查。退订或更换分区会中断旧请求。一个页面的事件和最后的 `checkpoint` 保持独立帧，按字节分批发送，批次不跨页。连接在收到确认帧之前断开时，客户端仍从上一个已应用的确认位置续接。

单帧超过 256 KiB 减 256 字节的文本预算时，服务在发送该帧前尝试通知 `consumer_lagged` 并关闭连接。写入超过 1 秒、失败或在写入时停服会直接释放连接，避免再次写入时送出残留帧。客户端需处理未收到重置帧就断线的情况。

## W15 订阅需求转发

受管模式下，管理员的自选仅写入 Web 数据库，盘口焦点仅在当前进程中生效。两个 PUT 均返回 `X-Finance-Subscription-State: local-only`。Web 不转发这些偏好，也不会在后台将它们同步到行情采集服务。采集范围由生产机配置决定。

在独立开发环境中，管理员调用 `PUT /api/v1/watchlists/{id}` 或 `PUT /api/v1/market/depth-focus` 时，web 用生成客户端调用 finance `PUT /api/v1/market/subscriptions/demand` 的 `allow_partial` 模式。自选继续以 revision 校验后存入 PostgreSQL。每次转发包含已保存自选的去重排序并集与当前焦点请求。finance 独立校验每个自选标的和深度焦点，并可接纳同一次请求中合格的部分。清空最后一组自选时发送空数组，清除焦点时发送 `null`。PUT 沿用管理员鉴权、浏览器同源与 CSRF 校验及 `Cache-Control: no-store`。

两个 PUT 的 200 响应带 `X-Finance-Subscription-State`。`enabled` 表示 finance 行情所有者已接收合格需求，实际覆盖请查预算和深度。`disabled` 表示采集关闭。未登记标的仍保存供展示和编辑。自选响应的 `unsupported_instrument_ids` 在最近一次注册表判定拒绝该组部分标的时列出这些标的。焦点由注册表确认后才更新，拒绝时返回 `400 unsupported_depth_focus` 并保留已确认焦点。

finance 的 `200` 和合法的部分接纳正文共同确认转发结果。收到完整的 `400 subscription_demand_invalid` 时，web 回退到旧版严格请求，以兼容仍在运行的旧版 finance。上游重定向和其他 2xx 即使携带合法状态正文也返回 `502 finance_invalid_response`。连接失败或熔断返回 503，超时返回 504。错误沿用 `error.code` 和 `error.message`，上游正文与浏览器凭据不外传。转发错误保留已保存的列表和 revision，焦点 GET 返回最近确认值。客户端应先 GET 当前值。web 将交互写入和每 15 秒一次的后台协调串行处理，读取数据库最新自选。上次转发超时或取消后，web 先向 finance 查询已接收的需求。最新需求已经生效时直接确认，仍有差异时提交最新需求。进程运行期间暂未确认的焦点也可随后协调，finance 重启后会收到当前快照。[恢复操作](../RUNBOOK.md#w15-自选与深度订阅需求)

## W8 期权、场所深度与券商线路

全部使用 `GET /api/v1`，沿用上文的管理员身份、Origin 校验、共享 REST 节流和 `Cache-Control: no-store`。finance 的 `access` 须匹配 `ibkr` 和对应产品（`opra` 或 `nasdaq-totalview`），带有效许可标签及 `display_live: true`。成功响应保留 finance 的 JSON，包括明确的 `null`、省略的字段、未知状态、精确价量与覆盖。web 槽位与券商实际占用独立计数。

| 路径 | 查询与输出 |
| --- | --- |
| `/options/chain` | 传已确认的正整数 `underlying_con_id`。可选 `expiry`（YYYY-MM-DD）、排他的 `after_con_id`、`limit`（默认 100，最大 500）。返回当前候选集的未到期期权、`as_of`、`discovery_complete` 和 `next_after_con_id`。续页沿用筛选条件，游标为 `null` 时结束。 |
| `/options/open-interest` | 可选正整数 `underlying_con_id` 或股票 `symbol`，两者互斥。不指定时默认优先 SPY。可选 YYYY-MM-DD 的 `expiry`、`session_date`、`compare_date`。默认 0DTE。观察日默认美东今日和到期日中较早的一天，即使没有读数也不回退。对比日默认同一到期日下此前最近有读数的一天。用 `window` 读取目录、观测点、覆盖、可比变化及各合约最后读数。 |
| `/options/exposure` | 传 F1 `underlying_id`，旧参数 `instrument_id` 仍可使用；两个参数同时出现时须相等。可选 `as_of` 查询精确估值时点，缺省取最新。OpenAPI 的 `scenario` 参数沿用 `ProductToken`。当前支持 `absolute`（默认）、`dealer_short`、`dealer_long`、`call_long_put_short`。web 在调用 finance 前校验情景。符合 `ProductToken` 但尚不支持的值（如 `fixture`）直接返回基线的 `503 finance_contract_pending`。语法无效的值返回 `400 invalid_market_request`。返回 `report` 的全链、0DTE 和其他到期桶，含 GEX、wall、flip 状态、OI 日期和局部覆盖。 |
| `/options/history` | 传正整数 `underlying_con_id`、纳秒十进制字符串 `start` 和 `end` 查询已取得的半开窗口 `[start, end)`。支持 `offset`、`limit`（默认 20，最大 50）。响应保留 `available`、`no_bars`、`expired`、`request_failed`、`as_of` 和 `next_offset`。批次变化后从头分页。 |
| `/market/depth` | `symbol` 为 QQQ、AAPL、MSFT、NVDA、AMZN、GOOGL、META 或 TSLA。读取 Nasdaq TotalView 场所深度，含权限确认、同步状态、档数、`received_at` 及可空的 `market_data_type`。W2a 的 `/market/book` 继续提供含 focus 的 WAL 盘口。 |
| `/market/subscriptions/budget` | 返回账户线路上限、预留、常驻股票、热点期权、轮换占用、调度阶段、发现及观察计数。 |
| `/market/subscriptions/coverage` | 传正整数 `con_id` 和 RFC 3339 的 `start`、`end`。返回观察区间 `covered`、`uncovered`、`unknown` 及可空的 `last_observed_at`。 |

持仓量的观察日默认为美东今天与到期日中较早的一天。到期日缺省时等于观察日。比较日必须更早，省略时选最近一个有同到期日观测的更早日期。无样本的日期保留空数组。每个五分钟桶保留最后的接收时间和当天已观测合约的最新张数汇总，缺少一侧为 `null`。该字段以精确整数字符串传递。分时 `change` 与各自末次读数的 `latest_change` 只比较两日相同合约。当前 IB 回调无法证实 OI 业务日期。网关核对选择条件、时间桶和数字格式后透传原文。窗口只保留在 finance 进程内，未获录制许可。

网关按合约逐条核对观察日最后一个桶的认购、认沽张数、已观测合约数和最后接收时刻。合计沿用当天各合约的末次读数，早先桶的读数也可计入。零张与未观测分开处理。若同一编号的合约条款发生变化，finance 会省略该合约的前日读数，因此不能用现有明细反推比较日完整总量。两日末桶的美东起始分钟相同时，观察日末桶的 `change` 必须与 `latest_change` 一致。末桶时间不同时，网关根据明细复算 `latest_change`，分时变化只核对对应桶的匹配数量上限和数值格式。汇总与明细冲突返回 `502 finance_invalid_response`。

在仓库根目录运行 `SQLX_OFFLINE=true cargo test --release --locked --lib full_interest_window -- --nocapture` 可复核 [2,048 份合成合约的双日窗口](../src/market_options/interest/tests.rs)。该用例取预热后五次校验耗时的中位数，不计网络、输入构造或 JSON 解析。

旧期权链占位参数 `instrument_id`、`as_of`、`offset` 已弃用。仅提交有效的旧请求形式时仍返回 `503 finance_contract_pending`。成功读取需从行情所有者取得已确认的 `underlying_con_id`，并使用游标分页。两种查询形式的专用参数须分别使用。

参数校验失败返回 400。展示未获准返回 `403 market_display_denied`，上游查无快照或窗口的 404 保留，错误响应仍使用 `error.code` 与 `error.message`。上游异常归为 502，来源未接线、连接失败或熔断为 `503 finance_unavailable`，超时为 `504 finance_timeout`。接口使用 finance 已取得的数据，历史读取不触发下载。

部署前置条件见[运行手册](../RUNBOOK.md#w8-期权和场所深度)。

## 市场雷达

以下读取限管理员，沿用同源检查、行情 REST 每分钟 120 次共享限额、禁止缓存以及行情熔断器。不会由请求启动新的券商订阅或回补任务。实际展示的每一项产品须允许本地记录、计算和实时展示，禁止个人网盘备份。仅接受 `local/ohlcv`、`ibkr/underlying`、`thetadata/options` 对应来源。通过校验后仅返回公开契约中的字段，保留价量、大整数和收益的字符串精度。

- `GET /api/v1/market/radar` 返回纽约时钟、来源状态、全池统计、配额、分页候选、最近的异动、切换、闭合分钟信号和最近一次盘后复盘。可选 `scope=all|selected|live|waiting|expiring|flow|premarket` 过滤候选页，`symbol` 为精确大写底层代码并同时过滤各明细。默认 `offset=0`、`limit=50`，分别允许 0～100000 与 1～100。汇总不随筛选变化。订阅、实时、指标就绪分开统计。`totals.daily_ready` 指可计算日 RSI 数，`quote_ms` 指本机接收最新价的时刻。`l1.updated_ms` 指本次订阅最近一次有效顶档更新，成交价可缺失。AD 和 VOL 指数的上涨、下跌与持平数由 `advancing`、`declining`、`unchanged` 表示。只有 NYSE 和 NASD 的 TICK 指数允许零或负的最新值。`history_stopped` 表示 IBKR 当日已停止该标的的历史分钟请求，可与仍有 L1 行情同时存在。主动方与假定对手方张数为报价估计，无法确认做市商身份或总 GEX。0DTE 按最后交易日归组，上午结算系列可能显示次日到期。
- 主查询支持 `board` 和 `focus`。例如 `?board=HOT_BY_VOLUME&scope=waiting` 找异常放量榜上仍在候补的股票，`?focus=multiple&scope=expiring` 找同时上多个榜的 0DTE 标的。两项可与原范围和标的取交集，单榜按绝对名次分页。未知代码或重复参数返回 400。完整代码清单见[采集说明](https://github.com/viramoon/finance/blob/main/docs/integrations/market-radar.md#ibkr-市场扫描)。
- 启用后 `scanner.boards` 含各榜状态、最近接收时间、命中、入池和实际实时数。汇总 `matched` 是跨榜去重后的上榜数，`seen` 是该日上过榜的股票数。行内 `scan_hits` 给出各榜名次、上一批名次和连续出现次数，`changes[].scan_hit` 保存加入时的主要榜单。复盘 `via_scanner` 按发出信号时的原始入池组计数。历史切换和当前上榜独立。
- `focus=scanned|multiple` 只看当前在榜或多榜交集。`focus=rapid_up|rapid_down` 使用有实时覆盖和四个连续闭合收盘价的本地列表，阈值为三分钟正负 1%。`motion.measured` 表示可计算范围，`up`、`down` 分方向计数。变化百分比 `move_3m_pct` 以十进制字符串传输。缺失和零变化分开。
- `GET /api/v1/market/radar/alerts` 使用 `session_date` 查询当天或过去 14 个自然日中任一日的已观察大单。可选 `symbol`、`expiry`、`kind`、`taker` 和 `min_premium`（整美元，最多 12 位），先过滤，后按时间倒序返回至多 100 行。将 `next_cursor` 原样作为 `before` 续页并保留其它条件。网关核对逐笔方向、下限、时序和续页键。覆盖信息包括首末观察时刻、连接、中断和丢弃的迟到数，不能推断中间无缺口。
- `GET /api/v1/market/radar/interest` 必填实际期权根 `root` 与到期日 `expiry`，支持指定公布日 `session_date` 和更早的 `compare_date`，日期均为 YYYY-MM-DD。返回两日持仓量、推定业务日和按可比合约计算的变化，明细最多 500 行。缺测保持为空。分时接收轨迹另见 `/api/v1/options/open-interest`，两者不可拼接为实时 OI。

不合法的参数返回 400，访问或展示许可不足为 401 或 403，限流为 429。上游未启用时返回 503。上游标的、日期、状态和数量冲突时按无效响应处理。[部署与排查](../RUNBOOK.md#市场雷达)

### 分钟历史覆盖与三层水位回执下钻

`GET /api/v1/market/radar/coverage`（对应 `marketMinuteCoverage`）与 `GET /api/v1/market/radar/watermarks`（对应 `marketRadarWatermarks`）均为管理员同源只读接口，沿用受限产品鉴权、限流、超时、断路保护和 `no-store`。只查看 Finance 的私有账本，既不请求券商也不触发补采。授权拒绝为 403，未配置或账本不可用为 503。

纽约周日至周四 18 时起，IB 定月期货水位可查询次日交易分区。混合页逐行校验，股票和期权仍以纽约自然日为上界。历史期货的分钟覆盖允许 `blocked` 携带 `outside_lifecycle`，保留原始分钟状态串。

- `GET /api/v1/market/radar/watermarks`：可选按 `source`（`ib`、`options`、`tape`、`events`，兼容查询别名 `ibkr`、`theta`、`flow`、`macro`）、`symbol`、`start`、`end`（不超过 93 个自然日）和 `limit`（默认 50，范围 1～200）读取三层水位汇总 `sources`（最新数据时刻 `latest_data_at`、已核验 `history-drive` 双副本归档水位 `verified_archive_at`、已发布研究快照水位 `research_snapshot_at`、下次重试时间、待回补窗口、按受控原因积压分布和抽样缺口标的）及按日分区回执明细 `partitions`（`partition_key`、`receipt_sha256`、`archive_replicas_verified`、`research_snapshot_published`、`attempt_count`、`due_ms`、`failure_cause`、`settled_sparse` 与多轮复核计数 `settled_sparse_detail`）。网关拒绝含宿主机绝对路径、`..`、IBKR 账户号或越界计数的上游响应。

| 查询 | 约束 |
| --- | --- |
| `symbol` | 股票、ETF、受支持指数、定月期货或精确期权根。仅覆盖接口接受限定产品的股票和 ETF，例如 `EQUS.MINI%3ASPY` |
| `start,end` | 纽约日期，从 2007-01-01 至当地今天，含首尾不超过 93 个自然日。定月期货从纽约 18:00 起可查次日的分钟覆盖 |
| `expiry,strike,right` | 期权必须同时提供，行权价精确至千分位，方向为 C 或 P。省略整组则查底层 |
| `detail` | 可选区间内的一天，仅该日附带已返回的分钟 OHLCV。指数没有股票成交量 |

未限定产品的底层需 IBKR underlying 授权，期权需 ThetaData options 授权。限定 `EQUS.MINI:` 的底层按原代码、股票资产和独立 `databento/equs.mini` 展示许可核对，成交量为覆盖场所观测到的股数。MINI 仅附本地逐日回执及已知重试时间，不使用 IB 水位或推断稀疏无成交。没有同产品数据时不会切换来源。网关核对来源、合约回显、连续日期、状态串、未来分钟、真实柱的顺序与精确价量，以及可选的 `watermarks` 和逐日 `receipt` 分区回执（含盘后多轮确认稀疏无成交 `settled_sparse` / `no_trade_confirmed` 与已归档释放 `'a'` 掩码）。响应字段不符返回 502。每一天从 `start_minute` 开始，`minutes` 每个字符表示一分钟。休市或到期后为空串。状态与原因只接受白名单，不转发供应商报文。

定月期货用核准的最后交易日标识，例如 `6E-20270315`。合约月和实际到期日各自保存。雷达、水位、生产状态缺口样例与分钟覆盖共用从 Finance 生成的[名称表](../src/market-names.json)。可以识别的历史名称不代表已获许可或常驻订阅。VXM、XSP 和两所的 TICK、TRIN、AD、VOL 不占常驻额度。历史宽度指标只允许两个 TICK 指数的分钟价格为零或负数。水位可省略来源或选 IBKR。期货不适用期权合约查询和叠加。

定月期货的 `start_minute=0` 表示纽约前一日 18:00。第 360 分钟对应交易日 00:00。常规时段有 1380 分钟，提前收市有 1140 分钟。分钟结束 2 秒后才可展示已闭合数据。旧期货记录的 `start_minute=570` 和非期货记录仍按纽约当日零点起算。逐日的多轮稀疏确认回执须与当天分钟总数一致。

跨日定月账页只有在最后交易日、Finance 返回了经核验的 `last_trade_at` 且纽约日期一致时才可展示最后一日的分钟。截止后的连续尾段须全为 `o`，不允许出现成交柱，不计入未收完或可回补的分钟。回执保留原始交易日长度。错误的日期、错位的截止时刻及非期货混用该字段均返回 502。旧式最后交易日无可核验账页仍可返回空串。

期权分钟覆盖支持原有账本和逐合约条款账本。沿用该挂牌根的提前收市日和延长时段，合约必须完整。未返回、明确零成交与来源暂不可用分开显示。无法核验本地设置或读取权限时不合成分钟。

| 编码 | 展示口径 |
| --- | --- |
| b / p | 有柱 / 盘中临时柱 |
| z / q | 明确零量 / 盘中临时零量，不返回虚拟价格 |
| n / l | 已查询没有给柱（在 `settled_sparse` 下表示盘后多轮确认无成交） / 盘中已查未给柱 |
| u / w / r / x | 未排程 / 等待 / 重试 / 停止，结合当日状态和原因处理 |
| a / s / f | 已归档释放 / 独立种子不可展示 / 分钟尚未闭合 |

### 本地期权研究与时点一致（PIT）叠加

以下 GET 接口共用上述管理员、同源、限流、禁缓存与可选行情断路保护。必须允许 ThetaData 期权本地记录、非展示计算和私有展示。叠加视图独立核验底层展示许可，股票和 ETF 只使用 Databento EQUS.MINI，现金指数使用 IBKR 对应指数。没有云盘备份许可的本地账本不会通过这些接口传输到云盘。用户浏览仅查已保存数据，不发起上游采集或下单。与上面的实时榜单分开保存和分页。

| 路径 | 必填条件 | 返回与限制 |
| --- | --- | --- |
| `/api/v1/market/radar/option-overlay` | `symbol`、`session_date`（可选 `minute=570..959`、`bar_close_ns`、`expiry`、`max_contracts=1..200`） | 按指定分钟收盘纳秒截止时刻同步返回底层分钟 K 线、看涨/看跌成交额与净主动量汇总、ATM 与 25D 代理隐波偏度摘要及期权链合约行；网关强制校验 `quote_ts_ns <= bar_close_ns` 且 `oi_available_ts_ns <= bar_close_ns`，排除 T+1 盘后公布 OI 或未来报价前视污染，全字段精确十进制字符串。可选的 `term_structure` 和 `smile_points` 同样遵循截止时刻和展示许可，最多 128 个到期日，每日最多 64 个实测波动率点，独立于本页合约数量 |
| `/api/v1/market/radar/heatmap` | `root`、`session_date` | 每页至多 21 档行权价和 8 个到期日的双边合约。用 `expiry_offset` 换到期组，`strike_offset` 和 `center` 二选一。切换到期组后重新定位行权价。`zero_dte=true` 按最后交易日筛选，日报和曲线仍覆盖全根 |
| `/api/v1/market/radar/prints` | 上述根与交易日，再给完整的 `expiry`、`strike`、`right=C或P`，或单独设置 `unusual=true` | 按时间倒序每页最多 50 笔。完整合约也可以只看异常大单。将 `next_cursor` 原样作为同一查询的 `before`，不跨合约复用。合约首页带分钟、近 62 个自然日的公布记录和截至所选日的累积观测 |
| `/api/v1/market/radar/reconciliation` | `root`、`start`、`end` | 最多 62 个自然日，含首尾，仅返回已发布的日报。观察期内有无整天漏采须另外使用采集端 audit 验证 |

新叠加查询同时提交 `listing_root`、`underlying_id` 和 `asset_class`。`symbol` 必须等于实际交易根。例如 SPXW 系列用 SPXW 查询，底层为 SPX，类别为 `index`。普通股票及 ETF 可以用 `equity` 请求，再核对上游给出的实际类别。身份不明的调整系列使用 `unknown`，保留原根与张数。不剥去数字，不借用相似名称的行情。漏传部分身份参数、错误对应和非法到期日返回 400。全部省略仅供原有 v1 存档，不能把旧读数当作已核验规格。

收盘时点前无可见底层、许可不符或身份不明时，不用其他来源拼接。检查 `reference_source`、`reference_available_ns` 和 `missing_reason`。有参考柱时按同一收盘时点核对价格和实值方向。链、期限和微笑曲面的原生合约键由实际系列、到期、千分位整数行权价与 C/P 构成，曲面可以超出当前链页。逐笔及热图另有 `native_id`，有证据才给出目录合约、底层、`spec_version` 和 `multiplier`。交割数量不能代替权利金乘数。

叠加查询按到期日依次核对微笑曲面和期限结构。链页与曲面都出现的同一合约必须给出数值相等的隐含波动率，十进制尾零不影响比较。相同行权价的看涨、看跌合约分别核对。两处合约去重后的总数不能超过 `activity_summary.visible_contracts`。同一合约缺值、数值矛盾或计数不足时，网关返回 502。

统计张数分别记录已计价、未计价及原因。只要存在未计价成交，受影响的全量权利金或加权比率就不可用。`known_premium` 只代表有证据的部分，不能当作全量或与全量相加。查询热图或逐笔时，未知乘数不能生成大单、聚类或合约 Gamma 敞口。身份、时点、覆盖度和金额互相冲突的回包按上游无效响应处理。

`root` 是实际期权根，例如 SPXW 和 SPX 分开。观察日期从 2012 年起，至纽约当天为止。价格、张数、成交额、比率、序号、纳秒时钟使用生成契约中的精确字符串。当天毫秒按纽约时间解释。网关核对请求回显、合约身份、报价时间与顺序、可判向权重、分子分母边界及零分母。查询参数错误返回 400，非法上游响应不会作为行情透传。

热图及合约历史卡片的 `volume` 必须等于逐笔累计量 `tape_volume`。日终量 `eod_volume` 单列，只有日终量时前两项为空。网关拒绝将日终量填入逐笔字段的响应。大单分页按纽约交易日、成交毫秒、合约、有符号序号、场所和条件码区分成交。升级 Finance 与 Web 后从首页重新翻页。

逐笔的 `live`、`ordered`、`strict`、`inclusive` 分别保留实收、当日顺序、历史严格早于和历史包含同毫秒的报价。成交笔数去重，不把同一成交的四份证据相加。日汇总和明细的更新可以错开，应检查 `pending`。连接仍在采集或未正常关闭时 `stream_open` 为真，`stream_invalid` 是全流的无效记录数，`source_conflicts` 为本根源冲突。缺失不能折算为零。两侧覆盖率分别以 `base`、`other` 为分母。按价差估算的流量和按 OI 假设的 Gamma 暴露均不能识别真实做市商持仓。

## W9 期权流观察与历史核验

以下 GET 使用 `/api/v1` 前缀，沿用管理员身份、同源校验、每分钟 120 次共享 REST 限额和 `Cache-Control: no-store`。两条专用路径均需已确认的期权合约正整数 `con_id` 与 RFC 3339 半开窗口 `[start, end)`。`offset` 从 0 开始，`limit` 默认 20，范围 1～100，`next_offset: null` 表示到达末页。续页保留查询条件，`as_of` 或 `verified_at` 变化时从首页重新读取。

| 路径 | finance 响应语义 |
| --- | --- |
| `/options/flow/observations` | `OptionFlowObservationPage`，按接收时间读 OPRA L1 观察线索。`items` 保留待核验状态、线索证据、当时的券商线路预算和可空的局部覆盖。放量估值针对采样区间。 |
| `/options/flow/verification` | `OptionFlowVerificationPage`，按单一美东交易日期内的整秒成交窗口读已取得的 OPRA 历史核验。`trades` 分页。`counts` 与 `issues` 覆盖整份报告，区分未知、待核验和无法回补。保留来源页、原始条件及映射、方向推断、成交状态与权利金。`durable_through` 是可空的 F3 证据水位，`observation_coverage` 是可空的 OPRA 覆盖。 |
| `/options/flow` | 兼容操作 `optionsFlow`。传 `con_id`、`from`、`until`。`mode=observed`（默认）转发观察，`mode=verified` 转发核验，响应与专用路径相同。旧 `instrument_id` 参数仍可接收。只有券商 `con_id` 用于查找合约。合法旧请求缺少 `con_id` 时以原有错误结构返回 `503 finance_flow_query_upgrade_required`。 |

web 校验对应的 `ibkr/opra` 或 `ibkr/opra-history` 展示许可。嵌套观察覆盖需要 OPRA 展示许可，历史证据水位需要 OPRA 历史本机记录许可。成功响应保留 finance 原始 JSON，包含许可标签、明确的 `null`、未知值、十进制价量、金额和大整数字符串。缺少快照或核验窗口时保留上游 404。已取得的空页与带无法回补原因的报告都可返回 200。上游来源未接入时返回 `503 finance_unavailable`，其它错误沿用 W8 的映射。请求读取已取得的结果，历史核验由行情所有者管理。[部署与排查](../RUNBOOK.md#w9-期权流)

**兼容字段与供数范围**

`/market/subscriptions` 的 `finance_lines` 保留 `finance_contract_pending` 兼容字段，需查券商预算时使用 `/market/subscriptions/budget`。仅带旧参数的期权链和未支持的敞口情景仍按 W8 返回 `finance_contract_pending`。[W15 需求转发](#w15-订阅需求转发)和 [W16 期权流](#w16-期权流推送与续传)已在网关接入。需求被接纳或连接已建立，都不能证明上游已供数。按[行情组错误语义](#finance-路由组熔断)区分未接入、故障与缺少快照，另查产品许可和覆盖。F10d 的逐笔核验与水位通过上述 REST 查询。

## W16 期权流推送与续传

下列 GET 路径使用 `/api/v1` 前缀，均需 W1 管理员会话或 bearer，返回 `Cache-Control: no-store`。浏览器原生 WebSocket 与 EventSource 使用同源会话 Cookie，WS 要求显式同源 `Origin`。流建立、打开期间和每次重连均校验管理员身份。会话失效时关闭连接。web 只向受控的 finance 地址请求，管理员凭据保留在 web。

| 路径 | 参数与输出 |
| --- | --- |
| `/options/flow/ws` | 输入已确认的正整数 `con_id` 及可选不透明 `cursor`，游标上限 512 字节。返回 101 后接收 F16 1.0 JSON 文本帧，客户端仅用 WebSocket 控制帧维持或关闭连接。 |
| `/options/flow/sse` | 输入同样的查询参数，返回 `text/event-stream`。非空 `Last-Event-ID` 优先，其余使用可选查询游标。最多提供一个 `Last-Event-ID` 头，值上限 512 字节。每个 F16 事件的名称、ID 与 JSON 数据沿用上游格式。 |
| `/options/flow/snapshot` | 输入同一 `con_id` 及 RFC 3339 半开窗口 `[start, end)`。返回 `{cursor, snapshot}`。快照包含上游缓冲区内符合窗口的观察，`next_offset` 为 `null`。快照和游标由 finance 在同一发布位置取得。 |

新订阅从当前发布位置起步，`status` 为 `live` 时携带该位置的 ID。有效游标续传之后匹配同一合约的观察，再继续发送新数据。原样保存最后已应用的 ID，以该 ID 去重，并只接收当前连接的帧。发布序号是十进制字符串，可能因合约筛选不连续。接收时间可能与发布次序不同。web 核对观察和嵌套覆盖的 OPRA 展示许可，转发符合授权的原始 JSON，保留来源、许可标签、覆盖、精确十进制值和上游未知业务值。上游未装配发布器时发送 `status` 的 `disabled`。

finance 维护同实例的 100 条观察保留窗，由所有合约共用。过期、跨实例、跨合约及其他无法续传的游标收到 `reset_required`，消息给出恢复快照路径。收到重置时关闭流（包括 EventSource 自动重连），读取同一合约和所需窗口的快照，替换本地视图并用快照游标重连。读者掉队时，finance 也可返回重置。web 逐帧转发，每帧上限 256 KiB，等待完整上游帧最多 45 秒，WS 单帧下行写入最多 1 秒。断线后优先携带最后已应用游标续传，由 finance 判断是否需要快照。

WS 与 SSE 共享 16 条并发连接及每分钟 120 次建立请求的限额。快照使用既有行情 REST 的每分钟 120 次共享限额。无效请求返回 400，身份或同源校验失败返回 401 或 403，超额返回 429。快照缺少展示权限时返回 `403 market_display_denied`。快照收到 finance 的 `503 market_read_source_unavailable` 时，web 返回 `503 finance_unavailable`，并将该次调用视为 finance 可达。上游故障沿用 finance 错误映射和熔断策略。web 在发送前检查帧类型、版本、合约、游标、必填包装字段和展示许可。畸形帧或许可校验失败会关闭流。逐笔核验继续经 W9 REST 查询。[WS schema](../openapi/finance.option-flow-ws.schema.json) · [SSE schema](../openapi/finance.option-flow-sse.schema.json) · [合成回放样本](../openapi/finance.option-flow-stream-examples.json) · [运维配置](../RUNBOOK.md#w16-期权流推送)

## 集成配置

所有集成接口需要管理员权限，路径参数 ID 采用 UUID。

受管生产机按主机配置决定可用目录。设置生产目录、同站管理目录或游客看板目录后，即使状态文件缺失或过期，`licensed_options` 和 `ibkr_paper` 也不会出现在 catalog。创建这两类集成或对其重新配置、写入令牌、发起测试、启用、回滚时，合法身份和格式的请求返回 422。列表、详情和历史测试仍可读取，`rollback_versions` 为空。持有者可以停用活动版本、撤销旧凭据，操作继续校验修订并记录审计。详见[生产机账户与旧配置](../RUNBOOK.md#集成配置及凭据)。

| 方法与路径 | 请求及响应 |
| --- | --- |
| GET /api/v1/integrations/catalog | 200 返回 connector、产品、授权类型、允许字段、标的或配置槽、文件类型、测试方式与可用状态、费用类别、自动回补能力 |
| GET /api/v1/integrations | 200 返回配置列表，含 `revision`、`latest`、可空的 `active`、`last_test_id` 和可回滚的 `rollback_versions` |
| GET /api/v1/integrations/{id} | 200 返回单个配置及 ETag。重试前可用此接口读取最新版本和测试 ID |
| POST /api/v1/integrations | 提交 `{"connector":"binance_spot","settings":{"symbol":"BTCUSDT"}}`，201 建立草稿 |
| PATCH /api/v1/integrations/{id} | 提交 `{"action":"configure","settings":{"symbol":"ETHUSDT"}}` 新建草稿，或提交 `{"action":"disable"}` 停用集成。返回 200 |
| PUT /api/v1/integrations/{id}/credential | 仅对要求凭据的 catalog 条目提交 `{"api_token":"…"}`，200 返回新草稿及固定掩码、版本和轮换时间 |
| DELETE /api/v1/integrations/{id}/credential | 请求体为空。200 返回无凭据的草稿，并吊销此集成已有的凭据，停用依赖这些凭据的活动版本 |
| POST /api/v1/integrations/{id}/tests | 请求体为空且无查询参数。将草稿提为候选并记录连接测试，返回 202、测试记录及查询路径 `Location` |
| GET /api/v1/integrations/{id}/tests/{testId} | 200 返回此集成的测试、`config_version`、起止时间、状态和可空的类型化 `evidence` |
| GET /api/v1/integration-tests/{id} | W1 的兼容查询路径。响应与上行一致，路径参数为测试 UUID |
| POST /api/v1/integrations/{id}/activate | 提交 `{"test_id":"<uuid>"}`，凭当前候选的最近一次通过测试原子切换活动版本。返回 200 和新 ETag |
| POST /api/v1/integrations/{id}/rollback | 提交 `{"version":1}`，复制可回滚的配置到新的活动版本。返回 200 和新 ETag |

更新、吊销、发起测试、启用与回滚需要 `If-Match: "1"` 形式的当前配置 revision。缺失返回 428，格式错误返回 422，旧版本或状态冲突返回 409。HTTP 请求达到时限时返回 504 和 `error.code=request_timeout`。发起测试超时后先读取配置的 revision 和最新测试 ID，再查询该测试。启用或回滚超时后先核对 revision 和活动版本。创建超时先读取集成列表，其他修改超时先检查配置 revision。替换候选或再次开始测试时，原待定测试会被标记为 `superseded`。回滚时同样使待定测试失效，并保留历史版本与审计。已吊销凭据关联的版本无法回滚。

行情卡以 `symbol` 选择 catalog 中的固定标的，覆盖 Binance Spot、Binance USDⓈ-M 和 Hyperliquid Perp。仅未受管开发环境保留旧 IBKR Paper 抽样和授权期权占位的兼容行为。策略文件、研究文件、SMTP 和 Google Drive 使用 `{"profile":"primary"}` 或 `{"profile":"secondary"}` 选择部署端配置槽。两个 Binance 探测默认关闭。`configure` 只允许 `action` 和 `settings`，`disable` 只允许 `action`。多余字段返回 422。

`test_available` 根据数据库就绪和配置前置条件计算。各槽位、行情生产者和 SMTP notifier 的实际可用性以测试证据为准。

凭据 token 必须为 16 至 4096 个 ASCII 字符。首字符是英文字母或数字，其余字符可另外使用 `-`、`.`、`_`、`~`、`+`，末尾可有最多两个 `=`。服务器路径、任意测试目标、`.env` 内容和 PEM 内容均不接受。密文存储未配置或存储失败时，凭据录入的 PUT 返回 503。凭据吊销的 DELETE 只需数据库可用并通过鉴权和请求校验。响应、日志和错误不含凭据原文，请求正文不写入日志。

测试状态包括 `pending`、`passed`、`failed`、`unavailable` 和 `superseded`。测试与版本绑定，完成后保留活动版本，且只有最新的通过测试允许启用。`evidence.kind` 为 `market`、`local`、`smtp` 或 `adapter`。`details` 提供固定结果码、观测时间及对应的结构化验证摘要。行情证据区分休市、延迟、权限不足和行满。SMTP 候选在 outbox 排队，通过表示中继已接收。启用版本和回滚继承相应测试的加密 SMTP 配置引用，响应仍只提供有限结果码。未绑定快照的旧 SMTP 历史版本不可直接启用或回滚。Drive 候选返回本机加密往返结果。[行情生产者契约](market-probes.md) · [运行手册](../RUNBOOK.md#集成配置及凭据)

## 生产机状态

管理员使用 `GET /api/v1/system/production` 查看生产机的只读快照。接口不接受查询参数。凭据、目录、日志、券商标识及单笔交易内容均不返回。外部账户尚未配置时，管理页和就绪探测仍然独立可用。

- `state` 为 `unmanaged` 表示未接管生产服务，`unconfigured` 表示还没有快照，`invalid` 表示路径、权限、时间或内容校验失败。以上状态不返回明细。
- `current` 表示在 120 秒内更新过，`stale` 保留上次的 `observed_at` 和 `detail` 供排查。状态过期时不能把上次的 running 当作在线。
- `detail.services` 逐项给出网关、终端、Drive、名录、雷达、IBKR、Theta、期权、宏观、归档和研究服务的运行状态。`detail.symbols` 为名录数量，`detail.storage` 给出缓存预算、用量和所在卷的可用与总容量，单位 MiB。
- `detail.coverage` 以产品（公开规范值 `ibkr`、`theta`、`flow`、`macro`，兼容读取本地快照中的 `ib`、`options`、`tape`、`events` 别名并归一去重）汇总首尾日期、完成、待处理、缺口、受限和已归档数量。各产品的工作单元可能不同，不能相加推算全市场覆盖率。缺少产品记录表示尚无可读统计。每个产品和组件只能出现一次。
- 在兼容既有 v1 `status.json`（缺省时不序列化扩展键）并保持 `deny_unknown_fields` 拒绝任意未知字段的前提下，`detail.coverage` 每项可选携带已校验水位与积压摘要：`latest_data_at`（最新观测数据时刻）、`verified_archive_at`（已核验 `history-drive` 双副本归档水位）、`research_snapshot_at`（已核验 Drive 研究快照发布水位）、`next_retry_at`（下次调度重试时刻）、`backlog_by_cause`（最多 32 项受控小写原因 slug 至 `< 2^53` 精确整数计数的映射）及 `sample_gap_symbols`（最多 32 个互不重复的大写标的或期权根代号，严格拒绝文件系统路径、`..`、IBKR `DU`/`U` 账户号与凭据样式字符串）。
- `detail.research_dispatcher` 为可选的研究调度与孤儿回收摘要，含 `status`（复用服务状态闭集）、`active_colab_sessions`、`max_colab_sessions`（校验 `active <= max <= 1024`）、可选 `last_orphan_reap_at`、`reaped_orphans`（`< 2^53`）与 `online_research_nodes`（`<= 1024`）。任一字段越界、时间异常或含未声明键均按 `invalid` 拒绝且不返回明细。

生产模式下，九个雷达读接口使用同一专用本机套接字（`radar.sock`）及独立熔断器。套接字断开时显示不可用，不回退到回放行情。原有的只读账户组合、成交与 Paper 委托核验（`accounts/activity`）、回测和就绪探测继续使用原回环 Finance 连接。接线说明见[部署配置](../config/README.md)。

Web 仅部署在生产机或独立网关环境。24 小时离线研究节点（`install.sh research`）不运行 Web。网关不直连研究机，不代理本机配置台（`:8091`），不持有研究节点密钥、研究同步凭据、原始私有交易数据或实盘交易凭据。

网关不接受直接下单或撤单。管理员可按[子账户控制规则](#多账户虚拟子账户父子双层风控与三级停发新单围栏)调整执行模式和停发新单。围栏不会自动撤销在途单或平仓。[回测取消](#作业治理与决策信号)只作用于回测作业，不能用于停止[只读研究计划](#研究计划)。

上游 IBKR 默认 `IB_ACCOUNT_MODE=paper`；受管行情与账户采集 Gateway（`4001` / `4002`）的 `live` 模式仅用于单账户（`IB_ALLOWED_ACCOUNT`）只读访问，并由 `fertile` 校验 `ReadOnlyApi=yes`；`finance-execute` 仅支持本地模拟和隔离 Paper（拒绝 Live 写入）；独立实盘委托通道 `finance-execute-live`（`127.0.0.1:4004`）默认关闭且禁止开机自启，须由主机管理员经本机私有管道显式授予短期临时授权（最长 8 小时），不自动启用、不复用采集连接，也不经 Finance HTTP API 或 Web 暴露（见 [Finance 目标仓位执行](https://github.com/viramoon/finance/blob/main/docs/target-execution.md#独立-live-执行)）。

## 备份与采集质量

`GET /api/v1/backup/status` 和 `GET /api/v1/quality/gaps` 需要管理员权限，返回 `Cache-Control: no-store`。两个查询从部署提供的本机文件读取，独立于系统状态和就绪探测。

- 备份响应包含 `state`、`observed_at`、`last_recoverable_point`、`last_recoverable_at`、`last_full_at`、`last_hourly_at`、`age_seconds`、`alert`、`degraded` 及 `last_isolated_restore`。未配置时状态为 `disabled`。缺失或不合格的文件显示 `unavailable`。有效状态的 `observed_at` 取自 T2b 文件发布时间，`last_recoverable_at` 取自已验证恢复点的数据截点。降级观测可以保留原截点。备份已启用时，水位缺失、时钟倒置、点龄超过 3600 秒或生产者降级均使 `alert` 为真。隔离恢复凭据包括同一远端实际恢复的 `point`、`recoverable_at` 和 `restored_at`，可为空。
- 有效观测还返回新增的 `coverage` 和 `disaster_recovery`，原有字段与语义不变；未配置或文件不可用时两者均为 `null`。`coverage.status` 为 `observed`（当前实例的全量点可用）、`legacy`（旧格式文件，或缺少小时链父节点）或 `missing`（新格式但没有可用的全量点）。仅 `observed` 时填写 `current_recoverable_point`、`current_recoverable_at`、`current_full_at`、`current_hourly_at`、`age_seconds` 和 `hourly_chain_length`（小时点及其严格递增的父节点数，无小时点为 0）。`disaster_recovery` 摘要异地副本已验证的 `point`、`recoverable_at`、`verified_at`、`age_seconds` 和 `chain_records`。只有当副本范围与生产者配置一致、实例与当前覆盖一致、`point ≤ verified_at ≤ 当前时间`，且发布记录含该点的摘要键时才返回，否则为 `null`。两个摘要在点龄超过 3600 秒、时钟倒置或生产者降级时令各自的 `alert` 为真。网关只做与生产者一致的结构校验，不读取日志文件，因此 `observed` 表示观测而非独立验证。响应不返回远端、实例、副本、配置或范围标识，也不返回路径。状态文件上限为 256 KiB，隔离恢复凭据仍为 16 KiB。
- 缺口响应包含 `state`、`as_of`、`coverage`、`items` 和 `next_offset`。`unavailable` 表示暂无有效观测，`available` 可返回空结果。支持 `source`、`product`、`from`、`to` 筛选，与记录的 UTC 半开区间相交即匹配。列表按起始时间倒序，同一时刻开始的缺口按快照中的流顺序和流内报告顺序排列。`limit` 范围 1–100，默认 20，`offset` 默认为 0。翻页比较 `as_of`，快照变化后从首屏重新读取。每段含源、产品、标的、频道、原因、恢复类别和可选计数。恢复类别为 `tick_backfilled`、`bar_backfilled`、`book_restored_from_snapshot`、`history_unrecoverable`，`null` 表示待恢复。覆盖项包含许可和可选的源最新、本机持久、投影和远端已验证水位。WAL 位置、纳秒时间和计数使用精确十进制字符串。

在 web OpenAPI 中，`QualityCoverage.watermarks` 为 `null` 或 `QualityWatermarks`，后者直接包含 `local_durable`、`projected`、`remote_verified` 和 `source_latest`。非空 `source_latest` 使用 `QualitySourceObservation`。行情端点 `GET /api/v1/market/watermarks` 使用 finance 的 `MarketWatermarks` 包装和 `SourceObservation`。缺口接口的响应字段与运行时行为保持原状。

质量文件上限 1 MiB。查询参数通过校验后，web 会检查整份快照，再按匹配报告的位置选出当前页并构造展示字段。`coverage` 包含所有符合来源和产品筛选的流，即使该页没有对应报告。`web publish-quality INPUTS` 对获准且可持久化的产品读取 finance F3 `finance-market-wal quality` 与 `watermarks`，校验后原子发布。根字段为 `version`（`1`）、`observed_at`（RFC 3339 UTC 时间）及 `streams`（最多 64 项）。每项含 F1 `source`、`product`、`license`、可空的 F3 `watermarks` 对象及 F3 `reports` 数组。web 将 F3 闭区间的 `to_ts` 增加一纳秒后导出半开区间。生产者未提供远端水位时 `remote_verified` 为空。有效快照发布前接口返回 `unavailable`。[发布配置](quality-publishing.md) · [运行手册](../RUNBOOK.md#备份与采集缺口)

## 告警规则与邮件通知

这些接口要求管理员 `notifications` 产品权限，返回 `Cache-Control: no-store`。管理员的同源 Cookie 写请求需要匹配的 Origin 和 `X-CSRF-Token`。支持脚本携带管理 Bearer。写请求共享管理员限流。

| 方法与路径 | 请求及响应 |
| --- | --- |
| `GET /api/v1/notification-rules` | 200，按 UUID 升序返回 `items`、`next_cursor`。接受 `limit`（默认 20，范围 1–100）与上一页的 UUID `cursor` |
| `GET /api/v1/notification-rules/{id}` | 200，返回规则和当前 `ETag`。未知 UUID 返回 404 |
| `PUT /api/v1/notification-rules/{id}` | 客户端分配 UUID，带 `If-Match: "0"` 创建返回 201。带当前引号包住的 revision 更新返回 200，成功时返回新 `ETag`。缺少前置条件返回 428，revision 冲突返回 409 |
| `GET /api/v1/alerts` | 200，按序号降序返回 `items`、`next_cursor`。接受 `limit`（默认 20，范围 1–100）、十进制字符串 `cursor`、`unacknowledged=true`。后者只返回待确认的有效告警 |
| `GET /api/v1/alerts/{id}` | 200，按 UUID 读取告警及投递审计。找不到告警返回 404 |
| `POST /api/v1/alerts/{id}/ack` | 空请求，200 返回含 `acknowledged_at` 的告警，重复请求沿用第一次确认时间 |
| `POST /api/v1/notification-channels/email/tests` | 空请求，`Idempotency-Key` 为客户端分配的 UUID。202 返回测试记录及 `Location`，同一个键始终引用同一次测试 |
| `GET /api/v1/notification-channels/email/tests/{testId}` | 200，读取以原 `Idempotency-Key` 为 ID 的测试记录，包括状态与投递尝试。找不到测试返回 404 |

规则字段包括 `condition`、`severity`（`informational`、`important` 或 `urgent`）、`enabled`、`email_enabled`、可空的 `cooldown_seconds` 和 `reminder_seconds`，以及 `min_occurrences`（默认 1，范围 1–100）。`backtest_completed`、`price_breakout`、`price_breakdown` 和 `option_premium_spike` 只接受 1，其他值返回 422 `invalid_request` 并说明单次触发限制。规则匹配类型化条件，`smtp_unavailable` 由 notifier 自行记录。当前私有事件入口是 Rust `record_signal`，由 web 生产者传入规则 UUID、类型化条件、阶段、观察时间、窗口起点和不透明主题 UUID。重复窗口在告警 `duplicate_count` 中可追踪，过时观察记为 `ignored`，尚未达到触发阈值的观察记为 `observed`。处于有效事故且已有邮件的紧急规则可在收到后续观察时按提醒间隔再通知。恢复记录独立于确认操作。

告警列表、详情和确认响应的 `incident_active` 表示该事件是否属于当前仍在持续的事故。Web 按规则、条件、主题和本轮起点判断，SMTP 故障按当前故障起点判断。触发及提醒在本轮有效时为 `true`，恢复记录和已关闭事故的触发记录为 `false`。同一主题再次触发不会重新激活前一轮的记录。`observed`、`ignored` 或缺少可核验的事故状态时为 `null`。确认只更新 `acknowledged_at`，`unacknowledged` 筛选不代表事故仍在持续。

告警投递包含 `pending`、`sending`、`accepted`、`failed`、`summarized` 或 `suppressed` 状态。告警列表、详情和确认响应中的 `deliveries` 使用同一审计结构。

| 投递字段 | 含义 |
| --- | --- |
| `attempts`、`deferrals` | 此投递自身的 SMTP 尝试和静默、冷却或限流延迟记录 |
| `summary_id`、`summary_status` | 所属汇总的投递 UUID 和状态。无所属汇总时均为 `null` |
| `summary_alert_id` | 所属汇总的主告警 UUID，可用于 `GET /api/v1/alerts/{id}`。无所属汇总时为 `null` |
| `summary_attempts`、`summary_deferrals` | 所属汇总自身的尝试和延迟记录。无所属汇总或无对应记录时返回空数组 |
| `replaces_id` | 被此替代投递取代的投递 UUID，可在同一告警的 `deliveries` 中查找。原始投递的此字段为 `null` |
| `suppression_reason` | 此投递因规则变更或事故恢复被抑制时记录的原因 |

等待重试的汇总若有主任务或成员被抑制，notifier 会停止原汇总的后续发送，并为仍符合规则的告警重新排队。可在原成员投递的 `summary_attempts` 中查看汇总的超时或拒绝记录，并在替代投递的 `attempts` 中查看其自身尝试。已领取的尝试按实际 SMTP 结果结算，`accepted` 表示中继已接收。SMTP 配置由部署提供，测试请求无正文或查询参数，测试邮件发往配置中的本人邮箱。

`FERTILE_ENABLE_WEB_NOTIFIER=0` 时 fertile 守护器不会启动邮件进程。直接启动时，显式关闭或所需 SMTP 配置不可用会使进程空转，收到 SIGTERM 或 SIGINT 后以状态码 0 退出。W3 默认投递需要主槽。已有绑定快照的活动 W4 版本时，普通邮件和独立渠道测试继续使用该快照，槽位更新后重启也沿用同一绑定。活动快照的目录、密钥或文件不可用时，队列与投递记录保留原状。web 仍保存告警和排队，通知进程可只读查询当前活动版本以判断是否空转。`notifications.state` 反映数据库投递历史，进程启动空转以日志为准。[安全启动条件](../RUNBOOK.md#告警与邮件进程)

普通投递可用且启动时仅有待重试候选的绑定文件不可读时，该集成测试维持 `pending`，其他邮件照常领取。恢复原快照并重启后，该测试沿用原绑定。未设置快照目录时，已超时的候选发送按既有规则记录 `interrupted`，随后可领取 W3 任务。普通任务的领取和 SMTP 启用状态在同一条数据库查询中判定，管理接口的停用事务先提交时，普通任务继续排队。

运行中领取后无法读取 W4 候选绑定的快照时，集成测试查询继续返回 `pending`，结算证据在测试终结时写入。outbox 尝试审计记录 `configuration_error`，notifier 日志提供固定的快照不可用原因。恢复原文件后，进程按退避和额度自动重试同一绑定。候选重试独立于普通投递健康状态。[快照恢复流程](../RUNBOOK.md#告警与邮件进程)

管理写入返回 504 时，按 `id` 读取规则 revision 或告警确认状态，或用原 `Idempotency-Key` 作为 `testId` 查询测试。查明结果后才使用原请求重试。`GET /api/v1/system/status` 的 `notifications` 包含 `state`（`idle`、`healthy`、`degraded`、`unavailable`）、失败起始时间和最近尝试、接受时间及结果。HTTP 请求读取最近一次后台数据库轮询的快照。启动时或后台无法读取投递状态时，`state` 为 `unavailable`。SMTP 投递状态独立于 HTTP 就绪探测。

### 主动静默

以下两个资源都支持 GET、PUT、DELETE。每次请求使用对应规则或告警的非零 UUID。

| 路径 | 作用范围 |
| --- | --- |
| `/api/v1/notification-rules/{id}/silence` | 此规则的全部待投递通知，包括现有队列和静默期间新产生的告警、提醒及恢复通知 |
| `/api/v1/alerts/{id}/silence` | 此告警 UUID 所关联的投递。其他告警 UUID 各自使用其所属规则和实例的静默状态 |

GET 返回 200，含 `active` 和 `silence`。`silence` 为此目标最近的一条记录，覆盖有效、已解除和已到期状态。没有记录时为 `null`。记录含 `reason`、`started_by`、`started_at`、`until`，以及可空的 `ended_by`、`ended_at` 和 `end_action`。手动结束动作为 `released` 或 `replaced`，自然到期以 `until` 判断。

规则和告警的列表、详情、规则保存及告警确认响应均包含 `silenced_until`。该字段只表示此目标自身生效中的静默截止时间，未设置、已解除或已到期时为 `null`。规则和实例任一静默生效即暂停该告警投递。列表按页返回这些信息，无需逐项查询。旧版 Web 可能省略该字段，此时可用对应的静默 GET 查询。查看原因、操作者及结束动作时仍使用静默 GET。

PUT 提交含 `until` 与 `reason` 的 JSON。截止时间使用带时区的 RFC 3339，按 PostgreSQL 微秒精度保存，须晚于数据库当前时间。原因去除首尾空白后须为 1–256 个 Unicode 字符，使用单行简短运维说明。PUT 创建或替换此目标的静默，重复提交相同的有效截止时间和原因沿用原记录。DELETE 请求体为空，仅解除此目标当前有效的静默。再次解除已解除或已到期的资源会返回原记录。PUT 和 DELETE 均返回变更后的 200 状态，并在同一事务保留原原因、截止时间和执行操作的管理员身份 `admin`。静默操作独立于规则配置 revision。

服务端保存去除首尾空白后的原因，OpenAPI 在字段描述中说明计数规则。客户端若预校验长度，应先按相同规则去除首尾空白。例如一个普通空格加 256 个字母可提交，响应中的原因保留这 256 个字母。

全部静默请求使用管理员鉴权并返回 `Cache-Control: no-store`。Cookie 写请求需匹配的 Origin 和 CSRF token。未知目标返回 404，格式错误、非法期限或 PUT/DELETE 带查询参数返回 422，权限失败返回 401 或 403，超额返回 429。写入遇到 504 时先 GET 同一资源并核对截止时间、原因及结束动作，再决定是否重试。

静默期间照常保存信号、去重结果和 outbox，适用的邮件保持待发送。静默在截止瞬间失效，到期由投递资格实时判断。手动静默覆盖紧急业务邮件，`WEB_NOTIFIER_URGENT_BYPASS_QUIET` 只针对定时静默。独立邮件测试和 SMTP 候选测试继续使用其既有策略。已经领取的尝试按实际结果结算，后续重试重新检查静默。静默结束后可将尚未尝试的积压告警汇总，并继续执行正常的投递策略。

## 外部依赖连接检查

`GET /api/v1/system/dependencies` 限管理员，响应使用 `Cache-Control: no-store`。不接受查询参数。按固定顺序返回 `market_api`、`broker_api`、`google_drive`、`ibkr`、`thetadata`。部署地址只来自[服务端配置](../config/README.md#管理员连接检查)，响应不含地址、原始错误、响应正文和凭据。

`checked_at` 标记这轮检查完成的 UTC 时间。`checks` 中每项含 `dependency`、`method`、`state`、`latency_ms` 和 `http_status`。HTTP 计时到收到响应头，包括新连接所需的解析和握手。TCP 计时到连接建立，随后关闭且不发送业务数据。成功低于 500 毫秒为 `reachable`，达到 500 毫秒为 `slow`。非 2xx 为 `http_error`，保留状态码与耗时。未配置、连接失败、超时分别为 `unconfigured`、`unreachable`、`timeout`，延迟为空。

每次管理员读取时并行检查，10 秒内复用同一轮结果。单项时限为 2 秒和 web 请求时限一半中的较小者。不重试、不跟随重定向、不转发用户凭据。单项故障不阻塞其它结果，也不改变进程就绪或交易状态。网络可达性与行情新鲜度、交易登录、产品权限及 Drive 备份水位分别核对。

### 受管生产机配置页

生产机启动器核验标记后下发 `WEB_HOST_SETUP_DIR`。此目录仅连接主机管理服务，原雷达的 `WEB_PRODUCTION_DIR` 无法单独启用配置权限。两者同时存在时路径须一致。启用规范 HTTPS `WEB_PUBLIC_ORIGIN` 后，生产摘要的成功响应带有 `X-Fertile-Production-Console: v1` 能力标记，持有者从「接口设置」进入同站 `/manage/production/`。该页面和固定的样式、脚本来自当前发布的 `fertile/deploy/setup`。只接受有效的同站管理会话，不接受裸 Bearer，不使用公开的 8091 代理。页面专用的 `POST /manage/production/action` 要求 Origin、会话 Cookie、CSRF 和 JSON，正文包含 `action`、`args`、`revision` 与敏感变更的 `confirmation`。Web 只接受列明的操作（覆盖通道持久授权启停 `enable-channel-authorization` / `disable-channel-authorization`、Drive 导出/发现/共同根目录确认/迁移预演与接管 `drive-export` / `drive-discover` / `drive-confirm-root` / `migration-probe` / `takeover-verify` / `drive-migration-preflight` / `drive-migration-status` / `plain-config-save`、age 备份与恢复 `age-bind` / `age-rotate` / `age-unlock-preview` / `age-unlock-apply` / `age-retry-sync`、标的清单与外部数据源及历史明文迁移 `catalog-restore` / `catalog-sync` / `external-source-toggle` / `migrate-history-plaintext` / `source-switch-preview` 及既有采集与研究操作），服务端生成本次会话的绑定摘要；敏感写操作须携带非空 `confirmation`（通道授权开启类操作在 `args.key` 内携带二次确认密钥），非敏感操作禁止携带多余 `confirmation`，Web 仅在内存校验并转发，不落盘、不打印敏感请求体。除被动只读轮询 `status` / `research-status` / `drive-migration-preflight` / `drive-migration-status`（或带 `X-Fertile-Background-Poll` 的请求）外，主动操作会同步滑动续期同站管理会话，主机密钥轮换返回鉴权失效时立即撤销会话并清除 Cookie。主机再次检查绑定、版本及敏感动作的管理密钥，处理凭据、存储、备份恢复与启停。页面及所有操作结果（含成功与错误响应）均强制 `Cache-Control: no-store`。

Web 与主机服务同一运行用户。目录须为 0700，`holder.sock` 须为 0600。主机停用、旧版未接入或权限不符时拒绝操作。出现超时先回读状态及配置版本，禁止自动重交写入。登录本身不授予实盘权限。配套主机安装和本机维护见 [Fertile 操作手册](https://github.com/viramoon/fertile/blob/main/ops/host-setup.md)。

「采集与存储」使用固定动作集合。`market-intent` 支持预览、确认应用、回退与停用，携带目标代的摘要。`market-permission` 仅允许主机校验导入或撤销名录许可、名录专盘和归档许可。`catalog-restore`、`catalog-sync`、`external-source-toggle`、`migrate-history-plaintext` 与 `source-switch-preview` 负责统一名录恢复/同步、外部来源控制与历史明文迁移触发。所有敏感写操作沿用同站二次确认约束，主机再次验证身份、配置修订与用途。不能提交任意路径、远端命令或修改委托许可。详情与错误处理见[持有者清单指南](https://github.com/viramoon/fertile/blob/main/ops/market-contracts.md)。

### 受管生产机的通道许可核对

在启动器校验生产标记并启用同站管理后，持有者可从 `/manage/production/#channels` 分别接入 Paper 和 Live。`ibkr-channel` 保存所选通道的凭据，主机只读核验后自动建账。通过同一操作单独选择行情通道，不改变交易许可。通道持久交易授权通过 `enable-channel-authorization` 与 `disable-channel-authorization` 直达主机服务并回读最新状态，后者仅需持有者同站会话与 CSRF 即可立即关闭授权并阻止新增委托。旧单账户录入、计划导入、启动、检查与授权操作（`ibkr`、`select`、`start`、`probe`、`orders`）不再从 Web 转发。已有计划仍可停止、停单和对账。

执行许可按通道独立授权。Web 仅在持有者会话下向主机读取本次选定的通道和实体账户。目标不符、模拟状态、已撤销、过期或未得到主机回执都会拒绝开启。降级及停止新单仍保持可用。

受管模式拒绝浏览器提供的 `live_grant` 签发载荷。Live 在确认中回传本机许可引用 `live_grant_ref`（`grant-live-` 后接 32 位小写十六进制），要求主机报告中只有一个对应的实体，`expires_ns` 可留空，若传入必须精确一致。网关使用主机的整数纳秒期限与 Finance 已登记的有效许可再次核对，保留计划版本、资金、父子风控和审计检查。刷新状态后才能确认生效。回执未知时先查询原目标，用原幂等键对账，不能换账户重发。其他部署的原有接口契约保持不变。
