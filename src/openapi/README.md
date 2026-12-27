# OpenAPI 汇总与导出

[路由及模型](../lib.rs) 使用 utoipa 声明接口。`cargo run --locked -q -- export-openapi > openapi/web.openapi.json` 生成 [OpenAPI 3.1 快照](../../openapi/web.openapi.json)，无需配置、数据库或网络。日常单测比对快照，版本准备时手动运行完整服务验证，在临时目录重复导出并逐字节核对。fertile 从锁定的 web 提交更新 contracts/web.openapi.json。破坏性变更需兼容与迁移计划。WebSocket / SSE 另写协议。导出时对完全相同的常用错误响应共享 OpenAPI 组件，保留描述、响应头和响应体差异，测试会还原引用并与原契约逐项比较。生成和消费流程见[接口说明](../../docs/api.md)。
