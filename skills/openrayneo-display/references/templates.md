# 把满意的画面留给下次使用

## 保存一组可复用的文件

选一个用户能记住的场景名，例如「商务登机牌」。在用户项目的持久目录保存布局文件、独立的卡片示例和一份简短说明。记录模板名、版本、适用场景、可变字段、动画参数和常改区域。可以把文件路径和用户给的别名写入项目的场景索引，便于下次按名字查找。

保存原始 define 布局，包括 fields、nodes、layers 和 script。卡片示例保留 template、version、id、title 和完整的 data 初值。使用模拟数据，移除真实行程、配对凭据和实时传感器记录。用户私有模板默认留在本地。

网关的 status 只列模板名和版本，当前卡片快照也不含绘图节点。用生成时的布局源文件保存，不能只存截图或状态回执。如果只剩截图，可根据截图重画并标明是重建版。

## 示例 · 商务登机牌

[布局与动画](../examples/boarding.json) · [模拟行程](../examples/boarding-card.json)

动画版需要 0.6.0 及以上的 rApp 和配套网关。若 status 中没有 localScript 或其值为 false，可复制布局并删除顶层 script，保留 plane 初值显示静态飞机。静态副本请另取模板名并同步修改卡片的 template。固定部分是航线、分隔线、登机口边框和文字标签。航班、机场、时间、座位、分组和登机状态绑定到数据。末尾的飞机路径单独绑定 plane，手机脚本以每秒 12 次的目标节奏计算位置。保存脚本和初值即可复用动画，不用保存逐帧坐标。

从 Skill 目录运行。先查当前卡片和模板，确认示例 ID 可用。网关已经有相同模板和版本时可以跳过 define。网关重启后从文件重新注册。

```sh
uv run scripts/display.py status
uv run scripts/display.py define examples/boarding.json
uv run scripts/display.py present examples/boarding-card.json
```

同一行程改座位或登机状态，用实际 rev 和下一个 seq 发送差量。下例假设 rev 为 9，当前 seq 为 0。

```sh
uv run scripts/display.py update boarding 9 1 '{"seat":"08C","status":"即将登机"}'
```

新行程复制卡片示例，替换数据和标题，再 present。原卡仍需保留时使用新 ID。前台显示检查 applied 的 id、rev、seq，另行确认光学效果。

## 只重画登机口

这版 B12 是手绘字形。若用户说「改成 C08，其他别动」，复制布局，修改右侧约 x=398–501、y=60–111 内的四个字形节点。原版按零起点计是 nodes[47] 至 nodes[50]。保留外框、分隔线、状态文字和飞机动画。同步改卡片标题中的登机口，避免图文不一致。

同名同版本布局不可变。给副本递增 version，同步卡片版本，再 define 和 present。局部重绘指只编辑这些节点，传输仍需发送完整新版布局，重新展示会重启动画。若登机口经常变化，可再做一个绑定文字字段的版本。保存原版以便随时恢复。
