# 配置与覆盖

从仓库根目录运行 web，或通过 WEB_CONFIG_DIR 指定配置目录。启动按 base.yaml → cloudbox.yaml / stable.yaml → 已支持的环境变量加载。FERTILE_PROFILE 默认为 cloudbox，两个 profile 都独立于交易账户和运行模式。未知的 YAML 字段、相对静态根路径、非法 IP、端口或 URL 会导致启动失败。DATABASE_URL 由部署环境注入，包含密码时使用仅服务用户可读的 secret 文件。

| 环境变量 | YAML 字段 | 默认值 |
| --- | --- | --- |
| WEB_BIND_HOST | server.bind_host | 127.0.0.1 |
| WEB_PORT | server.port | 8090 |
| WEB_STATIC_ROOT | paths.static_root | /home/box/fertile/static/current |
| DATABASE_URL | database.url | postgres://localhost/web |
| WEB_AUTO_MIGRATE | database.auto_migrate | true |
| FINANCE_BASE_URL | finance.base_url | http://127.0.0.1:8081 |
| WEB_PRODUCTION_DIR | 仅环境变量 | 空，由总仓 production 安装器设置 |
| WEB_REQUIRE_FINANCE | finance.required_for_ready | false |
| WEB_ADMIN_TOKEN_FILE | security.admin_token_file | /home/box/fertile/secrets/web.env |
| WEB_PUBLIC_ORIGIN | security.public_origin | 空，浏览器管理会话限同源 HTTP 回环地址 |
| WEB_ADMIN_SESSION_TTL_SECONDS | security.session_ttl_seconds | 3600 秒，允许 1 至 86400 |
| WEB_CREDENTIAL_DIR | credentials.directory | 空，与公钥路径成对配置 |
| WEB_CREDENTIAL_RECIPIENT_PUBLIC_KEY_FILE | credentials.recipient_public_key_file | 空，与密文目录成对配置 |
| WEB_BINANCE_PROBES_ENABLED | binance_probes_enabled | false |
| WEB_PROBE_MARKET_API | ops.connections.market_api | 默认访问 finance 的 /api/v1/market/status |
| WEB_PROBE_BROKER_API | ops.connections.broker_api | 空 |
| WEB_PROBE_GOOGLE_DRIVE | ops.connections.google_drive | false |
| WEB_PROBE_IBKR | ops.connections.ibkr | 空 |
| WEB_PROBE_THETADATA | ops.connections.thetadata | 空 |
| WEB_BACKUP_STATUS_FILE | ops.backup_status_file | 空 |
| WEB_BACKUP_RESTORE_FILE | ops.backup_restore_file | 空，需同时配置状态文件 |
| WEB_QUALITY_STATUS_FILE | ops.quality_status_file | 空 |
| WEB_STRATEGY_LAB_PYTHON | 仅主机环境 | 已安装 Finance 的专用 Python 解释器绝对路径，默认不启用 |
| FERTILE_LAB_ROOT | 仅主机环境 | 策略实验室私有数据根目录的绝对路径，须与专用解释器同时配置 |
| WEB_RESEARCH_LIBRARY_FILE | ops.research_library_file | 空，研究资料库未配置 |

YAML 还配置请求时限 server.request_timeout_ms（默认 15000）、请求体上限 server.max_body_bytes（1 MiB）、退出宽限 server.shutdown_timeout_ms（20000）。数据库连接与连接池获取时限均为 2000ms；finance 就绪探测时限 2000ms。可在 profile 文件仅写需要覆盖的键。

