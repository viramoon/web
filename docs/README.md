# 文档与知识放置规则

[Fertile 总览](https://github.com/viramoon/fertile/blob/main/docs/agent-map.md) · [Web 模块与验证](agent-map.md) · [Finance 数学索引](https://github.com/viramoon/finance/blob/main/docs/math-index.md) · [研究资料导入](library.md) · [从卡片到报告](studies.md)

| 载体 | 保存什么 | 更新方式 |
| --- | --- | --- |
| issue | 需求原话、实现方案和验收标准，作为历史记录 | 方案改版不覆盖原文，以评论追加版本、变化和理由，例如 v2 |
| PR | 怎么实现、测试结果、开发中问题及解决过程 | 关联 `Closes #<号>`，按验收标准自检 |
| 仓库文档 | 当前事实（current truth）与明确标注的设计 | 行为发生变化时，在同一个 PR 更新对应文档 |
| ADR | 重大决策、背景、备选和后果 | `docs/adr/ADR-<编号>-<标题>.md`，使用 [模板](adr/TEMPLATE.md)，后续变更另记 ADR |

原始需求与历史讨论留在 issue，PR 说明实现过程，文档只保留当前结论；仓库之外不维护第二份文档。文档统一用中文。目录中的 README 说明职责与边界，不代表该模块已经实现。

`TBD` 必须紧跟待确认事项、确认依据或负责阶段，不能用空文件代替说明。组件说明见 service.yaml；进程实际加载 config/ 内 YAML，完整部署由 fertile 管理。

## 系统共同约定

| 仓库 | 在 fertile 系统中的职责 |
| --- | --- |
| [fertile](https://github.com/viramoon/fertile) | 金融看板 + 自动交易系统的总仓库；初始化、集成、监控、运维和发布 |
| [finance](https://github.com/viramoon/finance) | 主项目；基于 NautilusTrader 的策略、数据采集、交易、回测和 HTTP API |
| [web](https://github.com/viramoon/web) | axum 后端网关；调用 finance HTTP API，管理 PostgreSQL 业务与博客数据，托管前端静态文件 |
| [frontend](https://github.com/viramoon/frontend) | React + TypeScript + Vite 单页应用；只调用 web |
| [agent](https://github.com/viramoon/agent) | 独立的开发流程知识库；通用 skill、prompt、工作流、评估和复盘 |

fertile 以 git submodule 引入 finance、web、frontend；agent 是独立仓库，不是 submodule。常驻业务服务只有 finance（trader / collector / api）和 web；frontend 构建产物由 web 托管，不单独起服务。

- **发布**由 fertile 统一管理。子仓先通过 PR 合入主线，总仓锁定完整提交、核对契约和集成结果，在发布 PR 内更新 `VERSION` 和脚本生成的 `RELEASES.md`。CI 通过并合入后，只给总仓打 `v1.0.0` 标签。部署和回滚按总仓标签还原各组件。详见 [fertile 发版规则](https://github.com/viramoon/fertile/blob/main/docs/release.md)。
- **部署**：服务部署以 [fertile deploy/](https://github.com/viramoon/fertile/tree/main/deploy) 为唯一准绳。agent 的 deploy-map.yaml 只管 skill / prompt / 工作流分发，涉及服务只引用 fertile。
- **契约**：finance、web 的 OpenAPI 从代码导出（Rust 侧用 utoipa），快照存放于 [fertile contracts/](https://github.com/viramoon/fertile/tree/main/contracts)，CI 比对差异；不手写契约，不手改生成客户端。web ↔ finance 走 HTTP，frontend 只调用 web。web 使用 export-openapi 命令导出当前接口。
- **配置**：部署环境使用 `config/base.yaml` + `config/cloudbox.yaml` 或 `config/stable.yaml`，profile 与运行模式是两个独立维度。finance 的运行模式为 Backtest / Sandbox / Live；paper 与实盘是 Live 下不同账户配置。本阶段云电脑只用 IBKR paper；未来迁移专用机器的实盘需另行验证。
- **路径与恢复**：按只有 `/home/box` 持久处理。所有运行时路径从配置读取，默认根目录位于 `/home/box` 下，不硬编码 `/srv`、`/etc`。系统级改动纳入可重复执行的初始化设计。环境约束见 [fertile ADR-001](https://github.com/viramoon/fertile/blob/main/docs/adr/ADR-001-cloud-box-network-constraints.md)。
- **健康**：finance、web 使用 `/healthz/live` 检查进程存活、`/healthz/ready` 检查依赖就绪状态。web/frontend 故障不影响 finance 交易核心，finance 不依赖 Cloudflare Tunnel。

## 本仓库文档索引

- [架构与请求流](architecture.md)
- [业务告警来源和配置](business-alerts.md)
- [schema 与迁移](database.md)
- [API 与导出流程](api.md)
- [日志、样本与 CI 防护](data-guard.md)
- [技术栈决策](adr/ADR-0001-tech-stack.md)
- [研究卡、事件证据与停止路径](adr/ADR-0005-study-evidence.md)
- [研究资料来源、权限与版本](adr/ADR-0004-library-sources.md)
- [研究计划的权限、回读与回退](adr/ADR-0003-research-inbox.md)
- [模块索引](../src/README.md)
- [配置字段](../config/README.md)
- [迁移约定](../migrations/README.md)
- [API 验证设计](../tests/api/README.md)
- [运行手册](../RUNBOOK.md)
- [独立站点 watchdog 候选与交接手册](../ops/site-watchdog/README.md)
- [服务设计清单](../service.yaml)
