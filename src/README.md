# 后端源码

实际入口、模块状态、生成物和验证命令见 [Web 模块地图](../docs/agent-map.md)。[受控研究资料](../docs/library.md)由独立导入工具发布，[library.rs](research/library.rs)读取，[evidence.rs](research/library/evidence.rs)复核版本、来源与权限。

[studies.rs](research/studies.rs) 只读查询研究任务，委托 [drive.rs](research/studies/drive.rs) 核对云端任务进度，并按版本和修订核验历史报告，[study_scope.rs](research/study_scope.rs) 核对资料映射和时点，[factors.rs](research/factors.rs) 校验独立因子目录的许可、审核顺序和受审日线报告引用。见[联动与恢复](../docs/studies.md)。

[策略实验室](strategy_lab.rs) 复用管理会话和管理写防护。[进程适配](strategy_lab/runner.rs) 只调用固定的 Finance 命令，[执行控制](strategy_lab/execution.rs) 校验主机预先绑定的运行、通道、确认版本和回执，[契约](strategy_lab/wire.rs) 校验版本、十进制文本、回测结果和信号状态。[研究记录](strategy_lab/studies.rs) 单独校验轮次、样本范围、试验与模型证据。配置与恢复见[主机环境](../config/README.md#策略实验室)。运行 `cargo test --locked --lib strategy_lab` 使用合成进程验证接口。

入口 main.rs 装配配置、连接池、信号处理及 HTTP 服务，lib.rs 定义路由和健康响应，spa.rs 处理静态托管。按资源组织 [routes](routes/README.md)，使用 [domain](domain/README.md) 表达精确业务类型；[blog](blog/README.md)、[auth](auth/README.md)、[idempotency](idempotency/README.md) 隔离职责。

[finance_client](finance_client/README.md) 从 finance OpenAPI 生成；[static](static/README.md) 托管 frontend 产物；[openapi](openapi/README.md) 汇总导出。启动组装见 [startup](startup/README.md)，请求日志见 [telemetry](telemetry/README.md)，不在 handler 混入配置和连接池初始化。请求流与依赖方向见 [架构](../docs/architecture.md)。

数据库生命周期见 [database.rs](database.rs)，finance 探测见 [finance.rs](finance.rs)。数据库报出就绪状态后，通知 worker 独立缓存通知健康，HTTP 入口读取当前就绪周期的两项状态。[L2b Rust 核心依赖](../docs/architecture.md#l2b-rust-核心依赖)

[integrations.rs](integrations.rs) 管理集成 catalog 和 HTTP 契约，[store.rs](integrations/store.rs) 负责版本、测试、启停与审计事务，[credentials.rs](credentials.rs) 封装和持久化密文。

[market_probe.rs](integrations/market_probe.rs) 校验本机行情所有者的只读证据，[local_probe.rs](integrations/local_probe.rs) 运行文件和本机加密检查，[ops.rs](ops.rs) 读取 T2b 备份状态及 F3 缺口快照。本机探测与运维参数由 [config](config.rs) 解析和校验。

[market_reads.rs](market_reads.rs) 连接 F10a 只读契约，[market_options.rs](market_options.rs) 转发 F10c 期权、场所深度与券商线路读取，[market_options/flow.rs](market_options/flow.rs) 转发 F10d 期权流观察和历史核验，[watchlists.rs](watchlists.rs) 保存自选，[events.rs](events.rs) 处理运维 SSE，[market_stream.rs](market_stream.rs) 提供类型化行情回放及受保护的 WS 路径。

W16 代理 F16 期权流 WS、SSE 和恢复快照。SSE 分帧在整帧校验后交付原始字节。[期权流网关](option_flow_stream.rs) · [SSE 分帧](option_flow_stream/sse.rs)

[notifications](notifications.rs) 管理告警规则、事件入库与审计。独立的 [web-notifier](bin/web-notifier.rs) 消费 PostgreSQL outbox 并调用邮件渠道。部署配置见[运行手册](../RUNBOOK.md#告警与邮件进程)。
