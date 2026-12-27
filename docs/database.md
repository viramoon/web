# PostgreSQL 与迁移

web 拥有 `app`（业务）和 `blog`（博客）两个 PostgreSQL schema。初始化迁移建立 `app.schema_info` 及一条服务版本记录。sqlx 把已经执行的迁移、校验值和执行结果记录在 `_sqlx_migrations`。新增迁移采用 UTC 时间戳命名，已经应用的文件保持原样。

从仓库根运行 `web migrate`，以 `DATABASE_URL` 指定目标库。部署时由运行环境注入连接串并限制配置文件权限。运行角色需读取 `app.schema_info`，并具有集成、通知及自选表所需的 SELECT、INSERT、UPDATE 权限及审计序列的使用权限。迁移角色另需建 schema、表、索引及约束的权限。使用独立迁移角色时先 `web migrate`，再设置 `WEB_AUTO_MIGRATE=false`。自动迁移默认启用。

服务启动时先监听 HTTP。后台从连接池获取连接，检查 `app.schema_info` 的 web 版本、`blog` schema、`blog.posts`、`app.integration_configs`、`app.notification_health`、`app.market_watchlists`、`app.notification_silences`，以及 `app.notification_outbox` 的 `replaces_id`、`integration_test_id` 和 `smtp_snapshot_id` 列。缺少迁移、标记不匹配或连接中断时 live 仍为 200，ready 为 503。探测失败从 250ms 退避至最多 4s，恢复后每秒检查一次。`acquire_timeout_ms` 限制池内等待时间，`connect_timeout_ms` 限制获取可用连接（包括新建和重连）与执行探测语句各自的时间。`/api/v1/system/status` 的 `database.ok` 和 `latency_ms` 为最近一次探测结果，失败时延迟为空。数据库连接串不写入 HTTP 响应。

数据库后台探测只发布连接和 schema 就绪状态。独立的通知健康任务据此跟进，读取上限为两秒。首次就绪或重连后，`/healthz/ready` 和 `/api/v1/system/status` 使用本轮首次通知读取结束后的快照。读取失败时通知状态为 `unavailable`，数据库仍按连接和迁移探测判定。数据库失去就绪状态时，HTTP 响应立即丢弃上一个就绪周期的通知缓存。两条 HTTP 路径都读取缓存，无需等待数据库连接或查询。[数据库探测](../src/database.rs) · [通知健康任务](../src/notifications/worker.rs)

## 事务与连接回收

连接池最多保留 5 个连接。客户端停止等待后，PostgreSQL 后端仍有可能继续执行语句或持有锁。web 和 notifier 在每个新会话上设置以下数据库端上限。角色、数据库或连接启动参数已有更短的非零时限时沿用该值。修改角色或数据库默认值后需重新建立会话。

| PostgreSQL 设置 | 日常请求与后台任务 | 迁移 |
| --- | --- | --- |
| `lock_timeout`，每次获取锁 | 2 秒 | 10 秒 |
| `statement_timeout`，每条语句 | 5 秒 | 30 分钟 |
| `idle_in_transaction_session_timeout`，事务内空闲 | 30 秒 | 30 秒 |
| `idle_session_timeout`，事务外空闲 | 2 分钟 | 2 分钟 |

告警、集成和日历任务领取使用 `Database::transaction_connection`。只有收到 PostgreSQL 的 `BEGIN` 确认后才允许会话复用。在此之前取消或失败会关闭连接。事务中途退出时 SQLx 排队回滚。`connect_timeout_ms` 覆盖归还连接的全过程，包括排空未读结果、回滚响应和 SQLx 最后一次存活检查。仍处于事务中、检查失败或归还超时的连接会被移出池。只读查询取消后也走同一回收流程。

迁移和通知领取持有会话级锁，使用独占连接，用毕关闭。迁移先用 `RESET` 恢复启动时的锁等待与语句时限，再应用迁移上限，获取连接后的整个迁移流程最多等待 1 小时。自选列表的单语句版本写入也使用独占连接。notifier 发送邮件期间保留会话锁，配置更短的空闲时限时需为发送和结算留足时间。