finance 下的连接与单次请求时限分别为 connect_timeout_ms、request_timeout_ms。cloudbox 均为 3000ms，stable 分别为 1000ms、2000ms。max_retries 为 0 到 2（默认 2），仅幂等读取重试。backoff_ms 为第一轮退避上限，默认 cloudbox 150ms、stable 100ms。circuit_failure_threshold 控制连续失败次数（cloudbox 3、stable 5），circuit_open_ms 为冷却时间（10000ms、5000ms）。这两个配置项分别应用于[行情组和研究组](../docs/api.md#finance-路由组熔断)，每组独立计数和冷却。

web 自行读取这个 0600 普通文件中的 WEB_ADMIN_TOKEN。文件缺失将关闭写权限。唯一管理员在 security.window_ms（默认 60000ms）滑动窗口内共享 security.max_requests（默认 10）次已认证写请求额度。重启后重新加载 token，并清空会话和限流状态。

配置 WEB_PUBLIC_ORIGIN 时，其值须与浏览器的 HTTPS Origin 完全相同，例如 `https://fertile.viramoon.com`，省略尾部斜杠和默认端口。未配置时，接受与请求 Host 精确匹配的 `http://127.0.0.1:<port>` 和 `http://localhost:<port>`。凭据目录与公钥须使用绝对路径。目录和 PEM 的权限以及备份要求见[运行手册](../RUNBOOK.md)。

`web-notifier` 从独立进程环境读取 SMTP 和投递策略，与 web 使用同一 `DATABASE_URL`。配置键、默认值和 SMTP 认证文件要求见[告警与邮件进程](../RUNBOOK.md#告警与邮件进程)。

策略、研究和 Drive 配置位于 `local_probes`，默认未配置。环境覆盖、工具和槽位说明见[本机探测配置](../docs/local-integration-probes.md)。

## 管理员连接检查

对行情和券商分别配置只读的健康接口。HTTPS 地址可指向外部服务，明文 HTTP 和 TCP 限回环 IP。地址不得带用户名、密码、查询参数或片段。TCP 仅填 IP 与端口。不要填写下单、撤单或其它有副作用的路径。Google Drive 开关只允许访问 Google 公布的 Drive v3 API 发现文档，无需凭据。

以下是两套 Gateway 和本机数据终端的部署示例。端口以部署实际监听值为准。只有一个 IBKR 交易端口时可仅配置该端口，避免重复测量。外部行情可以单独设置 `WEB_PROBE_MARKET_API`。

```sh
export WEB_PROBE_BROKER_API=tcp://127.0.0.1:4002
export WEB_PROBE_IBKR=tcp://127.0.0.1:4001
export WEB_PROBE_THETADATA=tcp://127.0.0.1:25503
export WEB_PROBE_GOOGLE_DRIVE=true
```

重启 web 后在系统页查看[连接结果](../docs/api.md#外部依赖连接检查)。检查从 web 主机发起。与券商或行情服务分机部署时，回环端口只代表 web 所在主机。可配置受信任的只读 HTTPS 状态接口。

## 生产机接线

总仓的 `sudo ./install.sh production` 为 Web 设置 `WEB_PRODUCTION_DIR`。要求使用服务账户所有的 0700 绝对目录，不能经过符号链接。只读取固定的 `status.json` 和 `radar.sock`。管理接口最多读取 16 KiB 快照，状态说明见[生产机状态](../docs/api.md#生产机状态)。

此模式要求 `FINANCE_BASE_URL` 使用 HTTP 回环地址和根路径。已有独立部署保持该目录为空，即可沿用原 Finance 连接。研究机不安装 Web。

## 外部日历与公告检索

常驻 Web 和 `web macro-evidence` 使用同一 `DATABASE_URL`、`WEB_OPENAI_CALENDAR_KEY_FILE`、`WEB_OPENAI_CALENDAR_MODEL` 和有效的 `WEB_OPENAI_RATE_CARD`。事件命令另需 `WEB_MACRO_EVIDENCE_ENABLED=1`。费率表可用 `cached_input_per_million_microusd` 指定缓存输入单价，省略时按普通输入单价估算。

Web 已取消月度预留，忽略旧的 `WEB_OPENAI_CALENDAR_RESERVE_MICROUSD` 和 `WEB_OPENAI_OTHER_RESERVED_MICROUSD`。`web openai-usage` 仅需 `DATABASE_URL`。[费率及本机配置](../docs/macro-evidence.md#开启前核对)

## 策略实验室

主机维护者在 Web 服务的启动环境中同时设置上述两项路径，重启服务后生效。均未设置时，已登录用户请求[策略实验室](../docs/api.md#策略实验室)会得到 503。受管主机同时拒绝需要核验审批的策略绑定预检、绑定、交接开始与完成，以及子账户启用。停发新单、降级和中止交接仍可用。只设置一项、路径相对、包含父目录跳转或与静态资源目录重叠时拒绝启动。使用可信的专用安装，限制解释器、安装目录和数据根的写入权限，禁止从上传目录运行代码。

Web 清空子进程环境，默认只传入 `FERTILE_LAB_ROOT`，在固定目录执行 `python -I -B -m fertile_finance.runtime.strategy_lab` 加白名单动作。请求和应答经标准输入输出传递。浏览器看不到解释器路径、文件路径或子进程错误文本。Finance 负责数据和实验状态的读写。维护者可在配置好的本地环境先用 `printf '{}' | "$WEB_STRATEGY_LAB_PYTHON" -I -B -m fertile_finance.runtime.strategy_lab catalog` 核对私有目录，避免将输出写入公开日志。

账户执行使用已有子账户和独立的主机授权。Web 启用账户功能后，经 `account-strategies` 读取同一私有目录下的[可选策略与账户回执](../docs/api.md#账户执行回执)，只向子进程发送空对象。该读取无需旧实验室窗口，也不申请许可。Paper 和 Live 的执行进程、路由、行情与临时许可由主机分别管理。关闭账户发单或改为仅观察后仍可读取。

历史独立窗口需要主机单独配置已核准的绑定，并运行 Finance 执行进程。Web 只读取状态、转交对已有绑定的明确确认和展示回执。内部模拟不要求账户读取权限。启动 Paper 时另须主机已设置 `FERTILE_ENABLE_ACCOUNTS=1`，Web 仅在这次启动调用中传递该开关。Finance 仍独立核对策略、账户授权、行情与风控，Web 不接收交易凭据，历史窗口不提供 Live 启动入口。关闭账户功能后仍可读旧窗口回执和停止该窗口。

需停用时分别停止执行和本机信号，回读对应状态和最后回执。停止执行不处理已有持仓或未决委托，需独立核实风险。取消两项路径变量后重启 Web 会关闭实验室入口和账户审批核验，不能据此判定主机已停止执行。
