# sqlx 数据库迁移约定

PostgreSQL 的 `app`（业务、Webhook 幂等记录）与 `blog`（博客）schema 都归 web 管理，finance 不管理业务数据库。迁移命名为 `<YYYYMMDDHHMMSS>_<描述>.sql`，按时间顺序、唯一时间戳追加。`20261210001000` 创建博客文章表和已发布索引，迁移完成后数据库就绪检查包含 `blog.posts`。 [文章维护](../RUNBOOK.md#维护博客文章)

已应用迁移只增不改，禁止删除、重写历史迁移或手改数据库绕过流程。每次变更在 PR 写前向迁移、迁移前备份、兼容窗口、回退 / 补偿方案和验证。含新增迁移的发布回退时，先恢复迁移前备份到独立库和数据根，再启动旧发布。[回退操作](../RUNBOOK.md#含新增迁移的发布回退)

运行 `web migrate` 应用内嵌迁移。首个迁移创建 `app`、`blog` 和 `app.schema_info`，W1 追加集成配置、版本、凭据引用、测试和审计表，W3 追加告警规则、事故、事件、outbox、投递尝试、延迟记录和通知健康表。后续迁移 `20261127010000` 增加 `app.notification_outbox.replaces_id`，用于记录汇总成员的替代投递。重复运行会跳过已应用版本。数据库就绪检查验证 `app.schema_info` 的 web 版本标记、`blog` schema、`app.integration_configs`、`app.notification_health` 和 outbox 的 `replaces_id` 列。数据库迁移、离线元数据与异常恢复见[数据库说明](../docs/database.md)。

## 公告候选和每日用量

`20261226010000` 增加候选缓存 `app.macro_evidence`。[20261228000000](20261228000000_openai_usage.sql) 增加 `app.openai_daily_usage` 和 `app.openai_usage_30d`，解除旧月限对日历拉取的暂停。保留 `app.market_calendar_budget` 供历史核对，预留额不转成用量。升级前停止两类请求并保全快照，核对[运行权限](../docs/database.md#公告候选和每日用量)及[回退步骤](../docs/macro-evidence.md#离线验证与回退)。
