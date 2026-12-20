# Wire v2 接口与限制


先读 status，检查 connected、wire、templates、cards、card 和 applied。新版在线时 wire 为 2。每个任务使用独立 id；尊重其他任务的卡片。优先设计适合当前问题的画面，无需预制模板或交互按钮。相同设计只 define 一次，只有换布局才需要另一个模板版本。同名同版本内容不可变，重用时以 status 返回的模板名与版本为准。以下命令从 Skill 目录执行，示例数据使用前替换成事实。

```sh
uv run scripts/display.py status
uv run scripts/display.py define examples/status.json
uv run scripts/display.py present examples/build.json
uv run scripts/display.py present examples/connection.json
```

define 和 present 都可从标准输入读取 JSON。define 发送布局，present 填齐全部字段并置顶，保留响应的 rev 与 seq。更新无需重发布局。下例假定第一张卡的 rev 为 2，实际以响应为准。

```sh
uv run scripts/display.py update build 2 1 '{"stage":"验收完成","step":2}'
uv run scripts/display.py focus build 2
uv run scripts/display.py close build 2
```

update 只发变更字段，seq 严格递增。后台卡片不抢占前台。focus 切到指定卡，close 移除指定卡并恢复上一张。旋钮按创建顺序切换，边界停止。语音要求换卡时由 Agent 调用 focus，不依赖眼镜麦克风。刷新建议每秒一次，任务阶段变化可立即更新。检查 applied 是否匹配当前 id、rev、seq，只确认数据已应用，光学效果由用户确认。过期或超时先核对 status。网关保存至多 16 张卡、32 个模板版本；连接恢复时重放模板和当前卡，其他卡在切换时发送最新值。

## 自定义画面

布局文件为 name、version（正整数）、fields、nodes。fields 声明最多 64 个绑定，类型为 string（最多 160 个 UTF-16 单元）、number（绝对值 ≤ 10 亿）、series（2–96 个同范围数字）。present 传 id、title（1–48 单元）、template、version、data。标识符为字母开头的英文字母、数字、下划线和连字符，最长 48，避开原型属性名。布局消息上限 32768 UTF-16 单元，其他卡片消息上限 8192。可选 [本地表达式脚本](local.md)。不能执行任意 JS 或调用工具。

画布 540×220，安全区 x 16–523、y 8–211，纯黑底单绿光，按数组顺序叠画。没有固定标题或按钮。每个节点都有 kind、x、y。坐标、宽高、半径和角度可以是数字或 {"bind":"step","scale":242,"offset":24}，按字段乘系数再加偏移，默认系数 1、偏移 0。可选 tone 为 normal、muted、faint，stroke 为 2–12，when 如 {"bind":"stage","equals":"完成"}。最多 128 节点、6 层、1024 绘制预算，plot/bars 计 96，arc 76，path 64，text 8，其余 1。

- text 使用左上角和宽度 w，传静态 text 或 bind，支持 prefix、suffix、align（left/center/right）、size（18/20/22/24/26/28），单行溢出省略。多行用多个节点。
- group 内 nodes 以组的 x、y 为原点。line 的终点 x2、y2 相对同一父级。path 的 points 是相对节点的折线坐标对，2–64 个点。
- rect 用 w、h、可选圆角 r；circle 用圆心和 r。可用 fill:true 填充小图形，避免大面积发光。arc 用圆心、r、start 和 sweep，单位度，零度向右，顺时针为正。
- plot 折线、bars 柱状图使用 w、h 和 series 的 bind。可同时指定 min、max 固定刻度。

## 原生动画（rApp 0.5.2+8 起）

背景放在 nodes。需要移动的图形分成 1–4 个 layers，后者绘制在前者上方。每层含非空 nodes，和背景共享 fields、节点与绘制预算。动画由宿主处理，持续播放不发 ui.state。每层围绕画布中心 (270,110) 旋转或等比缩放，宿主页面停用时暂停。Agent 须保证运动全程留在安全区内，轨道半径加图形半径不超过 102 px。模板切换、撤卡结束当前图层，切回时重新播放。避免快速闪烁。旧版只显示静态背景。

- duration 为 500–120000 毫秒整数。rotation 为顺时针角度，范围 -360 到 360，默认 0。scale 为目标缩放，范围 0.1–2，默认 1，至少有一种变换。
- iterations 为 1–100 或 "infinite"，默认 1。alternate 控制是否往返，默认 false。easing 取 linear、easeIn、easeOut 或 easeInOut。
- 示例从 Skill 目录执行。先核对同名卡未被其他任务使用。仅在布局首次下发时 define。停止时 close orbit REV，REV 取 present 回执。

```sh
uv run scripts/display.py define examples/saturn.json
uv run scripts/display.py present examples/orbit.json
```

## 旧版与语音

旧版 mount 仍使用 1–12 个 blocks（text、metric、progress、gauge、sparkline、histogram）和 1–2 个 actions；新版也允许空数组。旧卡共享一个替换槽，按钮和翻页在新版手机上。events CURSOR 读取动作，按 id、rev 过滤，eventId 去重，按 cursor 推进。动作只是意图，副作用需另行授权。当前版本仅启用 /ui，语音入口置灰。显示样式由 Agent 定义。旋钮逆时针切到上一张，顺时针切到下一张。外部语音对话可以继续委托 Agent 显示，无需启用眼镜麦克风。
