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

## 初始化历史与文档检查

首次初始化分支 `issue-1-init` 采用 [Web #1 方案 v2](https://github.com/viramoon/web/issues/1#issuecomment-6834604360)，取代正文 v1。当时只建立中文文档、仓库目录和最小文档检查 CI。预留目录只放 README，待定事项用 `TBD` 说明，不加入 Rust、Python、TypeScript、JavaScript 实现或构建配置。后续任务按各自 issue 的最新方案和模块文档执行。

[文档工作流](../.github/workflows/docs-check.yml)从事件文件读取 PR 说明，检查 `Closes #<正整数>` 和“测试结果”。所有 PR 都检查必需文件、Markdown 和 YAML。对 `issue-<正整数>-init`，还要核对事件中的完整基准 SHA 与检出合并提交的第一父提交一致。[范围检查](../scripts/check_docs_pr.py)按两棵树的实际差异核对新旧路径和文件模式，只允许普通、不可执行的 `.md`、`.yaml`、`.yml` 文件。重命名按删除和新增分别检查。可在仓库根目录用 Python 3.12 运行 `python3 -B -m unittest discover -s tests -p test_docs_pr.py -v`。

## 系统共同约定

| 仓库 | 在 fertile 系统中的职责 |
| --- | --- |
| [fertile](https://github.com/viramoon/fertile) | 金融看板 + 自动交易系统的总仓库；初始化、集成、监控、运维和发布 |
| [finance](https://github.com/viramoon/finance) | 主项目；基于 NautilusTrader 的策略、数据采集、交易、回测和 HTTP API |
| [web](https://github.com/viramoon/web) | axum 后端网关；调用 finance HTTP API，管理 PostgreSQL 业务与博客数据，托管前端静态文件 |
| [frontend](https://github.com/viramoon/frontend) | React + TypeScript + Vite 单页应用；只调用 web |
| [agent](https://github.com/viramoon/agent) | 独立的开发流程知识库；通用 skill、prompt、工作流、评估和复盘 |

fertile 以 git submodule 引入 finance、web、frontend；agent 是独立仓库，不是 submodule。生产机常驻业务服务由 finance（采集、API、回测 worker 等）和 web（以及默认关闭的可选邮件投递进程 `web-notifier`）组成；独立交易执行通道默认不常驻启动，frontend 静态产物由 web 托管，不单独起服务。

- **发布**：仅总仓 fertile 对外携带版本号并创建附注标签 `vX.Y.Z`（`v1.0.0` 为既有历史标签）；finance、web、frontend 子仓不单独创建发布标签，均由总仓 gitlink 锁定完整提交。子仓先经 PR 合入各自 `main`，总仓核对双模式 Wheel、契约与集成结果后，在发布 PR 内更新 `VERSION` 与脚本生成的 `RELEASES.md`。准备版本记录、对获准合入 `main` 的提交打 `vX.Y.Z` 标签、签发 GitHub Release（cosign OIDC）以及主机生产部署各自需要独立授权。Maas · Ruler 仅按总仓 `fertile` 标签部署和回滚。详见 [fertile 发版规则](https://github.com/viramoon/fertile/blob/main/docs/release.md)。
- **部署**：服务部署以 [fertile deploy/](https://github.com/viramoon/fertile/tree/main/deploy) 为唯一准绳，系统入口区分生产机（`sudo ./install.sh production`）与 24 小时离线研究节点（`sudo ./install.sh research`）。web 仅在生产机或独立网关运行，**不在 24 小时研究节点安装或运行**；生产模式下 web 只读消费[生产机状态快照](api.md#生产机状态)与独立本机雷达读套接字，保留原回环账户、Paper 委托核验、回测及就绪检查路径，不代理本机配置台（`:8091`），不持有研究节点密钥、私有原始交易数据或实盘交易凭据。授权管理员可操作[子账户和停发新单围栏](api.md#多账户虚拟子账户父子双层风控与三级停发新单围栏)，网关没有直接下单或撤单接口。agent 的 deploy-map.yaml 只管 skill / prompt / 工作流分发，涉及服务只引用 fertile。
- **契约**：finance、web 的 OpenAPI 从代码导出（Rust 侧用 utoipa），快照存放于 [fertile contracts/](https://github.com/viramoon/fertile/tree/main/contracts)，CI 比对差异；不手写契约，不手改生成客户端。web ↔ finance 走 HTTP，frontend 只调用 web。web 使用 export-openapi 命令导出当前接口。
- **配置与通道隔离**：web 部署环境加载 `config/base.yaml` + `config/cloudbox.yaml` 或 `config/stable.yaml`，profile 与交易账户模式彼此独立。上游 IBKR 默认 `IB_ACCOUNT_MODE=paper`；受管行情与账户采集 Gateway（`4001` / `4002`）在 `live` 模式下仅用于单账户（`IB_ALLOWED_ACCOUNT`）只读访问，并由 fertile 强制校验 `ReadOnlyApi=yes`；`finance-execute` 仅支持本地模拟与隔离 Paper（始终拒绝 Live 写入）；[独立 Live 执行通道](https://github.com/viramoon/finance/blob/main/docs/target-execution.md#独立-live-执行)（`finance-execute-live`，专用委托端口 `127.0.0.1:4004`）默认不启动且禁止写入开机任务，要求主机管理员经本机私有管道显式授予短期临时授权（最长 8 小时），严禁自动启用或复用采集连接，也不经 finance HTTP API 或 web 暴露。
- **路径与恢复**：按只有 `/home/box` 持久处理。所有运行时路径从配置读取，默认根目录位于 `/home/box` 下，不硬编码 `/srv`、`/etc`。系统级改动纳入可重复执行的初始化设计。环境约束见 [fertile ADR-001](https://github.com/viramoon/fertile/blob/main/docs/adr/ADR-001-cloud-box-network-constraints.md)。
- **健康**：finance、web 使用 `/healthz/live` 检查进程存活、`/healthz/ready` 检查依赖就绪状态。web/frontend 故障不影响 finance 交易核心，finance 不依赖 Cloudflare Tunnel。

## 本仓库文档索引

- [架构与请求流](architecture.md)
- [业务告警来源和配置](business-alerts.md)
- [schema 与迁移](database.md)
- [API 与导出流程](api.md)
- [日志、样本与 CI 防护](data-guard.md)
- [技术栈决策](adr/ADR-0001-tech-stack.md)
- [OpenAI 每日用量](adr/ADR-0008-openai-usage.md) · [取证操作与费用核对](macro-evidence.md) · [原公告候选方案](adr/ADR-0007-macro-evidence.md)
- [Drive 任务与历史报告的只读观测](adr/ADR-0006-drive-study-status.md)
- [历史研究卡、事件证据与停止路径](adr/ADR-0005-study-evidence.md)
- [研究资料来源、权限与版本](adr/ADR-0004-library-sources.md)
- [历史研究计划的权限、回读与回退](adr/ADR-0003-research-inbox.md)
- [模块索引](../src/README.md)
- [配置字段](../config/README.md)
- [迁移约定](../migrations/README.md)
- [API 验证设计](../tests/api/README.md)
- [运行手册](../RUNBOOK.md)
- [独立站点 watchdog 候选与交接手册](../ops/site-watchdog/README.md)
- [服务设计清单](../service.yaml)