业务告警读取规则、写入单条规则的观察、自选需求同步读取、后台集成测试结算、日历任务领取和结果写入，每个数据库阶段各限 5 秒，包含获取连接。外部探测和日历拉取另计。通知领取与结算各限 5 秒，通知健康读取限 2 秒。这样即使连接失去响应，任务也能结束本次等待。告警与集成接口收到数据库超时错误时返回 503 和 `database_unavailable`。HTTP 请求自身先超时则按原有请求时限处理。连接回收不改变业务幂等键和重试规则。提交结果未知时先查状态，不能按连接关闭推断写入失败。

非 SMTP 集成测试的创建与探测结果分两次提交。若探测期间停服或结算时等锁超时，测试可能仍为 `pending`。先读取集成当前的 revision 和最新测试 ID，确认候选版本及测试状态再决定是否重试。新测试或新候选将旧的待处理测试标记为 `superseded`。SMTP 测试则由持久化发件箱继续投递。

## 博客文章

迁移 `20261210001000` 新建空表 `blog.posts`，以 slug 为主键。标题、摘要及作者的长度上限分别为 200、600 及 120 字符，纯文本正文最多 256 KiB。四个文本字段均须有非空白字符。草稿的 `published_at` 为空，`published` 记录需要有限的 `timestamptz` 时间。公开查询用数据库时钟检查发布时间，并使用已发布记录的时间和 slug 索引翻页。

