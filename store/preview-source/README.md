# 复现 HUD 预览

在 [上架材料说明](../README.md#准备官方工具) 中准备 `@rayneo/rapp-skills@1.0.0`。在 macOS 安装 Node 24.11+、npm、uv 和 trash，留出本机端口 4173。从仓库根目录执行：

```sh
bash store/preview-source/capture.sh
```

脚本在临时目录复制官方预览工程、`src/layout.ts` 和 Agent Skill 示例，用 Playwright 1.58.2 的 Chromium 和官方 `npm run capture` 导出中英文 HUD。完成后覆盖 `store/preview-frames/{zh,en}/` 的三张 PNG。也可传入另一个输出目录，先人工比对。手机脚手架画面不进入交付物。确认后执行 `uv run store/export.py fuse` 重新融合详情图。

| 文件 | 模板 / 示例 |
| --- | --- |
| build.png | status / build |
| monitor.png | monitor / metrics（四框显卡监视，显存量程 16 GB，温度 48–72 °C，功耗 80–250 W） |
| window.png | window / view（窗景，云团首次展开至峰值的 4.4 秒处） |

这是官方预览工具生成的透明画面。数据来自仓库示例，英文文案在入口文件里翻译。窗景的三个动画层使用各自的周期，浏览器按 CSS 缓动近似宿主变换。浏览器使用本地字体近似宿主排版，字体和光学效果仍需实机确认。
