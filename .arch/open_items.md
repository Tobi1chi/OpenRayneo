<!-- arch-grower：本文件由 .arch/records.json 生成，请勿手改；用 arch verify / open / rescope / legacy 等命令维护 -->
# 待办项 (Open Items)

## 未关闭

- [OI-01] 接入前按官方文档核实 gpt-realtime-translate、Qwen3.8-LiveTranslate、gpt-live 的接口、模型ID、区域端点与价格（目前多来自二手报道）。
  - 作用域：live_provider_adapter · 调研 · 代理处理 · 卡开发 · 登记：2026-11-22
- [OI-02] gpt-live 委派后端Agent的具体接口形态，以及如何桥接到本机Agent（DSH会话身份）。
  - 作用域：live_voice_conversation · 调研 · 代理处理 · 卡开发 · 登记：2026-11-22
- [OI-03] 在眼镜菜单里自行打开“实时提示”时，眼镜会不会向主机上报0x17消息（决定能否从眼镜一键开启实时对话）。
  - 作用域：live_voice_entry · 真机实测 · 用户处理 · 登记：2026-11-22
- [OI-04] Android能否同时让耳机（媒体A2DP）和内置扬声器各播一路音频（各厂商音频策略）。
  - 作用域：interpretation_audio_route · 真机实测 · 用户处理 · 登记：2026-11-22
- [OI-05] 眼镜SPP双路音频上行与耳机A2DP播放在同一手机蓝牙上同时跑，是否卡顿或断流。
  - 作用域：interpretation_audio_route · 真机实测 · 用户处理 · 登记：2026-11-22
- [OI-06] 官方App的rayneo.venus.app链接能否直接打开导航页；未确认前跳转只打开首页。
  - 作用域：glasses_native_navigation · 调研 · 代理处理 · 登记：2026-11-22
- [OI-07] Mac录音资料库里真实手机副本的同步与原音按需拉取，待实机验收。
  - 作用域：mac_review_workspace · 真机实测 · 用户处理 · 登记：2026-11-22
- [OI-08] Android装新包后，默认声纹门槛0.50的识别效果实测。
  - 作用域：speaker_channel_policy · 真机实测 · 用户处理 · 登记：2026-11-22
- [OI-09] 实时跨句聚类把单一外放AI声音拆成多个标签（0.6→4个；0.45或质心0.5→2个），参数要不要改；11-16录音的A／B／C误分组在弱声条件下是否复现。
  - 作用域：speaker_channel_policy · 调研 · 代理处理 · 登记：2026-11-22
- [OI-10] 干净人声不足0.8秒的短句没有嵌入、显示“未知”，是否需要处理。
  - 作用域：speaker_channel_policy · 调研 · 代理处理 · 登记：2026-11-22
- [OI-11] 缺同麦克风、同性别异人的真实样本，无法确定异人得分上限（现有负例只有公开样本3人）。
  - 作用域：speaker_channel_policy · 真机实测 · 用户处理 · 登记：2026-11-22
- [OI-12] Android原生离线录音导入、全天后台存活与耗电，仍待端侧验收。
  - 作用域：audio_capture_and_summary · 真机实测 · 用户处理 · 登记：2026-11-22
- [OI-13] companion_task_boundary 三个子节点（内建能力边界、任务生命周期、结果获取）的实现程度待核对：API里未见任务类接口，节点状态暂未标注。
  - 作用域：companion_task_boundary · 调研 · 代理处理 · 登记：2026-11-22
- [OI-14] 同一部 Android 手机完成 PA 和 OpenRayneo 配对后，真机检查档位推送、眼镜实际显示和电量读回。
  - 作用域：mobile_live_agent_access · 真机实测 · 用户处理 · 登记：2026-12-09
