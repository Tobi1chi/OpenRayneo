# OpenRayneo 显示协议

[Agent 调用和字段表](../skills/openrayneo-display/references/wire.md) · [绘图](../skills/openrayneo-display/references/drawing.md) · [动画](../skills/openrayneo-display/references/animation.md)

## 一张卡片经过哪些地方

1. Agent 调用展示脚本。它只访问本机 HTTP 127.0.0.1:8769，使用环境里的 Bearer 密钥。GET /status 返回连接、模板、卡片和回执，POST /ui 接收变更，GET /events?after=游标 读取兼容卡片事件。
2. 手机扫码获取 WSS 端点、证书指纹和短期配对令牌，主动连接电脑 7443 /ui。hello 声明 wire 为 2。单个网关仅保留一个活跃客户端。ready 之后重放模板和前台快照。
3. ui.define 注册名称、版本及不可变布局。ui.present 按名称和版本填入 data，分配新 rev 并置顶。ui.state 使用 id、rev 和递增的 seq 合并字段。前台变化发送差量，后台只更新快照。
4. ui.focus 切换到指定卡片。ui.turn 按创建顺序切卡，边界停止。ui.unmount 移除指定版本并恢复上一张。卡片首次显示及切回时从模板重建动画层，动画过程中无需 Agent 逐帧发送。
5. ui.applied 对应前台 id、rev、seq 的数据应用状态。发生断线或切换时重新核对。真实可见性、帧率及用户是否看清需要单独确认。

## 缓存与兼容

模板保存在网关进程和手机配对会话里。卡片数据由网关持有，重启丢失。网络中断后重新扫码。旧版 ui.mount 共享一个兼容槽，按钮移到手机。ui.action 以 eventId 去重，ui.ack 只确认网关收件，五秒超时后先核对状态。

显示端只有声明式数据和图形。音频服务保留独立源码，当前 rApp 关闭入口。旧版 Bridge 的 HTTP 路由和拓扑见 [Legacy](../Legacy/docs/protocol.md)。
