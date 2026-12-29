# 站点 watchdog 候选实现

这份脚本独立守护 Node 站点和两条 Cloudflare 隧道。Ruler 负责后续部署和回滚。仓库提供候选脚本、配置模板和隔离测试。[需求与现网背景](https://github.com/viramoon/web/issues/8)

| 文件 | 用途 |
| --- | --- |
| [watchdog.py](watchdog.py) | 配置校验、独占运行、探测决策、恢复预算和本地事件 |
| [watchdog_host.py](watchdog_host.py) | Linux 进程身份核对、HTTP 探测和有界拉起 |
| [watchdog_notify.py](watchdog_notify.py) | 默认关闭的 HTTPS 投递和持久限流 |
| [config.example.json](config.example.json) | 带占位命令的候选配置 |
| [test_site_watchdog.py](../../tests/test_site_watchdog.py) | 用临时 SQLite、进程目录和替身验证行为 |
| [test_site_watchdog_notify.py](../../tests/test_site_watchdog_notify.py) | 用临时凭据和传输替身验证投递 |

## 探测与恢复规则

| 项目 | 现网背景记录 | 候选行为 |
| --- | --- | --- |
| Node | 查进程存在 | 查进程身份和 `http://127.0.0.1:8080/healthz` |
| QUIC 与 HTTP2 | 查进程及 metrics `/ready` | 分别查进程身份和 `127.0.0.1:20241/ready`、`127.0.0.1:20242/ready` |
| 两个公网入口 | `status.sh` 可人工查询 | 分别查 `https://viramoon.com/healthz` 和 `https://www.viramoon.com/healthz` |
| 调整恢复 | 就绪连接不足时很快拉起 | 只拉起确认缺失的实例，每次只操作一个实例。HTTP 故障独立记账 |
| 事件 | 循环与通知去重欠缺 | 状态变化、恢复尝试和故障生命周期记录在私有 SQLite |

检查仅把 HTTP 2xx 视为健康。单个 HTTP 请求带超时，保持 TLS 验证，直接连接目标，禁用 curl 用户配置和重定向。公网失败独立形成本地事件。进程身份明确缺失、对应的本地端口没有成功建连，而且拉起前二次核对仍缺失时，脚本才尝试恢复。存活但 HTTP 失败、端口已占用或身份无法确认时继续探测。公网抖动本身不触发进程操作。

候选阈值可以在 JSON 中按秒或次数配置。以下数值用于本仓库测试，实际运维值由 Ruler 采纳时确认。

| 配置 | 候选值 | 行为 |
| --- | ---: | --- |
| `interval_seconds` | 15 | 每轮处理结束后等候的秒数 |
| `http_timeout_seconds` | 3 | curl 请求的总时限，外层进程另预留 1 秒 |
| `startup_timeout_seconds` | 5 | 脱离式启动辅助进程的时限，下一轮重新探测实际进程 |
| `failure_seconds` | 300 | 同一目标持续采样失败达到此时长才落盘 `failure` |
| `recovery_seconds` | 30 | 已升级故障连续采样健康达到此时长才落盘 `recovery` |
| `restart_window_seconds` | 600 | 每个实例的独立滚动预算窗口 |
| `restart_limit` | 3 | 同一实例一个窗口最多预约的拉起次数 |
| `restart_stagger_seconds` | 15 | 全部实例共用的最短拉起间隔 |

短暂恢复后再次失败仍属于同一个故障周期。探测无法判断时记录 `unknown` 并重计连续时长。采样中断超过一整轮探测的最大预留时间也会重计，既有故障继续等待稳定恢复。达到升级门槛时若刚预约了首次相关恢复，则等后续采样确认失败。最后一次本地 HTTP 和进程复查结束后，按当时的时钟重新核查滚动预算与全局间隔。预算预约先落盘再启动，守护重启会保留预算和去重状态。预算耗尽时继续健康检查，直到滚动窗口释放名额。

## 配置与隔离验证

运行需要 Linux `/proc`、Python 3.12 和 `curl`。Node、QUIC 和 HTTP2 各配置一个 `executable`、一组 `argv` 和一个 `cwd`。`executable` 填绝对真实执行路径，`argv` 填实际进程完整参数向量（含第一个参数），`cwd` 填实际工作目录，可相对 `root`。执行路径和工作目录以 `/proc` 返回的真实路径为准。同一个运行账户下发现同路径同目录但参数未知的进程时，脚本会记录 `unknown`，保留该进程。用原来的运行账户和同一个 PID 命名空间。模板根目录是 `/home/box/projects/viramoon`，命令项是占位值。隧道命令引用已安装的文件，凭据留在既有私有配置中，避免进入候选 JSON、进程参数或仓库。

在仓库根运行以下命令。`check` 只解析配置；测试用合成进程清单和探针结果。

```sh
python3 -B ops/site-watchdog/watchdog.py check ops/site-watchdog/config.example.json
python3 -B -m unittest discover -s tests -p 'test_site_watchdog*.py' -v
```

## 交接和回滚

1. Ruler 在获批的维护窗口把候选文件复制到独立目录，按实际站点命令制作运行配置，使用 `check` 校验语法。保留原脚本、现有隧道配置和运行账户。确认三个进程的执行路径、完整参数及工作目录均与配置吻合。
2. 为候选选择独占状态目录。父目录先由运行账户准备，状态目录由守护以 `0700` 创建或验权，锁和数据库权限为 `0600`。守护运行期间独占其 `watchdog.lock`。原有 `start.sh` 若未遵守同一把锁，交接期间暂停独立手工启动；候选与原 watchdog 串行启用。
3. 先停止原 watchdog，保留 Node 和两条隧道运行。由 Ruler 在站点运行账户下启动候选，再以 `events` 检查八个状态通道、故障事件和拉起计数。出现 `unknown` 或意外拉起预约时先核对进程身份。下面命令中的路径由 Ruler 选择。

   ```sh
   python3 -B /path/to/candidate/watchdog.py run /path/to/private/site.json /path/to/private/state
   python3 -B /path/to/candidate/watchdog.py events /path/to/private/state --limit 50
   ```

4. 回滚时先停止候选并确认锁释放，然后按原站点流程恢复原 watchdog，保留现有业务进程和候选状态目录。随后核对 Node、两条隧道和两个公网入口的健康；如需重新启用候选，沿用同一个状态目录可继续预算和事件去重。

`events` 按记录顺序输出 JSON 行，含采样时间和记录 ID。`status` 只记录变化。`restart_attempt` 与 `restart_result` 是有预算约束的运维记录。`failure` 与 `recovery` 初始标记 `delivery=undelivered` 供 Ruler 交接。输出固定的目标、状态和事件字段。配置内容、探针响应、启动命令和子进程输出留在运行边界内。

## 可选投递和告警交接

模板默认落盘，显式配置 `notifications` 才开启通用 HTTPS POST。Ruler 需先根据官方文档和面板核实接收方认证与负载约定。以下是仓库候选设置。

```json
{
  "notifications": {
    "credentials_file": "/path/to/private/alerts.env",
    "timeout_seconds": 5,
    "retry_seconds": 60,
    "minimum_interval_seconds": 15,
    "attempt_limit": 3
  }
}
```

凭据文件由运行账户持有。脚本只读取属主匹配、权限为 `0600` 的普通文件，并拒绝符号链接。候选键 `ALERT_WEBHOOK_URL` 填 HTTPS 目标，`ALERT_AUTHORIZATION` 填接收方给出的完整头值。解析保留认证值的全部空白，并拒绝头控制字符和未知键。目标缺失、不可读或校验失败时保留本地 `undelivered`，不消耗投递次数。目标 URL、认证头及响应正文不会写入 SQLite、事件输出或日志。

投递验证 TLS，遇到 HTTP 重定向即拒绝该次投递。HTTP 2xx 记为 `delivered`。请求尚未发送的连接失败以及明确返回的 HTTP 429 或 5xx 进入有界重试；默认每个事件间隔 60 秒且最多尝试 3 次，任意两次投递间隔至少 15 秒。其他 HTTP 状态保留未投递记录及拒绝原因枚举。若 POST 发起后失去响应、投递辅助进程超时或守护在预约后退出，事件保留 `unconfirmed`，由 Ruler 用事件 ID 核对接收侧。SQLite 持久化预算与投递结果，同一目标按故障、恢复的入队顺序处理，同一条确认成功的事件只投递一次。

上线前用替身核对 `undelivered`、完整认证头、限流和一次性恢复记录，再由 Ruler 验收真实告警链路。AI 巡检频率由 Ruler 在告警验收后处理。