独立 web 运行角色需要对 `blog` schema 的 `USAGE` 及对 `blog.posts` 的 `SELECT`。文章维护由已有获准的数据库角色负责。迁移执行前按现有流程备份，恢复时保留博客 schema 和文章。操作流程见[运行手册](../RUNBOOK.md#维护博客文章)。

## 集成配置与审计

| 表 | 内容 |
| --- | --- |
| `app.integration_configs` | Connector ID、修改 revision 和最新配置版本 |
| `app.integration_versions` | 标的配置、状态和同一集成的可选凭据引用。部分唯一索引保证每个集成最多一个活动版本 |
| `app.integration_credentials` | 密文文件 UUID、固定掩码、格式、版本、轮换和吊销时间 |
| `app.integration_tests` | 候选版本、开始和结束时间、有限状态及可空类型化证据。每个集成最多一个待定测试 |
| `app.integration_audit` | 管理员、版本、操作、测试引用和时间。各状态变更与审计同事务提交 |

每个修改事务锁住集成行并校验 revision。候选测试启动、状态结算也更新 revision。启动新测试、修改、吊销或停用可以使旧测试失效，迟到结果无法覆盖。数据库中保存配置和凭据元数据，凭据密文与 PostgreSQL 分开持久化。

W4 迁移 `20261127020000` 追加测试证据、激活时间和回滚来源。曾启用且凭据仍有效的历史版本可以复制到新版本并原子启用。迁移根据 W1 成功审计回填激活时间。SMTP 限一个集成配置，候选测试与 outbox 通过外键关联并同事务创建。notifier 在终态事务中写入投递结果及测试证据，测试失败不改变活动槽的投递健康。

迁移 `20261127030000` 增加 SMTP 快照 UUID。`app.notification_outbox.smtp_snapshot_id` 仅可写入带 `integration_test_id` 的集成候选测试行。notifier 在首次发送候选测试前保存并绑定快照，后续测试重试沿用该引用。通过的测试把同一引用交给活动配置，回滚复制被选历史版本的引用。数据库仅保存快照 UUID，加密内容和密钥由 notifier 的本机目录持久化。已有未绑定的 SMTP 历史需重新测试后启用。

普通投递及独立通知渠道测试在每次领取时读取当时活动版本的快照引用。启用或回滚后，同一投递的下一次重试可能使用新的活动中继与收件地址。初次启用 W4 SMTP 前，未停用的邮件渠道沿用 W3 主槽。[备份与轮换说明](../RUNBOOK.md#告警与邮件进程)

单独配置 notifier 数据库角色时，授予集成配置、版本、测试和审计的读取权，配置及测试的更新权，以及审计的插入权和序列使用权。

## 通知规则、事务 outbox 和审计

W3 迁移 `20261127000000` 在 `app` 下追加以下表。后续迁移 `20261127010000` 在 outbox 中追加可空的 `replaces_id` 唯一引用。web API 与独立 notifier 共用此库。运维备份需保留这些表，以便恢复告警历史、幂等证据和投递队列。

| 表 | 内容 |
| --- | --- |
| `app.notification_rules` | revision、类型化条件、级别、邮件开关和冷却/提醒配置 |
| `app.notification_incidents` | 按规则、条件和不透明主题 UUID 保存最新观察、命中计数与事故状态 |
| `app.alert_events` | 观察、触发和恢复记录、确认时间、重复次数。规则、条件、主题、窗口起点和阶段组成去重键 |
| `app.notification_outbox` | 出队状态、计划时间、稳定投递 UUID、优先级、汇总关联、替代投递引用和测试幂等键 |
| `app.notification_attempts` | 每次尝试的开始、完成时间及有限结果。`interrupted` 表示结算丢失后的投递结果未知 |
| `app.notification_deferrals` | 静默、冷却和额度延迟，保留每次决定的时间及下一次可尝试时间 |
| `app.notification_health` | 邮件渠道状态、故障区间、尝试与接受时间，用于系统状态和恢复汇总 |

业务事件、事故转移与对应 outbox 同事务写入。同业务键重放累加重复计数，保留原事件 ID。过时观察仍被记录，事故状态按时间向前更新。停用规则或修改条件会抑制待发送任务。事故恢复会抑制旧提醒，已开始的 SMTP 尝试仍记录实际结果。发送事务先占用滚动额度并写尝试记录，再调用 SMTP。进程退出后由下一发送者按超时窗口处理悬挂记录。数据库仅保存投递元数据，邮件原文、收发地址、凭据和行情正文留在各自的来源边界。

迁移 `20261213000000` 为 outbox 中 `status = 'suppressed'` 的记录增加局部索引。空闲轮询从这些记录出发，依次检查原主任务和成员的替代资格，无需遍历所有成功记录。索引构建期间会阻塞此表的写入，升级前排空并暂停投递及写入，备份数据库并留出索引构建时间和空间。使用新版 `web migrate` 并核对 `app.notification_outbox_suppressed` 后再恢复服务。回退遵循[独立库恢复流程](../RUNBOOK.md#含新增迁移的发布回退)。

[每日静默查询](../src/notifications/worker/quiet.sql)按领取时钟和 PostgreSQL 当地日历算出当前静默的结束时刻。常规日期直接比较当地时钟。前后 48 小时的偏移出现变化时，用当地边界相邻日期的偏移对照实际时刻，重复时段取最早的开始和最晚的结束。只有找不到对应时刻的边界才按秒二分定位前跳结束点。具体窗口语义见[运行手册](../RUNBOOK.md#告警与邮件进程)。

[领取查询](../src/notifications/worker/reserve.sql)使用同一条语句的快照将时段静默、冷却和滚动额度应用到待发项，按此前后顺序记录第一项延迟原因。它在这个快照内复核 SMTP 路由与主动静默，锁定主任务及最多 99 个合格汇总成员。期间其他事务提交的投递在下一轮检查资格。冷却窗口从本轮需要检查的规则中取最大值，按尝试时间索引查找各投递最后一次预留，汇总内每条规则使用自己的冷却时长。窗口截止时可重新尝试。重试保持原成员和投递标识，事务提交后才访问 SMTP。

提醒和恢复须等待同一投递规则、事件条件和主题下序号更早的未完成告警。只有本轮存在通过延迟检查的提醒或恢复时，才为这些顺序检查汇总一次未完成告警的最小事件序号。待投递、发送中、等待汇总重试和等待替代投递的告警都会占住顺序。已有替代投递时改看替代项，原事件序号不变。仍在等重试或主动静默结束的告警也会参与检查。不同规则、条件、主题以及更晚的告警不会挡住旧恢复。历史记录按原投递的规则引用和关联事件的条件、主题及序号判断，不追溯修改记录。

迁移 `20261212001000` 增加 `app.alert_change_clock` 单行计数器。新增和实际更新告警时，延迟约束触发器在写入事务提交前递增计数器并记录 `alert_events.change_sequence`。此时业务写入已锁定相关行，可避免持有计数器时再等待投递队列的行锁。事件流按变更序号排序，旧行首次变更前沿用创建序号。REST 分页始终使用原 `sequence`。独立运行的 web 与 notifier 写入角色都需要计数器表的 SELECT、UPDATE 权限，以及 `app.alert_events` 的 ID 读取权和 `change_sequence` 更新权。备份恢复要包含计数器表。升级前停用旧写入进程并备份，回退时按[独立库恢复流程](../RUNBOOK.md#含新增迁移的发布回退)恢复迁移前快照。

迁移 `20261210000000` 扩展规则条件清单。业务告警轮询使用同一事务和去重键，对已读取的相同快照跳过去重计数。周期采样中未触发过的正常观察不生成事件。行情阈值、行情数据和期权敞口仍留在各自配置与来源边界。[业务告警](business-alerts.md)

等待重试的汇总若有主任务或成员被抑制，notifier 会为仍符合规则的告警分别创建替代投递，包括规则仍有效的主任务。原汇总记为 `suppressed`，保留投递 UUID、成员关系和尝试记录。抑制原因记录在受规则变更影响的投递上。替代投递使用新的 UUID 和 `Message-ID`，继承汇总的重试等待，并继续接受静默、冷却和额度检查。成员停用后再启用，其原有投递的抑制记录继续生效。已领取的尝试按实际 SMTP 结果结算，返回 `accepted` 的原汇总视为已完成投递。

成员行的 `summary_id` 指向汇总 outbox 行。读取投递审计时，API 从汇总行的 `event_id` 取得 `summary_alert_id`，并按汇总投递 UUID 读取 `summary_attempts` 和 `summary_deferrals`。替代投递沿用原告警的 `event_id`，并以 `replaces_id` 引用原投递，所以同一告警可以追踪原汇总和替代链。 [接口文档](api.md#告警规则与邮件通知)

W5 迁移 `20261127074531` 追加 `app.notification_silences` 及静默区间查询函数。每行只关联规则或告警 UUID 之一，保存创建操作者、原因、开始时间及截止时间。显式解除或替换会增加结束操作者、时间和动作。自然到期由截止时间表示，历史随表备份。规则变更、静默变更与投递领取共用事务级锁，已领取的 SMTP 尝试独立结算。

迁移 `20261212001100` 为 `app.notification_incidents` 增加 `active_since`。已有活动事故按最近一次正式触发的观察时间回填，跳过提醒。新事故触发时记录起点，后续提醒保留起点，恢复或规则重置时清空。规则和告警查询通过 `app.notification_silenced_until(uuid,uuid)` 在同一条 SQL 中按目标读取有效静默截止时间。函数以语句开始时间判断是否到期。Web 数据库角色需有该函数执行权限，就绪检查会核对该函数和新增列是否存在。

市场日历迁移 `20261210000500` 追加 `app.market_calendar_external` 和 `app.market_calendar_budget`。前者保存外部候选事件及最后成功时间，后者只保留旧版按 UTC 月记录的预留额。失败保留已有缓存。变更可从旧库向前升级，回退使用迁移前备份与现有独立恢复流程。

notifier 在领取和组建新汇总时检查规则与实例静默。等待重试的汇总到期可尝试时，如果原成员中存在有效的主动静默，领取事务保留原汇总和尝试记录，并为符合规则的告警排入替代投递。静默成员的替代行在静默结束后恢复资格。静默资格独立于 outbox 原有的 `available_at` 和延迟原因字段。[主动静默接口](api.md#主动静默)

## 自选

W2a 迁移 `20261127040000` 创建 `app.market_watchlists`。v1 的单一管理员拥有自选，表只保存自选 ID、正整数 revision 和有序 F1 标的 ID 列表。新自选以 revision 0 条件创建，既有自选以行内 revision 比较更新，两个并发请求最多一个成功。更新超时先重读该行。自选随 PostgreSQL 备份及恢复，行情正文和流游标不保存在该表。

## 虚拟子账户与执行控制追加式审计

迁移 `20261226000000` 在 `app` 下创建只增式操作审计与幂等台账表 `app.subaccount_execution_audit`，并由 `BEFORE UPDATE OR DELETE` 触发器 `subaccount_execution_audit_append_only` 强制禁止修改或删除历史审计行。数据库就绪检查（`Database::ready`）同时核验该表已就位。

每条记录保存客户端 `idempotency_key`、`request_id`、操作者 `operator`、认证方式 `auth_via`（`bearer` 或 `session`）、脱敏目标实体与虚拟子账户别名、动作类型 `action_kind`（`allocate`、`bind_dry_run`、`bind`、`set_execution_mode`、`strategy_switch`、`stop_new_orders`）、阶段 `phase`（`intent`、`succeeded`、`rejected`、`timeout_unknown`、`reconciled`、`replayed`）、规范化请求摘要 `request_sha256`、策略绑定版本 `binding_version`、风控配置版本与摘要 `risk_profile_version`、停发新单围栏版本 `fence_version`、脱敏确认元数据 `confirmation_metadata`、HTTP 状态码、结果码 `outcome_code`、幂等回放快照 `response_snapshot` 及 `occurred_at` 时间戳。写入与回查均通过运行时 `sqlx::query` / `sqlx::query_as` 执行；管理员只读台账 `GET /api/v1/accounts/subaccounts/audit` 使用编译期 `sqlx::query_as!`，其离线元数据登记在 `.sqlx/`。该读取按 `idempotency_key`、`request_sha256`、动作和目标聚合同一请求的各阶段：`audit_id` 与 `created_at` 取首条意图，结果取最后一条非 `replayed` 阶段，尚无结果时 `outcome_status` 为 `intent` 且 `completed_at` 为空，错误码仅在 `rejected` 或 `timeout_unknown` 时返回。按 `audit_id` 倒序、`before` 游标分页，只返回白名单字段，不返回操作者、请求 ID、确认元数据或回放快照。网关在调用上游 Finance 前在事务级咨询锁保护下写入 `intent` 并立即释放连接，不在外部 HTTP I/O 期间持有数据库锁；若上游写超时则追加 `timeout_unknown`，后续同键重试先通过只读查询回查上游实际状态，已生效则追加 `reconciled` 直接返回而不再重复发送上游写请求。升级前保全一致快照，含新增迁移的发布回退遵循[独立库恢复流程](../RUNBOOK.md#含新增迁移的发布回退)。

## 校验与恢复

```sh
web migrate
psql "$DATABASE_URL" -X -c 'SELECT component, version FROM app.schema_info;'
cargo sqlx prepare --workspace
cargo sqlx prepare --check --workspace
SQLX_OFFLINE=true cargo test --locked
```

`.sqlx/` 由 SQLx CLI 0.8.6 对已迁移的隔离库生成。修改查询或迁移后重新生成。数据库恢复测试用 initdb、pg_ctl、createdb 和 psql 创建一个带专用 Unix socket 的一次性集群，通过同一 web 进程执行未迁移 → 迁移 → 停库 → 恢复的 HTTP 验证。将目标 PostgreSQL 的 bin 目录加入 PATH 后运行 `cargo test --test api postgres_ -- --nocapture`，同时验证启动时断库后能自动迁移。

正式部署前先备份和演练恢复，再执行新增迁移。W1 追加迁移可在空库及已有初始化迁移的库执行，保留原 schema 版本标记和数据。含新增迁移的发布回退时，将迁移前备份恢复到独立库 `web_rollback_<sha>` 和独立数据根 `data-paper-rollback-<sha>`，核对 `_sqlx_migrations` 后再运行旧发布。旧代码绝不在新发布写过的数据库上运行。[回退操作](../RUNBOOK.md#含新增迁移的发布回退)

PostgreSQL 集群的持久化目录随 fertile 设置，默认 `/home/box/fertile/data/postgres`。

## 公告候选和每日用量

`app.macro_evidence` 用快照摘要作主键，保存请求摘要、尝试次数、租约号、重试时刻和待复核的候选 JSON。未完成时 `candidates` 为空，完成后保留含捕获时间的原包，明确缺失同样缓存。旧尝试不能覆盖新结果。

迁移 [20261228000000](../migrations/20261228000000_openai_usage.sql) 解除旧月限造成的日历暂停。`app.openai_daily_usage` 按请求发起的 UTC 日期合计日历和公告检索用量。保留当天和此前 30 天，在下次发起请求时清理更早的记录。只读视图 `app.openai_usage_30d` 排除今天，无记录日期的统计列为 `NULL`。[用量和估算口径](macro-evidence.md#查询最近-30-天)

分离数据库角色时，迁移角色须能建表、建视图及读取和更新 `app.market_calendar_external`。运行角色须有 `app` 的 `USAGE`、相应日历或公告表的 `SELECT, INSERT, UPDATE`，以及新日表的 `SELECT, INSERT, UPDATE, DELETE`。独立报表角色只需连接目标库、使用 `app` 并读取视图，无需访问候选正文或 OpenAI 密钥。
