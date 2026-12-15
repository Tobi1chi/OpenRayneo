---
name: openrayneo-display
description: 为已配对的雷鸟 iO 眼镜绘制图形、显示任务数据或播放原生分层动画。当用户要求把内容投到眼镜、切换画面或授权 Agent 主动跟进任务时使用。
---

# 在眼镜上画一幅图

画面由两部分组成。模板描述图形、位置和可变字段，卡片给这些字段填值。Agent 可以直接为眼前的问题设计新模板。例子里的主题、布局、标题和顺序都可以换。

## 先看这块屏幕

在网关所在电脑，从本 Skill 目录运行以下命令。网关密钥通过本机环境变量 `OPENRAYNEO_KEY` 注入，不写入模板、日志或对话。

```sh
uv run scripts/display.py status
```

`connected` 为真且 `wire` 为 2 时可实时显示。查看 `cards` 和 `templates`，选用自己的卡片 ID，避免替换别人的任务。离线时网关可以缓存卡片，待重新配对后显示。只展示用户要求或已授权跟踪的内容。

## 试着画一个会动的点

以下例子用一条线和一个圆演示数据绑定。也可以直接传文件。第一次定义模板后，同一布局无需重复发送。

```sh
uv run scripts/display.py define - <<'JSON'
{"name":"position","version":1,"fields":{"x":"number"},"nodes":[
  {"kind":"line","x":60,"y":110,"x2":480,"y2":110,"tone":"muted"},
  {"kind":"circle","x":{"bind":"x"},"y":110,"r":10,"fill":true}
]}
JSON
uv run scripts/display.py present - <<'JSON'
{"id":"point","title":"位置演示","template":"position","version":1,"data":{"x":100}}
JSON
```

记下 present 返回的 rev。假设它是 2，把横坐标换成 340 就会看到圆向右移动。每次更新沿用 rev，递增 seq。要做连续运动，可以用下面的原生动画教程。

```sh
uv run scripts/display.py update point 2 1 '{"x":340}'
uv run scripts/display.py status
uv run scripts/display.py close point 2
```

用实际 rev 替换示例里的 2。前台卡的 `applied` 匹配 id、rev、seq 时，rApp 已应用该次数据。是否清晰、流畅还要看镜上效果。

## 按问题选读

- [从轮廓画到完整场景](references/drawing.md) 讲坐标、折线、分组、图表和条件显示。
- [让一部分画面动起来](references/animation.md) 拆解卫星绕行和窗景扩张，解释怎样改速度、循环、叠放与切卡。
- [接口与限制](references/wire.md) 列出 CLI、数据类型、预算、回执、断线恢复和旧卡片兼容。
