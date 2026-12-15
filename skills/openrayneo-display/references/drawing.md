# 从轮廓画到完整场景

## 先找到坐标

眼镜画布宽 540、高 220，左上为原点，向右为正 x，向下为正 y。中心是 (270, 110)。左、右各留 16 像素，上、下各留 8 像素。黑色区域不发光。模板没有默认标题栏或按钮，卡片的 title 用于手机识别。

看下面的山脊。第一对坐标是起点，之后每对坐标增加一段折线。path 中的点相对于节点原点，group 再把这一组图形移到指定的位置。

```json
{"kind":"group","x":40,"y":100,"nodes":[
  {"kind":"path","x":0,"y":0,"points":[0,48,56,6,110,54,162,14,208,48],"stroke":3},
  {"kind":"circle","x":134,"y":4,"r":14},
  {"kind":"line","x":0,"y":64,"x2":208,"y2":64,"tone":"muted"}
]}
```

想把太阳移到山后，可以把圆放在折线前面，并删去落在山体内的圆弧。线框本身透明，叠放顺序不会自动遮掉后面的线。复杂曲线可以拆成短线段，一条 path 至多 64 个点。看[窗景](../examples/window.json)里的窗框、山形云冠、办公椅和天际线如何用不同疏密的折线组合。当前绘制器没有任意位图或 SVG 导入接口，照片需要先提炼轮廓。

## 让数字改变几何形状

[任务阶段](../examples/status.json)把 step 映射为横坐标。起点 24，间距 242，所以 0、1、2 对应 24、266、508。线段终点和圆心绑定同一个字段，移动时就能保持对齐。任何支持数值引用的坐标、半径或角度都能用这种方法。

[仪表例子](../examples/instrument.json)把百分比映射为圆弧角度，同时将历史样本交给 plot。固定 min、max 能让不同批次共享刻度。省略两者时曲线会随当前样本范围缩放。bars 适合离散样本，text 的 prefix 和 suffix 可以给数值加单位，when 可以按字段值切换标记。示例数据只用于演示。

```sh
uv run scripts/display.py define examples/instrument.json
uv run scripts/display.py present examples/reading.json
```

例如，仪表发布返回 rev 为 2，接下来把读数改成 91，再切到双星，最后回到更新后的仪表。执行前把两处 2 替换成仪表实际的 rev。

```sh
uv run scripts/display.py update reading 2 1 '{"level":91,"samples":[3,56,91],"state":"更新示例"}'
uv run scripts/display.py define examples/saturn.json
uv run scripts/display.py present examples/orbit.json
uv run scripts/display.py focus reading 2
```

改变数值时只发送变化的字段。改变节点结构时递增模板 version，重新 define，并让 present 引用新版本。新卡片有独立 id，同一卡片重新 present 会产生新的 rev。

## 让几张卡共存

两张卡可以引用同一份模板，也可以完全不同。用 status 找到目标 id 和 rev，再用 focus 切换，或用 close 收起。用户可以用旋钮逆时针查看上一张，顺时针查看下一张。后台更新不切换前台。没有数据支持时可以只画文字、轮廓或场景，无需估计完成率。

## 拆开四框监视面板

[监视面板](../examples/monitor.json)把同一块画布分成四个区域。仪表展示当前负载，折线保留温度变化，横条显示显存相对于容量的占比，柱形显示各次采样的功耗。它们可以拆开使用。图形都来自基本节点，rApp 中无需添加专门的显卡控件。

```sh
uv run scripts/display.py define examples/monitor.json
uv run scripts/display.py present examples/metrics.json
```

[示例输入](../examples/metrics.json)是演示数据。接入设备时先核对显存容量、温度和功耗范围，再修改模板里的比例和刻度。单次采样可以同时更新读数和曲线数组，避免新读数对应旧曲线。
