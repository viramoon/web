# 研究任务状态与历史报告

先按[总仓研究流程](https://github.com/viramoon/fertile/blob/main/docs/research-workflow.md)确认任务协议、执行者和授权。本页的 `colab-task.v1` 任务包仅通过 Google Drive 的 `research-in` 下发。Web 不接受计划提交、预览或控制。管理员从 `/strategies?library=studies` 查看补数、云端同步、Colab 阶段和结果摘要。状态查询不依赖本机[获准的资料副本](library.md)，阅读资料与因子评价分别在 `/research-library` 和 `/factors?view=screener`。详见[接口](api.md#研究计划)、[排障](../RUNBOOK.md#研究计划与证据)和[设计决策](adr/ADR-0006-drive-study-status.md)。

## 核对 Drive 任务

用管理员身份查询 `GET /api/v1/research/plans`，先按 `plan.canonical` 中的 `schema` 区分 `colab-task.v1` 和历史研究。上游尚未提供 Drive 摘要时，列表可能只含历史记录。页面刷新不会发起任务或改变优先级。SDK 的 `published` 只说明已登记到本地队列。核对 Drive 投递、认领、实际执行地点、结果核验和会话释放时，各自查对应回执。

按 `schema=colab-task.v1`、`state` 和 `study_id` 在服务端筛选，保持条件将 `next_cursor` 传回 `after`。默认每页最多 64 条。课题号和轮次在外层，翻页时保留同课题的其他记录。标题、假设摘要和对象引用不能替代原声明与摘要。

1. 核对 `plan.research_id` 与 `task_id`。任务名不得形似券商账号。同名时用 `manifest_sha256` 区分原始任务。`plan.digest` 只校验本次规范摘要。摘要的 12 个字段仅含版本标记、任务名、原始任务摘要、日期上下界、频率、硬件、到期秒、超时秒、是否允许部分标的、证券与期权数量。脚本、明细、账户、Drive 标识及其他自由文本留在上游。
2. 按 `progress.synced_at` 的 UTC 秒判断新鲜度。`coverage` 的三个整数依次是云端已读回验证的分区数、实际需要的分区数和排除标的数，以斜杠分隔。例如 `2/5/1` 表示还差三个分区，另有一个标的已排除。刚发现时的 `0/0/0` 不代表可以启动。`READY_FOR_COLAB`、`RUNNING_COLAB`、`COMPLETED` 三种状态必须满足所需分区数大于零且全部已验证，否则网关返回 502。
3. 核对 `state`、`progress.status` 和 `progress.reason`。本类记录无历史控制动作，修订固定为零。回执存在时 `progress.report` 仅为小写 SHA-256。不要从覆盖计数推导数据有效性、绩效或交易权限。

`progress` 可另带 `frequency`、`start_date`、`end_date`、`instrument_count` 和 `source_coverage`。逐源核对所需 `required`、已验证 `verified`、`state` 和可选原因 `code`。已知来源为 `databento`、`thetadata`、`ibkr_reference`、`drive_macro`。只显示实际返回的来源，旧 IBKR 股票分区不能记为静态参考合约。总覆盖允许包含没有分源标签的旧分区。

| 阶段 | 说明 |
| --- | --- |
| `DISCOVERED`、`CHECKING_DATA` | 上游发现任务并核对所需分区。已有云端或本地数据可复用 |
| `PULLING_IBKR`、`PULLING_THETADATA`、`PULLING_DATABENTO` | 分别表示上游报告 IBKR、ThetaData 或 Databento 正在补数。核对任务版本、产品和许可，保留历史来源 |
| `PULLING_BOTH` | 多来源补数中。具体组合以同一任务的来源清单为准，缺少清单时组合未知 |
| `SYNCING_CLOUD`、`READY_FOR_COLAB`、`RUNNING_COLAB` | 核对云端上传与回读、等待执行、已开始执行。放行和回收由生产调度端负责 |
| `COMPLETED`、`BLOCKED`、`FAILED`、`CONFLICT`、`CANCELLED` | 核对回执摘要和受限原因代码。冲突按原始任务摘要定位，不重投同名任务 |
| 未识别的阶段代码 | 只按未知阶段处理，检查上下游版本。网关仅接受大写字母开头、由大写字母和下划线组成且不超过 32 位的代码 |

[本仓锁定的 Finance 版本](../openapi/finance.commit)支持 [ADR-0298](https://github.com/viramoon/finance/blob/8874ae49488b55cd4a85b77ba4891b8fcd45c24a/docs/adr/ADR-0298-three-source-l1.md) 的三源标记。美股与 ETF 由 Databento 提供，期权由 ThetaData 提供，IBKR 仅承担获准静态参考合约。网关能读该标记，实际供数还要核对总仓锁定版本和生产端授权。不得据此更换或重标旧任务输入。宏观数据由 Google Drive 单独维护。

`GET /api/v1/system/production` 从受限生产快照读取 `research` 服务和可选调度摘要。`GET /api/v1/research/capacity` 从 Finance 读取独立研究快照。主机显示运行时，研究页仍可能没有快照。遇到 `unconfigured` 先核实数据来源，不能断定主机未配置。超过 300 秒的记录只作历史参考。`available_tiers` 表示策略允许申请的档位，实时库存须另行核验。两份快照的观察时刻和每个任务的同步时刻分开核对。

下面各节只适用于已存档的日线和事件研究。Drive 任务的实验载荷和训练、验证、留出切分由研究方自行管理。

## 按版本查证

1. 读 `GET /api/v1/research/library`（仅需卡片、来源与章节/表头概览时可用轻量 `GET /api/v1/research/library/summary` 筛选）。在 v2 中按 `entry_id` 把文档或表格与 `sources` 对齐。文档 `sections` 从第一节起，节内正文按换行定位段落。原表用 `locator` 的起始行加显示行偏移，保留列名、原列标签、单位、时区、显示精度和空值定义。跨版本不能只凭行号或标题找同一条记录。
2. 用卡的 `documents` 或 `tables` 回查所含条目。核对原件修订、截止日、假设、基准、公式、反例、成本、样本切分和冻结条件。阅读状态 `historical` 代表历史记录，`awaiting_data` 需补全列明的分区，`refuted` 保留反证。独立复算与人工审核另查回执和因子目录。
3. 查历史研究时取得 `GET /api/v1/research/plans`。核对 `items[].plan` 的研究代号、版本和规范文本 SHA-256。事件任务解析 `canonical` 中的 `card_digest`，与相同研究代号和卡版本精确匹配，再核对模板、时点、成本和适用的映射。反向从报告按 `progress.report` 找记录，要求 `progress.revision == revision`，再按上述条件找当前有权阅读的卡。已变更、未授权或无卡时保留独立的脱敏计划与缺口，不展示其他版本的原文。
4. 只有 `complete` 的本次回执可引用报告。凭 `plan.digest`、适用的 `snapshot` 或固定版本输入引用和报告摘要，到评价者的私有工作区通过 Finance 工具核对实验、选择、分区与最终回执。报告文件不能从浏览器按路径读取。审批历史中的 `study:<报告摘要>` 只可关联对应的受审日线报告。按因子 ID 和固定版本查已发布的 `GET /api/v1/factors`、`GET /api/v1/factors/screener` 与评估窗口，核对数据版本与授权。通过 `GET /api/v1/research/catalog` 与 `GET /api/v1/research/lineage` 追溯固定版本 `ObjectRef` 的正向输入依赖（`forward_dependencies`）与反向消费方（`reverse_consumers`），并通过 `GET /api/v1/research/capacity` 查看只读 Colab GPU 配额与 24 小时研究节点容量状态。评价详情还须与选定的 `evaluation_id` 一致。查询与回执不符或传入 `latest` 等可变版本别名时停止展示，不沿用其他版本。

## 为真实数据确认映射

阅读 v2 允许在一张私有研究卡中增加 `study_scope`。以下为合成配置，字段不可多也不可少。用于 `prediction-audit-v1` 的训练与验证均按 UTC 决策日期数计算。增加、删除或调整映射要提升卡版本并重新发布。旧卡的自由文本保留原样。已使用闭集基准代号时，映射须与之相同。

~~~json
{
  "category": "prediction",
  "verification": "verified",
  "visibility": "recorded",
  "source_id": "anonymous.v1",
  "instrument": "SYN",
  "window_ns": "1800000000000",
  "latency_ns": "1",
  "timezone": "UTC",
  "baseline": "equal-width-v1",
  "train": 60,
  "validation": 30
}
~~~

| 模板 | 类别 | 还要查什么 |
| --- | --- | --- |
| `prediction-audit-v1` | `prediction` | 原帖、修订、期限、实际结算与自报分开。可用 `equal-width-v1` |
| `drawdown-audit-v1` | `drawdown` | 当时可得的峰值、分组与共同失效。概率比较用 `matched-probability-v1` |
| `expiry-pricing-v1` | `expiry` | 同期报价、隐波、到期日、交易日历、手续费和可成交性 |
| `intraday-direction-v1` | `intraday` | 仅半小时窗，按实际交易时段检查可见性、延迟和重叠 |
| `event-surprise-v1` | `macro` 或 `earnings` | 事前快照、同口径首报及检查点。申报接收不证明最初公布时点 |
| `decision-window-v1` | `macro` | 同序列已公布决定和真实前值，不能充当事前预期 |
| `news-window-v1` | `news` | 消息身份、目标、修订、撤回及来源检查点。候选日历只供提示 |

所有模板可选 `matched-direction-v1`。来源须为 1 至 64 位匿名代号，小写字母或数字开头，另可含点、短横线和下划线。标的为 1 至 24 位大写代号，大写字母开头，另可含数字、点和短横线。不得填真实身份或路径。资料维护者核实来源版本和标的对应关系，Web 仅校验代号和不可变映射。

`visibility=public` 按有证据的可见时刻，`recorded` 还要求当时已收录。截止点、延迟和窗口为无前导零的十进制纳秒字符串，上限为有符号 64 位最大值。截止点为正，不能晚于声明到期秒。窗口大于零且最多 366 日，延迟从零到一日。训练日数 5 至 12,000，验证日数 3 至 12,000。合成输入还有更小的日期和时长上限。按 Finance 的真实投影流程核实交易时段、冻结规则和留出分隔，不能把说明文字自动转换为时区、价格或切分参数。

## 历史声明和资料权限

* 日线 `research.v2` 限 `daily-ridge-v1` 的 19 字段。事件 `research.v3` 含 30 字段，核对映射和 `card_digest`、`as_of_ns`。计算限定 `cpu` 或 `data_local`，禁用 GPU 回退。费用 `cost_bps` 按原文核对，范围 0 至 1000 基点，最多 16 位小数，保留尾零。
* 矩阵与 GPU 历史任务 `research.v4` 上限 64 KiB，包含 `factor_mining`、`factor_correlation`、`deep_learning_factor` 与 `factor_combination_search`。所有输入 `ObjectRef` 必须固定版本与 `sha256:` 摘要。声明和原始主指标的十进制文本最多有 18 位整数和 16 位小数，保留尾零，拒绝负零。强制 `purge_bars >= label_horizon_bars` 防止跨窗口标签泄漏，拒绝 JSON 浮点、`latest` 别名和 `.pkl` 等不安全格式。
* 合成记录的 `snapshot=synthetic`。截止不早于 `1704067200000000000`，训练加验证不超过 117，窗口加至少 1 纳秒的有效延迟不超过四小时。模拟不证明历史结论或实际数据许可。
* 仅带映射的卡返回 `study_ready`。核对当前许可、有效期、资料状态、数据缺口及原表派生范围。正文、导读和重复视图仅供阅读。发布凭据和就绪标记不授予计算、同步、发布、留出或交易权限。

## 结果与退化

以下说明适用于历史 `research.v2` 至 `research.v4`。Drive 任务请按[阶段与计数](#核对-drive-任务)核对。

| 状态 | 核对与处理 |
| --- | --- |
| 无 `progress` | 没有同时符合控制流水和当前修订的有效摘要。检查同步和独立评价回写，不能套用旧报告 |
| 控制为 `active` 且 `attempt_limit=0` | 不再显示排队或运行中的旧进度。可核对预算耗尽、已完成的终评、无评分缺口、到期和冲突等诊断 |
| 控制为 `paused` | 暂停后仍可核验已经完成的报告或检查缺口。该修订尚未复核时可见 `review/unverified`。不把暂停当成恢复执行 |
| 控制为 `cancelled` | 不显示候选、完成报告、统计或无评分缺口。仍可查已核动作和独立的取消、冲突或撤权诊断。确认停止是否传播到已授权研究机，历史报告按原许可在独立工作区留存 |
| `blocked/no_score` | v3 必须有 `event_gaps`。验证阶段只统计一份相同样本，全部候选都不足滚动窗。留出阶段须有最终尝试且有效数为零。按 `exclusions` 的闭集计数补证，禁止输出绩效和结论 |
| `complete` | v2 用 `finding`，v3 用 `event_finding`，v4 用 `matrix_finding`。事件报告保留配对命中、基准、共同失效、重叠、排除、适用的概率误差和净收益，以及来源、开发、留出、代码与适用的历史检查点摘要。矩阵报告保留已完成分片、CPU 抽检/精确十进制误差、GPU/CPU 分配档位、峰值显存、计费算力单元与产出的固定版本 `emitted_refs`。有有效观察但少于滚动窗时 `score` 为空。所有统计小数保留原文，未知不补零 |
| `simulation`、`rejected`、`inconclusive`、`candidate_verified` | 前三者分别表示合成模拟、被反证和不能下定论。`candidate_verified` 仅限非合成 `research.v4` 通过全分片校验后的候选因子/组合回执，仍须经独立的研究、样本外、仅观察和可回测审批，不能从报告直接晋级或解锁实盘交易。单资产任务不产生截面 IC |
| 服务版本不支持或上游回执错误 | 查[来源提交](../openapi/finance.commit)和当前整包。保留已核历史和账本，恢复同版服务后重新查询 |

假设有效数为 `n`，两组命中数为 `a`、`b`。Web 按 34 位有效数字与就近取偶的约定，分别复算命中率。换算不回整数次数的比率不能使用。共同失效数下限为 `max(0, n - a - b)`，上限为 `n - max(a, b)`。例如八次留出有七次排除，只能有零次或一次命中，不能有 50% 命中率。若八次均排除，留出没有报告。真实事件任一适用的滚动分数或平均净收益非正，结论须为 `rejected`。否则为 `inconclusive`，仍不能据此晋级。模拟只允许 `simulation`。

### 复核费用临界值

在同一修订中，从 `plan.canonical` 取 `cost_bps` 和基准，从 `progress.event_finding` 取有效数、两种命中率、共同失效数、评分与平均净收益。按 `progress.report` 和 `code_sha256` 到获准的评价区核对原报告及计算版本。原始报价留在输入区。Web 不按显示精度重算或再次扣费，保留正负号、尾零和大写 `E` 指数。禁止把极小值展开为超过 40 位小数的定点文本，或把历史报告当成本版复算。

下面是合成盘中方向样本，费用均为 `100.0000000000000001` 基点。用有理数核对 `方向 × (出场价 − 入场价) / 入场价 − 费用 / 10000`，严格大于零才命中。每行用两次不重叠的相同观察，窗口取 2。信号做多，基准反向。表中收益按 34 位有效数字表示。

| 入场价 | 出场价 | 平均净收益 | 命中率 / 基准命中率 / 评分 |
| --- | --- | --- | --- |
| `99.9999999999999999` | `100.9999999999999999` | `1.000000000000000001000000000000000E-38` | 1 / 0 / 1 |
| `9900.0000000000000001` | `9999.0000000000000002` | `-1.010101010101010100999897969594939E-40` | 0 / 0 / 0 |
| `10000` | `10100.0000000000000001` | 精确打平 | 0 / 0 / 0 |
| `990000000000000099.9999999999999999` | `999900000000000101.0098999999999999` | `1.010101010101009998979695949392929E-54` | 1 / 0 / 1 |
| `989999999999999900.0000000000000001` | `999899999999999899.0099000000000001` | `-1.010101010101010203040506070809111E-54` | 0 / 0 / 0 |

首行对调方向后，信号命中率为 0，基准命中率为 1，评分为 −1。每行只留一次有效观察时，命中率与收益不变，评分为空。对投影报告，即使没有评分，非正平均净收益仍构成反证。撤下阅读副本后仍可核对同修订的独立摘要。取消计划后核对新的控制修订，旧结果不能挂到取消回执上。

多笔收益接近相消时，应从[各笔原始净额与入场价](https://github.com/viramoon/finance/blob/main/docs/math-index.md#事件预测和修订)求均值，最后才舍入。例见 [Finance 的三组合成价差](https://github.com/viramoon/finance/blob/main/tests/test_event_returns.py)。费用均为 `7.0000000000000001` 基点，按亏、盈、盈、亏排列，方向与基准相反。两方各命中两次，窗口为 3 的滚动评分均为 `0.3333333333333333333333333333333333`。逐笔显示值相加都为零，实际均值依次为 `1.101915831071513440342514760699997E-37`、`-3.656150094626820968512753056799472E-37` 和 `0`。投影报告只有第一组为 `inconclusive`，后两组均为 `rejected`。若评价端报告 `unresolved_mean`，须按原尝试记录核对，不得代填零或推定结论。

## 离线验证

以普通用户在独立的 Web 源码仓根运行，使用 Python 3.12 和已缓存的锁定依赖。测试只用合成材料、临时目录和本机回环端口。先跑资料与研究回归，再在同一个 shell 中任选一种方式设置联调路径。

~~~sh
set -eu
umask 077
python3 -B -m unittest discover -s tests -p 'test_research_library*.py'
cargo test --offline --locked --lib research::tests
~~~

**从源码构建**。下例假定相邻的 Finance 是 [finance.commit](../openapi/finance.commit) 指定的干净检出。若设置了 `CARGO_TARGET_DIR`，使用绝对路径。只测 Web 时执行前两行即可。

~~~sh
cargo build --offline --locked --bin web
export WEB_BIN="${CARGO_TARGET_DIR:-$PWD/target}/debug/web"
FINANCE_DIR=$(cd ../finance && pwd)
test "$(git -C "$FINANCE_DIR" rev-parse HEAD)" = "$(cat openapi/finance.commit)"
test -z "$(git -C "$FINANCE_DIR" status --porcelain)"
cargo build --offline --locked --manifest-path "$FINANCE_DIR/Cargo.toml" -p finance-api --bin finance-api
FINANCE_BIN="${CARGO_TARGET_DIR:-$FINANCE_DIR/target}/debug/finance-api"
FINANCE_PYTHON="$FINANCE_DIR/python"
~~~

**改用同版发布候选**。用下面三行替换上面的构建和赋值，先将 `CANDIDATE` 设为已核对来源的解包根目录绝对路径。`WEB_BIN` 和 `FINANCE_BIN` 分别指向两个可执行文件。`FINANCE_PYTHON` 必须是与 `finance-api` 同提交、包含 `fertile_finance` 包的源码目录。

~~~sh
export WEB_BIN="$CANDIDATE/bin/web"
FINANCE_BIN="$CANDIDATE/bin/finance-api"
FINANCE_PYTHON="$CANDIDATE/finance/python"
~~~

**启动联调**。按需运行第一条、前两条或全部三条。命令沿用上面导出的 `WEB_BIN`，不要再在命令前内联指定本地构建路径。

~~~sh
python3 -B tests/api/study_evidence.py
python3 -B tests/api/study_evidence.py --finance "$FINANCE_BIN"
python3 -B tests/api/study_evidence.py --finance "$FINANCE_BIN" --finance-python "$FINANCE_PYTHON"
~~~

另用独立测试夹具在全新的私有临时目录预置 `research.v4` 历史计划和预算下调记录，确认拒绝写请求后仍能完整回读。此命令还核对因子筛选、引用、依赖、容量和资料摘要。

~~~sh
FINANCE_BIN="$FINANCE_BIN" python3 -B tests/api/watermarks_and_research_v4.py
~~~

有同提交的干净 Finance 源码和 SDK 测试依赖时，还可用[独立发布器](../tests/api/research_publishers.py)建立九组回环 HTTP 对照。每组独占一个空目录和两个服务进程，逐项比较 Finance 与 Web 的响应。覆盖三源进度、在租分片、4,096 次试验、独立处置、挖掘和组合与训练、截面与相关矩阵、每条序列 1,500 点的评价、分块账本重放以及两组各 1,501 天的模拟归因。最后一组仅在临时环境启用账户读取，不启用执行，不连接券商。

~~~sh
python3 -B tests/api/research_projections.py --finance "$FINANCE_BIN" --repo "$FINANCE_DIR"
~~~

追加 `--only ledger` 可单独核验因子登记、账本和发布链。测试将超过 16 MiB 的合成评价保存在读取目录外，另起发布进程核对账本与授权。37 会话的验收期不能用只有两个会话的样本外窗口通过。提供足够的独立证据并完成审批后，核对目录与评价的列表、详情、原始精度和摘要。留出段仍不提供逐点序列。

Rust 回归通过生成客户端和本机上游桩核对历史回执、精确数值、Drive 同名冲突、阶段和计数。Web 单进程模式配合合成 Finance 状态桩，验证 ThetaData 补数回查、匿名与同源访问、会话过期、撤权和三个写方法均不可达。双进程模式使用[合成历史账本](../tests/api/study_history.py)在全新的私有临时目录预置七种模板和两种首报类别的历史记录，并比对 Web 的只读回查。指定 `--finance-python` 后还会分别计算八项合成模拟，逐项对照 HTTP 回执、CLI 与原报告中的声明、费用、留出统计及代码和分区摘要。撤下阅读副本后验证历史记录仍可查询，确认 Finance CLI 只提供列表查询，拒绝预览、登记和控制。旧版控制记录仅由离线夹具构造。真实计算和独立评价另见 [Finance 复算流程](https://github.com/viramoon/finance/blob/main/docs/study-evidence.md)。本机测试不使用生产凭据、真实行情或云端会话。
