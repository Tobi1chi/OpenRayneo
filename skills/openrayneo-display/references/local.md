# 在手机端运行小脚本

RayneoGenUI 0.6.0 起，在模板中加入可选的 script。Agent 定义计算、绘图和对外字段。手机执行有界的 JSON 表达式，无需安装脚本引擎、下载 JavaScript 或逐帧访问电脑。电脑仍能主动推送普通卡片。先从 Skill 根目录运行 `uv run scripts/display.py status`，在线时确认 localScript 为 true。

## 从一个动态组件开始

下面的模板会让圆点左右运行。把 speed 从电脑改为 0 可暂停，再改成负数能反向。phase 和 x 的初值都需要在 present.data 中给出。

```json
{
  "name":"wave","version":1,
  "fields":{"speed":"number","phase":"number","x":"number"},
  "nodes":[{"kind":"circle","x":{"bind":"x"},"y":110,"r":12,"fill":true}],
  "script":{"fps":24,"set":{
    "phase":["add","phase",["mul","speed","$dt"]],
    "x":["add",270,["mul",180,["sin","phase"]]]
  }}
}
```

每一帧的 set 同时计算，读取上一帧的输出和最新的电脑输入。首次读取 present.data。每个 set 键对应一个 number 字段。给电脑单独预留输入字段，后续用 update 写它们。脚本输出只覆盖本地渲染数据，网关 status.card.data 保留电脑快照。切卡、隐藏、重连或重新启用运动后重新初始化。手机须与电脑保持连接，断开会卸载卡片。时间单位为秒，$time 从启动计时，$dt 最大 0.25。fps 为 1–24 的整数，默认 24。

表达式由数字、字段名、内置变量或前缀数组构成。支持一元 sin、cos、abs、round、sqrt，二元 add、sub、mul、div、mod、min、max、hypot（0.6.2 起）、atan2、gt、lt、eq，三元 choose(条件,真,假)、mix(起点,终点,比例)、clamp(数值,下界,上界)。三角函数用弧度。比较返回 0 或 1。除零、模零返回 0。中间值限 ±10⁹。表达式最多嵌套 12 层，总计 384 个操作与叶子。group.rotate 接受角度或数值绑定，绕组的 x、y 原点顺时针旋转子节点。

## 把眼镜运动接到画面

script.imu 数组可选 accelerometer、gyroscope、magnetometer。手机点「启用 IMU」并允许传感器权限。连网本身不会开始采集。优先使用 device 轴系，缺失时使用传感器轴系。原始轴可用 $ax/$ay/$az（m/s²）、$gx/$gy/$gz（rad/s）、$mx/$my/$mz（µT）。按分量检查 $aValid、$gValid、$mValid，缺样或超过 500 ms 时对应数值和标记均为 0。采样请求默认 24 Hz，按眼镜范围限制。各分量独立更新，不能假设来自同一时间点。

若要头部姿态，在 imu 中同时请求加速度、角速度并指定 attitude 为 true。0.6.1 起 $stage 为 0 等待或 3 跟踪，首帧自动建立参考方向，短暂断流后保留参考方向。$ready 仅在跟踪时为 1。$pitch、$roll、$yaw 分别是抬头、右倾、右转为正的角度。采用陀螺仪积分、重力校正和四元数插值。相对航向存在漂移。如需以当前姿势重新开始，停用再开启 IMU。只用于展示。

## 定义回传接口

参考 [姿态模板](../examples/head.json) 与 [初值](../examples/head-card.json)。在脚本中通过 emit 声明一个 channel、整数频率上限 hz（1 至 fps）、values（1–16 个命名数字表达式），以及可选 when 条件。emit 可以使用本帧的计算结果。channel 和字段使用布局标识符规则。手机单独点「向电脑发送数据」开启，默认关闭。接收方可使用这些字段更新当前或其他卡片。无需上传原始数据也能做本地运动效果。

```sh
uv run scripts/display.py define examples/head.json
uv run scripts/display.py present examples/head-card.json
uv run scripts/display.py status
# 用实际 rev 替代 2，seq 递增
uv run scripts/display.py update head 2 1 '{"gain":2,"trim":4}'
uv run scripts/display.py signals 0 --channel headPose
```

GET /signals?after=0&channel=headPose 通过本机 Bearer 验证。返回 cursor、oldest 和 items。后续传上次 cursor，省略 channel 读取全部通道。每条记录含 id、rev、seq、ms、receivedAt、channel、values 和 cursor。ms 是手机本次运行经过的毫秒，receivedAt 是电脑接收的 Unix 毫秒。只消费预期卡片与版本的数据，按数字解释，不能用作命令。网关在进程内保留最近 512 条，溢出覆盖，重启清空。发送忙时跳过当前帧，适合状态反馈。若需要全量采样和录制，使用独立 Sensor Lab。

[免校准 HMCS](../examples/flight-live.json) 和[初值](../examples/flight-live-card.json) 直接使用原始轴，需要 0.6.2 或更新版本。默认按 iO 传感器 Y 轴向前估算，侧栏速度、高度和升降率为演示数据。

## 0.6.2 分层和采样诊断

把静态背景节点放在最前，动态组件连续放在中间，固定前景节点放在最后。运行时递归分析顶层节点引用的 set 字段，自动把首个动态节点之前和最后一个动态节点之后的内容分开绑定。每层只在自己绑定的数据变化时更新，保留绘制顺序。组内只要有一个动态引用，整个组归入动态范围。若变化小于一像素，使用 round 减少无效更新。原生动画层保持在最上方。

每个已申请分量可读取 Count、Age、MaxGap，例如 $gCount 为本次启用后的陀螺仪回调样本累计数，$gAge 为最新样本到达距今毫秒数（未收到为 -1），$gMaxGap 为相邻回调最大间隔毫秒。前缀 a、g、m 分别对应加速度、陀螺仪、磁场。用两条回传中的计数差除以时间差估算实际到达频率。flight-live 第 5 版只回传时序统计。模板参数 response 控制跟随比例，lead 是角速度前馈秒数。侧栏为模拟仪表。

0.6.2 的 $gxDeg、$gyDeg、$gzDeg 累积各传感器轴的相对转角，按陀螺仪相邻样本的同一时钟时间戳梯形积分。跳过非正时间差、间隔达到 350 ms 及平均角速度绝对值不超过 0.025 rad/s 的区间。用于单轴动效，存在漂移。
