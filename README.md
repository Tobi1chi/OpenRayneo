# RayneoGenUI · OpenRayneo

[English](README.en.md) · [Agent 展示 Skill](https://github.com/Tobi1chi/OpenRayneo/tree/main/skills/openrayneo-display) · [画图教程](skills/openrayneo-display/references/drawing.md) · [动画教程](skills/openrayneo-display/references/animation.md) · [旧版伴侣应用](Legacy/README.md)

让 Agent 把任务进展、图表和动态图形直接显示在 RayNeo iO 眼镜上。手机运行雷鸟官方 SDK 构建的 rApp，电脑运行本地网关。你可以继续同 Agent 交谈，也可以转动眼镜旋钮切换卡片。显示链路无需模型密钥或麦克风。

## 第一次使用

需要配套的雷鸟 AI 手机应用、已连接的 iO 眼镜，以及同一可信局域网里的电脑。电脑建议使用 Node.js 24.11+ 和 uv。当前为开发版，商店审核状态见 [上架准备](docs/runbook.md)。

1. 在仓库根目录安装依赖并构建。

   ```sh
   npm ci
   npm run check
   npm run build
   npx --no-install rapp verify build/RayneoGenUI.rpk --json
   ```

2. 在雷鸟 AI 的开发工具中导入 `build/RayneoGenUI.rpk`，打开应用。初次启动镜端保持空白。
3. 在电脑执行 `npm run gateway`。多网卡时在命令后加 `--` 和实际的私网 IPv4。手机首页选择「扫码连接」，核对地址与证书。配对完成后镜端显示「等待 Agent 推送」。
4. 在另一终端把本次启动的控制密钥注入环境变量 `OPENRAYNEO_KEY`。不要把密钥、二维码或含凭据的截图发送给模型。运行下面的例子，或让同机 Agent 使用 [展示 Skill](skills/openrayneo-display/SKILL.md)。

   ```sh
   cd skills/openrayneo-display
   uv run scripts/display.py status
   uv run scripts/display.py define examples/saturn.json
   uv run scripts/display.py present examples/orbit.json
   ```

双星轨道由宿主播放，电脑无需逐帧发送数据。收起时执行 `uv run scripts/display.py close orbit REV`，用发布回执中的版本号替换 REV。

## 自己设计画面

| 想做什么 | 从哪里开始 |
| --- | --- |
| 画曲线、仪表和图标 | [绘制原语与绑定](skills/openrayneo-display/references/drawing.md) |
| 让图形持续旋转或缩放 | [原生图层动画](skills/openrayneo-display/references/animation.md) |
| 独立更新多张卡、切换前台 | [调用与协议](docs/protocol.md) |
| 排查扫码和连接、准备上架 | [运行手册](docs/runbook.md) |

当前版本的语音入口置灰。相机只用于主动扫码。离线样例不会自动加载。手机可预览当前卡片，也可校准旋钮。逆时针切上一张，顺时针切下一张，按下沿用宿主默认行为。

## 两套 Skill 的分工

- [openrayneo-display](skills/openrayneo-display/) 给使用眼镜的 Agent。复制整个目录到该 Agent 的技能目录即可保留脚本、示例和教程。脚本只访问网关所在电脑的回环接口。
- 雷鸟官方 `rapp-development` 给开发 rApp 的 Agent。执行 `npx --no-install rapp agent setup --client codex` 安装与项目 SDK 匹配的 Skill 和本机 MCP 配置。商店工具另见运行手册。

[Legacy](Legacy/) 保存原版 Swift、Android、Bridge、原有 Skill、架构记录和工作流。开发旧版时从该目录进入。旧版与 rApp 使用不同的部署方式及控制接口。

[参与开发](CONTRIBUTING.md) · [安全说明](SECURITY.md) · [Apache 2.0](LICENSE)
