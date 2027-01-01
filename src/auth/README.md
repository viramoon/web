# 管理员会话与产品权限

[src/auth.rs](../auth.rs) 在启动与鉴权时核对指定的 0600 普通文件中的管理员 Bearer。浏览器可在配置的 HTTPS origin 或默认允许的 HTTP 回环同源地址用 Bearer 创建默认 3600 秒的短期会话。Cookie 由浏览器持有，写请求与显式 `PUT /api/v1/admin/session` 续期均校验 Origin 与 CSRF 并滑动延长有效期，后台轮询不续期，登出、到期或令牌轮换后立即失效并清理 Cookie。会话登录和业务写入共享管理员滑动窗口，鉴权在读取请求体前执行。[接口说明](../../docs/api.md#管理会话与产品权限)

读取权限以产品为单位，`/api/v1/me/capabilities` 和读取检查共用同一规则，能力接口被动返回当前剩余会话秒数而不延长有效期。接口和运维配置见[接口说明](../../docs/api.md)和[运行手册](../../RUNBOOK.md)。
