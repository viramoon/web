# 编码 agent 工作规范

涉及订阅、Web 权限、研究或装机时，先读配套的 `fertile/AGENTS.md`，核对[用户操作共识](https://github.com/viramoon/fertile/blob/main/AGENTS.md#先核对用户怎样操作)与开发部署约定。单一 Web 入口只分游客和生产机 Token 持有者。按总仓清单在服务端单独生成游客只读响应。账户金额只允许公开所选匿名账户的原币净值与近几日每日盈亏。逐笔交易完全平仓后才成对公布开平仓日期和收益率。禁止返回真实账户身份、持仓、逐笔金额、交易对应标的、内部标识、因子、策略、研究计划或配置。游客市场温度只允许 NDX、SPX、INDU、RUT、VIX 指数。服务端逐项核实公开展示许可，仅返回获准的点位、较前收盘的涨跌幅、数据时间和延迟标识。缺许可或数据时不返回数值，许可撤销时清除缓存。禁止游客使用选股、自选、个股行情及任意标的查询，禁止从私有行情补值或因浏览改变生产采集。覆盖页面、接口、事件流、下载、错误与缓存。持有者可查缺口和管理配置，凭据不回传。交易检查通道、账户和授权，区分研究调度、计算回执与课题结论。

[Fertile 总览](https://github.com/viramoon/fertile/blob/main/docs/agent-map.md) · [Web 模块与验证](docs/agent-map.md) · [Finance 数学索引](https://github.com/viramoon/finance/blob/main/docs/math-index.md) · [研究资料导入](docs/library.md) · [从卡片到报告](docs/studies.md)

本规范从初始化 PR 起生效。开始工作先读本文件、关联 issue 的最新方案和本仓库文档；issue #1 的「方案 v2」优先于正文 v1。

## 任务与交付

- 一个任务对应一个 issue；一个 agent 会话只做一个 issue，越界改动另开 issue。
- 分支命名为 `issue-<号>-<简述>`；本次初始化使用 `issue-1-init`。禁止直接推送 `main`，所有变更必须走 PR，CI 必须通过后才能合并。
- 开发中测出的问题在本分支修复到测试通过，不另开 issue；issue 只记录需求和现网问题。
- PR 描述必须含 `Closes #<号>`、改动说明、测试结果以及开发中问题的解决过程。逐条核对 issue 的验收标准。
- 代码变更必须在同一个 PR 同步更新文档；仓库文档是当前事实（current truth），仓库之外不维护第二份文档。
- 方案改版以 issue 评论追加，写明改了什么、为什么，保留原文作为历史；重大决策使用 [ADR 模板](docs/adr/TEMPLATE.md)。

## 硬规则

- 不许为了让测试通过而削弱、删除、绕过或改写测试；修复导致失败的问题。
- 生成的文件（OpenAPI 快照、生成的客户端等）只能通过生成器或导出流程修改，禁止手改。
- 不做与本 issue 无关的顺手重构。
- finance、web 的价格、数量、金额等交易相关数值必须用精确类型（定点 / Decimal / 项目领域类型），不用浮点；跨接口传输也必须保留精度。
- 本仓库专属 Codex skill 放在 `.agents/skills/<名字>/SKILL.md`，元数据必含 `name` 和 `description`；通用 skill 在 [agent](https://github.com/viramoon/agent/tree/main/skills) 维护，不在各仓库复制。

## 初始化范围与校验

以下范围仅适用于初始化分支。后续实现按各自 issue 最新方案、上面的硬规则及当前模块文档执行。

issue #1 只写中文文档和仓库组织结构，允许最小文档检查 CI；不写 Rust / Python / TypeScript / JavaScript 实现，不添加 Cargo.toml、package.json、pyproject 等构建配置。未来目录只放 README 说明，未定项写 `TBD` 并说明要填什么，不能把设计占位当成已运行的能力。

提交前检查必需文件、非空内容、相对链接、YAML 格式、文档一致性和 `git diff --check`；PR 上的文档检查必须通过。详细知识放置规则见 [docs/README.md](docs/README.md)。

## 研究资料和计划的改动

先读[研究计划投递与只读边界](docs/adr/ADR-0006-drive-study-status.md)和[研究卡授权与历史证据规则](docs/adr/ADR-0005-study-evidence.md)。版本化声明必须原文传输。修改模板时同时检查单文件发布器、受控卡片、读回校验、生成客户端、浏览器导出与[两个实际进程的离线验证](docs/studies.md#离线验证)。Finance 先合入，再按完整 SHA 生成 Web 客户端。不要在网关读取研究机密钥、私有报告或原始交易数据。只用合成输入验证，禁止将私有材料、链接或运行日志入仓。

## web 专属规则

交易数值全链路使用精确类型，不转为浮点。finance_client 只能由 finance 的 OpenAPI 快照生成；迁移使用 sqlx 时间戳命名，只增不改已应用迁移。WebHook 输入先持久化再幂等处理，写请求超时必须先查后试；静态资源由配置路径读取。详见 [架构](docs/architecture.md) 和 [数据库](docs/database.md)。

## 部署边界

总仓 production 负责服务和凭据。现有 Web 通过[生产机状态](docs/api.md#生产机状态)和独立雷达读接口接入生产机。新增管理操作必须逐项校验持有者权限，由主机服务处理凭据和配置，禁止将本机管理端口整体代理到公网。研究机不运行 Web。改动接线时同时验证无配置、快照过期和雷达掉线，保留原账户、委托及就绪检查路径。
