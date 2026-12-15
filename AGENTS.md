# OpenRayneo rApp

- 根目录是官方 SDK 的 rApp、网关及展示 Skill。旧版位于 Legacy，旧架构图和 Legacy/AGENTS.md 只适用于旧版。迁移及后续更新均保留 Git 历史和本地未提交内容。
- 依赖按 package-lock.json 锁定。开发 rApp 使用项目 SDK 的 rapp-development Skill。用户端 Agent 参考 skills/openrayneo-display，不预设固定版式。协议变化同时更新网关、rApp、Skill、示例和相关文档，保持两份 display.py 一致。
- 本地 Python 使用 uv run，删除使用 trash。未经用户要求不加 CI 或常驻测试。沿用现有检查，问题复现后才增加临时诊断并在阶段结束时清理。
- 程序修改交付前做独立代码审查，浏览器和电脑 UI 操作委派子代理。不要提交任何私钥、本机凭据、配对信息或含本机路径的 MCP 配置。
- 显示由 Agent 主动调用，语音独立且当前入口关闭。光学效果、应用回执、宿主预览与商店状态分别记录。
