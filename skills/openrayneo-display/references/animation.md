# 让一部分画面动起来

每个模板的 nodes 画静止背景。layers 里的每一层都可以装一组独立图形，宿主为整组应用旋转和等比缩放。只需要发一次布局和初始值。用 update 表达新的业务事实，让宿主负责两时刻之间的运动。

## 例一，画一颗卫星

下面是一层可插入 layers 的图形。它离画布中心右侧 84 像素，半径 6 像素。转过四分之一圈后，圆心从 (354,110) 移到 (270,194)。整圈用时 12 秒。

```json
{"duration":12000,"rotation":360,"iterations":"infinite","nodes":[
  {"kind":"circle","x":354,"y":110,"r":6,"fill":true}
]}
```

把 rotation 改成 -360 会反转方向。改变初始坐标可以改变轨道半径与起始相位。把小圆沿同一轨道向后排开，再依次减小半径，就能形成尾迹。完整的[星环模板](../examples/saturn.json)采用两层不同转速的卫星，静态层画出行星和山脊。

```sh
uv run scripts/display.py define examples/saturn.json
uv run scripts/display.py present examples/orbit.json
```

## 例二，云团与波纹

[窗景模板](../examples/window.json)把室内轮廓和城市留在静态层。云冠和放射线分别缩放，波纹向两侧扩张。缩放中心是 (270,110)，因此位于中心上方的轮廓放大时会向上移动。让地平线穿过中心，云柱底部就会留在原地。

```sh
uv run scripts/display.py define examples/window.json
uv run scripts/display.py present examples/view.json
```

alternate 为 true 时一程放大、下一程缩回。iterations 设整数会在最后一程停下，设为 "infinite" 则持续循环。若只想看一次扩张，把迭代设为 1。每次更改运动参数都要换模板版本，并同步修改卡片引用。旧模板可继续被其他卡使用。

## 调整与诊断

- 先看初始构图，再检查旋转和缩放的最大范围。安全区内完整圆周的半径上限是 102 像素，需计入笔画、图形本身和缩放。
- 卡片切走会移除动画层，切回重新开始。撤卡用 close 和对应的 id、rev。手机预览和镜端各自播放，相位可能有差异。
- 如果只看到背景，核对设备上的版本是否支持 layers、当前卡引用的模板版本、迭代是否已经结束。镜端动画从 rApp 0.5.2+8 开始支持。
