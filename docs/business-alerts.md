# 业务告警

在 web 的本地配置中启用 `business_alerts`，再通过管理员通知规则 API 创建启用的同名条件规则。通知设置页可以调整已创建的规则。采样、触发和恢复复用告警事务、Web 确认、规则和实例静默、冷却、outbox 与邮件审计。规则仍控制级别、邮件开关和最少命中次数。回测完成、价格越过阈值和单笔权利金属于离散事件，单次即可告警时使用最少命中次数 1。已创建的旧 `market_anomaly` 规则可接收配置中的短时涨跌和放量。若同时启用较细条件规则，同一观测可能分别进入两条规则。

所有生产者默认关闭。以下为合成配置示例，配置不包含凭据。部署侧按被授权的实际数据源和标的填写。

```yaml
business_alerts:
  backtests_created_after: '2026-05-01T00:00:00Z'
  market:
    - source: synthetic
      product: test
      instrument: TEST.SYNTH
      channel: bars-1m
      bar_seconds: 60
      above: '101.000000000000000001'
      below: '99.00'
      move_basis_points: 100
      volume_multiple: 3
  premiums:
    - con_id: 1
      minimum: '100000.00'
      source:
        kind: observation
        lookback_seconds: 300
  exposure:
    - underlying: TEST.SYNTH
```

- `backtest_completed` 只读 finance 的作业列表和详情，记录所配 UTC 起点及之后创建并成功的作业。若作业在本轮轮询开始后创建，通知器保留其 ID，继续读取后续作业，在轮询时间达到创建时间后复查。告警时间取确认成功的那一轮。重启后重新分页，既有作业告警按不透明作业键去重。
- `price_breakout` 和 `price_breakdown` 比较同一分区相邻的已提交收盘柱。价格回到阈值边界时恢复。`rapid_price_move` 比较相邻收盘价，单位为基点。`volume_spike` 比较同一口径的非零前柱量，配置整数倍数。缺少相邻柱、零分母、超出时效、未验证 WAL 或无许可时保留未知。WAL 因字节上限返回短页时，下一轮从实际读到的末条记录之后继续。重启从最近一页开始，长时间离线的大量历史数据不会补发。
- `option_premium_spike` 可读取 `observation` 来源的实时累计放量估算值。这个金额是样本估计，结论仍待核验。若已生成所需的 W9 历史核验，可改用 `source: { kind: verification, start: '2026-05-01T12:00:00Z', end: '2026-05-01T12:05:00Z' }`，必须与现有报告的整秒窗口完全匹配，只纳入状态仍有效的逐笔权利金。读取不触发券商历史请求。缺少估算、核验证据或授权时保持无信号。
- `gamma_flip_touch`、`call_wall_touch` 和 `put_wall_touch` 读取现有 W8 期权敞口的多 Call 空 Put 情景，使用完整覆盖下的换号区间、最大正 Gamma 墙和最大负 Gamma 墙。精确命中区间或穿越未变化的区间才触发，使用报告的现价时效。无报告、缺覆盖、过期或未评估的值保留未知。

行情、期权观察、核验及敞口都要求来源明确允许展示和非展示衍生处理，WAL 还须允许本地记录。当前 finance 的 W8 敞口默认仅许可私有展示，未授权衍生告警时保持关闭。期权观察及核验是否可用由对应产品许可、合同覆盖和已取得的证据决定。邮件和持久化告警只带条件、时间、状态与不透明键，不含价格、数量、金额、行情正文、账户或策略参数。

finance 的私有 `/api/v1/decisions/signals` 允许发布离线或实时决策记录，其响应未标明运行模式。当前无法确认读取的是实时输出，策略实时决策告警未接入。
