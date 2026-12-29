# API 集成测试

[研究联调](../../docs/studies.md#离线验证)用 `study_evidence.py` 验证单文件发布器、实际 Web 进程、受保护的跨源和会话到期行为、撤权后保留独立状态回查，以及已移除写方法返回 404 或 405。CI 使用合成 Drive 状态桩，核对只读请求次数和 ThetaData 补数摘要。指定 `--finance` 时启动独立回环服务，用[测试夹具](study_history.py)预置合成历史，确认 Finance CLI 仅允许列表查询，核对七个模板、两类首报、历史控制和 CLI 回读。附加 `--finance-python` 后使用同提交的离线研究进程，逐一核对八项合成模拟在独立评价前后的 Web 回执与报告身份。运行时只使用临时目录与合成数据。

用带有扩展合成夹具的 Finance 和同版本隔离启动器验证[策略实验室](../../docs/api.md#查阅和复跑研究)。设 `WEB_BIN` 为已构建 Web 的绝对路径，使用安装了 SDK 测试依赖的 Python 运行 `python3 -B tests/api/strategy_lab_evidence.py --finance "$FINANCE_DIR" --launcher "$CANDIDATE/fertile/scripts/strategy-lab-python"`。测试在新建临时目录中生成合成数据，经独立 Web 进程和 SDK 分别读取。[新增第二轮](strategy_lab_history.py)后，核对同一课题跨两页的摘要、两轮共 20 条各 1,500 点的增强曲线、直接回测、分钟缺口、仅观察、附表预览、模型证据与补采来源。另测仅有计算许可时直接回测和增强曲线各 1,500 点、分钟基准受限、游客和跨源拒绝、同会话撤权后重读及日志脱敏。无需账户、行情或已有实验室。

同提交的 Finance 源码可按[离线验证](../../docs/studies.md#离线验证)运行 [research_projections.py](research_projections.py)，核对九组真实 HTTP。可追加 `--only horizons` 单查多期限评价，`--only ledger` 核对固定验收期限和超大账本跨进程发布，或 `--only attribution` 核对模拟归因与时间加权收益。每组只用[程序生成的临时资料](research_publishers.py)。

另设固定版本的 `FINANCE_BIN` 并执行 `python3 -B tests/api/watermarks_and_research_v4.py`，可核对历史矩阵任务的只读回查和已下调的预算。该脚本通过离线 CLI 预置合成记录。

`cargo test --locked` 运行 Rust 单元测试与 PostgreSQL 集成测试。以普通用户运行，将用于 `initdb`、`pg_ctl`、`psql` 的 PostgreSQL bin 目录加入 PATH。数据库测试启动独占的临时 Unix socket 实例，退出时停库，覆盖空库和已初始化 schema、断开时的 live / ready、同一 web 进程恢复就绪，以及集成配置启用、失败回退、并发、审计与脱敏。

运行 `cargo test --locked --offline --lib database::tests` 验证连接回收。测试在 PostgreSQL 17 中并发阻塞 5 个写事务，取消后保持外部锁并检查后端锁和回滚。另用 Unix socket 转发器挂起 SQLx 归还连接的存活检查，核对池容量恢复。受限角色和迁移事件触发器用例检查实际会话时限。运行 `cargo test --locked --offline --test api -- notifications_worker::cancelled_reservation notifications_worker::blocked_admin_reads notifications_ingest::repeated_ingest` 验证通知领取取消后规则仍可编辑、原投递只发送一次、管理员查询恢复及事件重放幂等。邮件使用进程内替身。

`cargo test --locked --test api blog::` 以一次性 PostgreSQL 和实际 HTTP 进程验证博客迁移、空页、固定时间排序、分页、纯文本正文、草稿及计划发布的隐藏、撤下后的无缓存读取和数据库断开。文章是测试中生成的合成内容，测试还核对公开 OpenAPI 只包含读取操作。

短期会话、Cookie、Origin/CSRF、鉴权顺序及日志脱敏可以离线运行 `cargo test --locked --lib w1_http_tests`。凭据封装测试使用临时生成的 RSA 密钥，可通过 `cargo test --locked --lib credentials::tests` 单独运行。

执行 `cargo test --locked --offline --test api notifications_worker::reconnect` 验证投递结算断连。测试在独立 PostgreSQL 上让进程内邮件替身暂停，关闭持有发送锁的测试会话，再检查已确认接收、另一发送者接管、已提交结果的识别及数据库持续不可用时的尝试记录、退避和健康状态。

告警集成测试使用独立 PostgreSQL Unix socket、固定 UTC 时间和合成不透明 UUID，覆盖事件/outbox 原子性、重放去重、管理员 API、发送结果与策略。发送端用进程内替身。SMTP 参数及超时测试用临时进程替身，覆盖传输结果归类、稳定 Message-ID、凭据文件和固定模板，执行 `cargo test --locked --lib notifications::channel` 可在不启动 PostgreSQL 的情况下运行。

执行 `cargo test --locked --offline --test api notifier_startup` 验证邮件进程的安全空转。测试运行实际二进制，在私有 PostgreSQL Unix socket 中用固定 UUID 和相对数据库时钟构造待处理与遗留发送任务，比较启动前后的 outbox、尝试、延迟和健康记录。回归用例覆盖无活动 W4 版本、主槽缺收件人、备选槽与快照存储可用时的队列保留。合成 SMTP 凭据由测试现场生成的 UUID 构造，回环监听器只检测连接。测试还检查固定日志、无合成私密值回显及 SIGTERM、SIGINT 的退出码。`notifier_idles_before_reading_database_or_worker_policy` 和 `notifier_with_only_secondary_smtp_idles_before_opening_snapshot_storage` 无需 PostgreSQL 即可验证启动判定。

活动 W4 测试用 notifier 的快照代码在临时目录生成绑定，再在临时数据库标记为活动版本。移除快照目录设置与删除绑定文件分别使用独立的数据库和子进程。测试先核对只读预检的固定空转原因，再验证进程日志、退出码和队列保留。需查询数据库的用例为进程启动和只读预检各预留五秒。移除主槽后，实际二进制应连接原绑定的回环监听器，更新后的备选槽监听器应保持零连接。可单独运行 `active_smtp_route_requires_and_loads_the_bound_snapshot` 离线验证传输选择和解密，用 `cargo test --locked --offline --bin web-notifier` 验证异步预检返回空转后发布日志并等待关停。

`notifier_startup::queue` 使用同一套合成任务和两个回环中继。启动前移走候选绑定文件后，测试等待独立 W3 投递和下一条 W3 额度延迟落库，再核对候选完整记录。恢复原文件并重启后检查原中继收到第二次尝试。另一用例用注入时钟验证缺快照目录时遗留候选在第 69、70 秒的处理。`smtp_disable_committed_before_reservation_preserves_the_ordinary_job` 通过 PostgreSQL 锁确认 worker 已到达领取前的额度检查，再由另一个连接提交实际的 SMTP 停用事务。

执行 `cargo test --locked --offline --test api notifier_startup::queue::drain` 校验领取和关停的边界。用发件箱表锁、尝试写入触发器及延迟到提交的约束触发器，分别在前置检查、预留事务中和 `COMMIT` 期间阻塞实际进程。确认 PostgreSQL 阻塞位置后发 SIGTERM 或 SIGINT，在进程记录 `draining notifier` 后解除阻塞。核对发送锁、队列与尝试次数，重启后验证未提交的任务可以继续。回环监听器只接受并关闭连接。

`cargo test --locked --offline --test api runtime_loss` 覆盖运行中已经绑定及刚绑定的候选。用固定 outbox UUID、数据库时钟和 UUID 生成的 SMTP 合成凭据，在数据库确认绑定后、传输读取前移走加密文件。测试核对待定状态、尝试审计、脱敏日志和退避边界，恢复文件后观察原回环中继连接。中继只接受并关闭连接。

`cargo test --locked --offline --lib snapshot_recovery_tests` 在临时 PostgreSQL 上验证两种绑定场景的完整恢复链路。一个持续运行的 worker 使用可推进的测试时钟，核对退避到期前无连接，到期后自行重试。回环中继使用现场生成的证书接受真实 cURL 的 TLS 和 SMTP 会话，核对信封和稳定的 Message-ID，在收到正文后返回 `250`。随后检查同一 outbox 和快照 UUID 的 `accepted` 尝试、W4 测试的 `passed` 证据与 `test_passed` 审计。中继证书仅由测试构建中的 cURL 调用显式信任。

执行 `cargo test --locked --test api notifications_worker::silence` 验证主动静默。测试现场构造规则、告警和投递，使用相对于数据库测试当天的截止时间、固定的主题 UUID 和进程内 SMTP 替身。覆盖规则静默期间的记录与去重、实例作用范围、时限边界、重叠作用范围、汇总重试、管理员鉴权和静默审计。OpenAPI 路径和权限检查可用 `cargo test --locked --test api openapi_registers_private_silence_operations` 单独运行。

执行 `cargo test --locked --offline --test api notifications_worker::quiet` 验证每日邮件静默。使用固定 UTC 时钟、临时 PostgreSQL 和进程内 SMTP 替身，核对静默开始、结束前一微秒和结束时的领取结果、延迟审计与尝试时间。覆盖纽约、柏林和豪勋爵岛的重复与空缺时刻、凯西站跨午夜回拨、上海跨日窗口、关闭静默及紧急绕过。普通时段另以部署 PostgreSQL 的时区规则计算预期值，覆盖可能随时区数据版本而变化的地区。

执行 `cargo test --locked --offline --test api notifications_worker::ordering` 验证提醒和恢复等待前置告警的范围。合成数据覆盖同一主题的不同轮次、其他规则与条件、历史关联缺失或不一致、主动静默、等待替代的汇总成员与发送重试。锁测试区分数据库等待超时和跳过锁定任务，核对队首释放后的冷却延迟及投递顺序。积压用例在临时 PostgreSQL 中生成同一主题的 1,000 轮告警和恢复。测试库在写入发送尝试时从 `pg_stat_xact_user_tables` 读取当前事务对事件和发件箱表的访问量，检查一次预留不会为每条恢复重新遍历全部告警。发送端为进程内替身。

W4 的 SMTP 集成测试使用进程内主、备槽位和临时 PostgreSQL 验证候选失败、显式启用与回滚后选用的投递槽位。行情探测使用固定标的、生成的 UUID、测试时钟和随机回环端口，验证只读证据、禁用 Binance 的零请求和超时后只查原测试。备份与采集缺口测试以合成的 T2b 状态及 F3 计数写入临时目录。文件适配和 rclone 合成往返命令见[本机探测文档](../../docs/local-integration-probes.md#本地验证)。

默认 Rust 测试也执行 rclone 本机加密往返，使用 `/usr/bin/rclone` 或由 `WEB_TEST_RCLONE` 指定的绝对路径。完整行情 HTTP 测试核对落库与读回的候选证据，随后显式启用。质量发布测试运行 Web CLI，使用固定种子的 F3 替身发布合成快照，再通过进程内管理员请求验证查询。

`cargo test --locked --offline --test api market_demand_` 使用临时 PostgreSQL 和随机回环端口的 F15 替身。固定种子为 `SYN-*.XTEST`、`UNREGISTERED.XTEST` 与 2 个固定深度槽和 1 个页面槽，响应由 `subscription_demand_fixture.rs` 根据测试请求构造。测试覆盖自选去重、focus 设置和清除、跨路径串行写入、采集关闭、匿名拒绝和 finance 错误后的本地读回。上游附带合法成功正文的 `302` 和 `201` 均应返回 502，并保留本地选择。替身还验证重定向地址未收到请求。

`cargo test --locked --offline --lib quality_gaps_response_matches_exported_watermarks_schema` 从导出的 200 响应 schema 解析缺口覆盖、水位和源观测的引用，校验进程内请求返回的实际字段、空值分支和精确计数。使用固定合成快照，无需启动 PostgreSQL 或监听 socket。

W2a 的路由测试使用合成标的、临时管理员凭据和内存路由，检查匿名拒绝、禁止缓存、跨源、focus 设置与清除、共享订阅额度和超大正文。自选测试用临时 PostgreSQL 检查并发 revision、排序和持久性。WAL 测试用固定十进制、时钟与序号验证展示许可、盘口连续性、精度、接续和慢端重置。SSE 测试用内存事件与临时会话验证重连、授权丢失、游标和空窗口告警突发。

`cargo test --locked --offline --lib stalled_sse` 保留未轮询的响应体。期权流以临时 Unix 套接字提供合成 F16，核对注销和停服时的上游断开，以及旧响应仍在时全部 16 个额度的复用。运维流使用暂停时钟，检查停读与继续读取的两条连接、注销后旧数据丢弃、权限撤销、按游标复读、保活和无进展超时。

`pending_alert_query_does_not_delay_available_sse_observations` 在暂停时钟下挂起告警查询，验证已就绪的备份状态在一个轮询周期内送达。`poller_delivers_queued_backup_and_running_while_a_slow_read_continues` 使用合成作业和耗时七秒的告警读取，检查 SSE 依次交付排队、备份、运行状态，随后交付该次告警读取的结果。

`cargo test --locked --offline --lib f10c_` 用固定时钟、虚构标的和合成十进制数构造期权、深度、敞口、历史、预算及覆盖响应。回环 finance 替身核对查询转发、禁止转发身份头、显示许可和上游错误。进程内用例覆盖匿名、共享节流、边界参数、旧链的 pending、敞口未知情景的本地 503、非法情景的 400 和请求 schema，以及 3.0 事件的时间戳校验。回环用例覆盖混合版本 WAL 和投影的 502 拒绝，以及 5xx 响应的完整错误结构。完整替身测试使用随机本地端口。

`cargo test --locked --offline --lib f10d_` 用固定时钟、合成合约 ID 和精确字符串验证期权流。随机回环端口上的 finance 替身核对两条专用路径和旧入口的窗口、分页、错误及响应原样转发。`f10d_verification_fixtures_match_contract_and_pagination` 在进程内用生成的 F10d 模型校验核验样本，覆盖条件解释对象、正常续页及超大偏移返回空页。其他进程内用例覆盖共享授权与节流、兼容错误、产品许可和 OpenAPI。所有数据来自测试代码中的确定性字面量。

`cargo test --locked --offline --lib w17_` 验证两组熔断的 profile 默认值，以及期权故障后的回测与策略可达性。默认值用例推进暂停的单调时钟，验证 cloudbox 和 stable 的两组熔断器在冷却到期前 1 ms 仍拒绝请求，在到期时只放行一次半开试探，并在试探成功后关闭。进程内用例用合成响应验证双向隔离和期权流建立短路。HTTP 用例的 finance 替身使用随机回环端口，以固定合成 ID `42`、标的 `SYN-A.XTEST` 和策略 fixture 构造响应。用例核对期权重试次数、同组行情短路、回测和策略的实际转发，以及两次成功转发后行情组仍保持熔断。

`cargo test --locked --offline --lib optional_market_source` 在同一网关上连续读取未接入的 F10c、F10d 接口，再验证行情产品目录仍可访问。暂停时钟的测试按 cloudbox 和 stable 默认配置计数。每次明确的读源未接入响应只调用一次 finance，连续 3 次或 5 次共调用 3 次或 5 次。一般 503 每次仍调用 3 次，达到熔断阈值时共调用 9 次或 15 次。测试还覆盖两类响应交错、半开恢复、错误状态或正文不符及普通行情读取。

另执行 `cargo test --locked --offline --lib public_openapi_preserves_f1_composition_and_declares_restricted_reads`，核对旧 WAL 和投影的响应引用，以及 `Event`、`Message`、`SchemaVersion` 与基线 OpenAPI 的哈希。

`cargo test --lib --locked websocket_` 的端到端用例使用两个随机回环端口运行 WebSocket 客户端、web 路由和合成 finance 替身，验证 101 升级、许可拒绝、注销后重连、额度占满、释放和慢端重置。fixture 用固定 F1 记录和临时管理员会话，finance 替身检查浏览器认证头和 Cookie 留在 web。`websocket_wire_handshake_rejects_unauthenticated_and_cross_origin_clients` 还通过进程内双向流发送真实握手请求，验证匿名和跨源请求在升级前分别收到 401 和 403，无需监听 socket。

执行 `cargo test --lib --locked research::tests` 检查 W2b。测试从固定 YAML、UTC 日期、版本、十进制文本和临时随机管理员凭据构造合成请求与报告。选版桩用策略 ID 和版本读取预览，覆盖同一文件的计划一致性、两个不同版本和未登记引用。回环测试还覆盖行列错误、幂等键恢复、旧深链、因子精度和身份边界。路由限额、深链、生成模型、匿名游标及 OpenAPI 引用也有无需 socket 的测试。代理隔离测试在子进程中显式配置临时回环代理并验证 finance 直连。

执行 `cargo test --lib --locked backtests::` 验证 F14 公开分页。合成队列覆盖两个公开作业之间的 301 条私有作业、1,000 条私有前缀，以及最长 10,000 条私有尾段。在固定上游延迟 520 ms 的暂停时钟下，相同公开页始终只读一次。测试还覆盖不合规上游游标、读取失败后的续页、负数输入、跨读者继续分页，以及 `2^52`、`2^53+1` 和 `i64::MAX`。HTTP 替身核对公开请求及续页都传 `visibility=legacy`，管理员读取完整队列。research 回环用例另以这三个 ID 验证提交超时、按键找回、原键重交、详情以及管理员和匿名读取。

从仓库根目录构建并运行三个本地 HTTP 验证脚本。WEB_BIN 指向本次构建产物，PATH 包含 PostgreSQL 工具。

    cargo build --locked --bin web
    export WEB_BIN="$PWD/target/debug/web"
    python3 -B tests/api/core_http.py
    python3 -B tests/api/finance_resilience.py
    python3 -B tests/api/finance_writes.py
    python3 -B -m unittest discover -s tests/api -p test_http_isolation.py -v

三个脚本使用随机回环端口上的合成 finance 桩、临时静态目录和显式构造的 web 子进程环境。测试客户端直连回环地址，禁用系统代理和 HTTP 重定向。状态与优雅退出用例自行初始化仅监听临时 Unix socket 的 PostgreSQL，迁移后验证状态与退化、请求 ID、深链接、缓存、错误路由及 SIGTERM 在途请求完成，退出时停止实例。另外两个脚本用临时目录内不存在的 Unix socket 路径测试无数据库场景。写权限脚本只使用临时生成的令牌文件，其他 HTTP 脚本将令牌文件指向临时目录内的缺失路径。运行这些脚本只需提供构建产物和工具路径，DATABASE_URL、代理和部署配置都由脚本隔离。

配套设置 `WEB_BIN` 与 `FINANCE_BIN` 指向当前构建的绝对路径，运行 `python3 -B tests/api/subaccounts_finance.py`。在临时 PostgreSQL、Finance 隔离账本与本机回环端口核对账户开关的四种组合、合法空列表、未成交信号和合成 Paper 确认。另核对跨会话交接及两个不同请求并发争用同一绑定修订号时仅一项成功。不连接券商。网关异常响应和超时另用 `python3 -B tests/api/subaccounts_and_fence.py` 验证。

`python3 -B tests/api/subaccounts_recovery.py` 仅使用临时 PostgreSQL 和本地假上游，验证并发同键、外层取消、写入终态失败、确认变化和部分绑定时的原回执恢复。

在与当前 Finance 版本匹配的 Python 环境中，保留上述两个二进制路径并运行以下离线联测。使用 Finance 的 `AccountWorker` 合成夹具和同一发布目录下的主机启动器，启动器所用的运行环境也应来自同一版 Finance。测试复用真实 Web HTTP、临时 PostgreSQL、Finance 私有账本和账户执行循环，使用合成时钟、行情、授权和券商替身。覆盖 Web HTTP 回测、空账户选用、预检和绑定、异通道同一策略、同版本不同摘要的交接和换回、过期确认、重复启动、独立止损和撤销。在两边成交与单边止损后，回读各自的股票持仓、股数单位、乘数及可用估值。分别核对全成、部分成交后撤销和零成交撤销的方向、数量、时间与下一次观察，验证旧修订的最近委托不会随换绑继承。不会启动真实主机或连接券商。

```sh
python3 -B tests/api/account_strategies.py --finance "$RELEASE/finance" \
  --launcher "$RELEASE/fertile/scripts/strategy-lab-python"
```
