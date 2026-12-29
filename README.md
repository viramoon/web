# web

[Fertile 总览](https://github.com/viramoon/fertile/blob/main/docs/agent-map.md) · [Web 模块与验证](docs/agent-map.md) · [Finance 数学索引](https://github.com/viramoon/finance/blob/main/docs/math-index.md) · [研究资料导入](docs/library.md) · [从卡片到报告](docs/studies.md)

fertile 的后端网关与 submodule。使用 axum 提供浏览器 API、通过 HTTP 连接 finance、托管 frontend 静态文件，管理业务与博客的 PostgreSQL schema 及迁移。

本仓库按 issue #1 方案 v2 初始化。axum 服务提供健康检查、带行情新鲜度的系统状态、静态托管与 PostgreSQL 迁移，并经 finance 客户端提供只读查询和管理员回测作业提交。管理接口支持短期同源会话、产品权限查询、加密凭据录入和集成候选测试、启用与回滚。运维页面可读取备份恢复点和授权的采集缺口。`web publish-quality` 将本机 F3 观测发布为缺口快照。`web-notifier` 消费 PostgreSQL outbox，并按活动 SMTP 版本绑定的加密配置投递邮件。见 [issue #1 方案 v2](https://github.com/viramoon/web/issues/1#issuecomment-6834604360)、[运行手册](RUNBOOK.md) 和 [AGENTS.md](AGENTS.md)。

W2a 提供管理员专用的 F10a 行情读取与 WAL 视图、PostgreSQL 自选、盘口 focus 和运维 SSE。市场 WebSocket 在同一服务端口提供授权的有界 WAL 回放、共享订阅额度和重置帧。见 [行情、自选与推送](docs/api.md#行情自选与推送)。

个人博客的列表和详情公开读取已到发布时间的文章。正文以纯文本交付，发布由运维在 PostgreSQL 中维护。 [博客接口](docs/api.md#博客)

管理员可通过 web 读取期权链、[同标的同到期日的两日持仓量](docs/api.md#w8-期权场所深度与券商线路)、场所深度、GEX/wall/0DTE、历史期权链、券商预算及覆盖。W9 接通 F10d，按已确认的券商合约和时间窗查询实时观察线索和已有历史逐笔核验，保留产品许可、覆盖与证据水位。WAL 与投影 REST 沿用 1.0 和 2.0 契约，市场 WebSocket 使用 1.0 数据帧。[契约版本](docs/api.md#finance-契约版本) · [期权流读取](docs/api.md#w9-期权流观察与历史核验)

W14 将 finance 契约来源前移至 `7b874d7`，包含 F14 回测可见性筛选与 FCI2 同步 Parquet 读取修复。重新导出的 HTTP 快照及读流产物与前一版本逐字节一致。[契约来源与下游升级顺序](docs/api.md#finance-契约版本)

[实际合约与底层](docs/adr/ADR-0009-contract-identity.md) 使用同一 Finance 提交的公开名称表和读契约。时点叠加分别核验期权与参考源，缺乘数时保留张数和未计价原因。持有者通过[受管生产机配置页](docs/api.md#受管生产机配置页)预览三类根清单，行情范围和账户委托各自核验。

受管生产机仅在 Web 保存自选和盘口焦点，返回 `X-Finance-Subscription-State: local-only`。显示偏好不会改变采集范围。独立开发环境的W15 在管理员保存自选或盘口 focus 后，将去重的自选集合和当前 focus 一起提交给 finance F15。两个 PUT 通过 `X-Finance-Subscription-State` 报告需求接收状态，实际供数须另查授权、预算与覆盖，转发失败后仍可读取已保存的自选和 focus。[订阅需求接口](docs/api.md#w15-订阅需求转发)

[市场雷达](docs/api.md#市场雷达) 在同一个管理员会话中展示盘前候选、最后交易日合约、期权异动、实时线路、闭合分钟信号和盘后漏报。ThetaData 的两日 OI 以公布日比较，可按实际期权根与到期日查询。[启动和排查](RUNBOOK.md#市场雷达)

W16 在同一端口提供管理员专用的 F16 期权流 WebSocket、SSE 和恢复快照。客户端通过游标续传，收到 `reset_required` 时从快照恢复。重连重新鉴权，观察继续保留 finance 来源、许可、局部覆盖和精确数值。[期权流推送接口](docs/api.md#w16-期权流推送与续传) · [运行手册](RUNBOOK.md#w16-期权流推送)

W17 为期权与行情请求独立维护 finance 熔断器。这组请求因连续失败而熔断时，回测与策略仍可访问 finance。两组沿用现有 profile 的熔断配置。[接口行为](docs/api.md#finance-路由组熔断) · [恢复操作](RUNBOOK.md#finance-转发及恢复)

未设置 `WEB_PUBLIC_ORIGIN` 时，浏览器可通过带端口的 `http://127.0.0.1` 或 `http://localhost` 同源登录并访问 REST、SSE 和市场 WebSocket。远程 HTTPS 入口继续使用显式配置的 Origin。[会话配置](RUNBOOK.md#启用浏览器管理会话)

W2b 提供管理员专用的 StrategyBundle 上传校验、编译预览、版本注册与选择、因子目录和报告。回测可以用上传文件或已登记版本提交，并可按原幂等键恢复作业。旧回测页面深链和完整的 `int64` 作业 ID 均可使用。受管模式要求管理员身份。非受管开发模式的匿名列表通过 finance F14 只分页读取公开作业，续页沿用上一页最后一个公开作业的整数 ID。[策略与研究](docs/api.md#策略与研究) · [回测分页](docs/api.md#作业与行情)

管理员可用独立的 [Paper 分钟策略库](docs/api.md#paper-分钟策略库) 校验、登记和按版本核对声明式文档。云盘凭据、固定运行版本和执行授权由独立进程管理。登记策略不会开启执行。

启用账户功能后，管理员可[分配子账户资金、绑定风控、切换执行模式与策略、停发新单](docs/api.md#多账户虚拟子账户父子双层风控与三级停发新单围栏)。启用执行需显式确认，Live 另需有效的临时授权。停发新单后仍须核对在途委托和持仓。Web 不接受直接下单或撤单，也不持有券商登录凭据。管理员[取消回测](docs/api.md#作业治理与决策信号)只影响指定回测作业。

回测复盘通过同一网关读取序列、分页成交与决策快照、受阻订单，以及沿用行情权限的研究日线。[回测复盘](docs/api.md#回测复盘)

管理员可通过[本地期权研究接口](docs/api.md#本地期权研究与时点一致pit叠加)查看逐合约热力图、0DTE、异常大单和跨日核验。读取使用本地已授权数据，页面查询不会启动历史回补。

研究任务仅通过 Google Drive 下发。管理员可在 Web 只读查看 Finance 提供的补数、云端同步、Colab 状态和结果摘要，或从[私有阅读区](docs/library.md)按版本核对历史研究卡和报告。Web 不接受计划提交、预览或控制。阅读、计算和因子审批采用各自的授权与证据。[研究流程与合成验证](docs/studies.md) · [故障排查](RUNBOOK.md#研究计划与证据)

## 系统中的位置

| 仓库 | 在 fertile 系统中的职责 |
| --- | --- |
| [fertile](https://github.com/viramoon/fertile) | 金融看板 + 自动交易系统的总仓库；初始化、集成、监控、运维和发布 |
| [finance](https://github.com/viramoon/finance) | 主项目；基于 NautilusTrader 的策略、数据采集、交易、回测和 HTTP API |
| [web](https://github.com/viramoon/web) | axum 后端网关；调用 finance HTTP API，管理 PostgreSQL 业务与博客数据，托管前端静态文件 |
| [frontend](https://github.com/viramoon/frontend) | React + TypeScript + Vite 单页应用；只调用 web |
| [agent](https://github.com/viramoon/agent) | 独立的开发流程知识库；通用 skill、prompt、工作流、评估和复盘 |


系统关系、版本、契约、配置、健康和环境规则见 [docs/README.md](docs/README.md)。服务部署唯一来源是 fertile deploy/，agent 只分发知识；只有 fertile 对外发版，Maas · Ruler 只按 fertile tag 部署 / 回滚。

含新增迁移的发布回退时，先将迁移前备份恢复到 `web_rollback_<sha>` 和 `data-paper-rollback-<sha>`，再在这套独立目标上启动旧发布。[回退流程](RUNBOOK.md#含新增迁移的发布回退)

## 目录说明

```text
web/
├── README.md / AGENTS.md / RUNBOOK.md / service.yaml
├── .agents/skills/          本仓库专属 skill 约定
├── config/                 base / cloudbox / stable 分层配置
├── migrations/             sqlx 时间戳迁移，只增不改
├── src/                    web 进程、API 与模块说明
│   ├── routes/             trading / backtest / dashboard / blog / health
│   ├── domain/ / blog/ / auth/ / idempotency/
│   ├── notifications/       告警规则、事件、主动静默、事务 outbox 和邮件投递
│   ├── integrations/        版本事务与集成测试适配
│   ├── ops/                 T2b 备份与采集质量只读状态
│   ├── finance_client/     从 finance 快照生成
│   ├── static/ / openapi/  静态托管与接口导出
│   └── startup/ / telemetry/
├── tests/api/              独立 PostgreSQL、HTTP 和信号测试
├── docs/                   架构、数据库、接口与 ADR
└── .github/                PR 模板、文档与 Rust CI
```

从仓库根目录执行 cargo run --locked -- migrate 与 cargo run --locked -- serve。默认监听 127.0.0.1:8090，数据库和静态产物的前置准备见 RUNBOOK.md。cargo run --locked -- export-openapi 将契约写入标准输出。

管理员可以按规则或单条告警设置带截止时间和原因的主动静默，也可提前解除。告警事件照常记录，受影响的邮件继续排队，到期或解除后恢复投递资格。[告警接口](docs/api.md#主动静默)

fertile 默认关闭 `web-notifier`。手动启动时，普通投递使用活动 W4 版本绑定的 SMTP 快照，首次启用 W4 前使用 SMTP 主槽。显式关闭或普通投递所需的配置不可用时，进程空转并保留 outbox，收到停止信号后正常退出。若启动时仅有某个 W4 候选测试的绑定快照不可读，该测试保留待重试，其他可用投递继续处理。运行中发送前读取绑定快照失败时，候选保留原绑定和待定状态，文件恢复后按退避自动重试。[安全启动与快照恢复](RUNBOOK.md#告警与邮件进程)

## 文档索引

- [AGENTS.md](AGENTS.md)：开发流程与硬规则
- [docs/README.md](docs/README.md)：知识放置、系统约定与文档索引
- [架构与请求流](docs/architecture.md)
- [schema 与迁移](docs/database.md)
- [API 与导出流程](docs/api.md)
- [日志、样本与 CI 防护](docs/data-guard.md)
- [技术栈决策](docs/adr/ADR-0001-tech-stack.md)
- [模块索引](src/README.md)
- [配置字段](config/README.md)
- [迁移约定](migrations/README.md)
- [API 验证设计](tests/api/README.md)
- [运行手册](RUNBOOK.md)
- [服务设计清单](service.yaml)

## 协作与检查

Fertile 按公开、已合入的提交锁定 Finance、Web 和前端。即使 API 结构不变，也必须从新的 Finance 提交重新导出并生成客户端，核对 `openapi/finance.commit` 后再合入 Web。前端随后基于 Web 合并提交重新生成。Web 不创建独立发布标签。正式验收由 Fertile 使用同一组提交、锁定依赖和两种高精度交易核心执行。

当前 [Finance 来源](openapi/finance.commit) 包含独立的 Live 委托进程。该进程不通过 Finance HTTP 契约或本看板暴露下单接口。Fertile 主生产机在本机单独启用配置页，行情网关始终只读。不要将该配置页代理到公开看板。同步来源后，使用 `scripts/gen-finance-client.sh --check-from-finance ../finance` 从记录的提交重新导出 OpenAPI 和流协议，核对生成结果。

工作流中的检出、缓存、Java 和 Python 环境操作均固定完整提交，操作本身使用 Node.js 24。更新时同时检查操作运行时、Java 生成、缓存命中与未命中、SQLx 元数据和 OpenAPI 差异。任何生成内容都应通过 [客户端生成器](scripts/gen-finance-client.sh) 更新。

一个任务对应一个 issue，使用 issue-<号>-<简述> 分支和 PR，CI 通过后合并，禁止直接推送 main。PR 需含 Closes #<号>、测试结果和逐条验收自检；开发问题在原分支解决，文档随行为在同一 PR 更新。文档 CI 检查必需文件、非空内容、YAML、相对链接及 PR 描述。日常 Rust CI 检查格式、Clippy、单测与 OpenAPI 快照。总仓准备 bumpversion 时手动派发完整数据库、构建、服务和客户端验证。

每个克隆在首次提交或推送前按[运行手册](RUNBOOK.md#安装仓库数据防护)安装数据防护钩子。新增或修改的文件须匹配[路径与类型白名单](docs/data-guard.md#规则-v1)，或登记可复现的合成来源。各 CI 检查先扫描 PR 引入的 Git 对象，测试和生成校验只报告检查结果。
