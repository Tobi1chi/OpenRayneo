<!-- arch-grower：本文件由 .arch/records.json 生成，请勿手改；用 arch verify / open / rescope / legacy 等命令维护 -->
# 已验证现实事实与硬约束 (Ground Truth)

## 作用域 · global

- [GT-01] 眼镜功能不能自定义；OpenRayneo只引出官方已有功能再二次处理。 -> 架构约束：能力边界＝官方功能＋已验证接入路径；不假设可改固件、新增设备功能或存在未证实的官方输出。
- [GT-13] 用户以.arch/为项目核心文档（原GT-07）。 -> 架构约束：事实、墓志、待办只经arch CLI写入records.json，md由工具生成；不追加逐轮报告或重复架构图；.arch核心文件由主Git跟踪，影子库.arch/.git仅本机。文档范围、测试基线与拆分规则见AGENTS.md。
  - 日期：2026-11-22
- [GT-14] 官方账户、官方云上传下载与HTTP代理是停用分支。 -> 架构约束：不默认启用；任何需要眼镜网络代理的方案（如原生导航瓦片）须先重议。
  - 日期：2026-11-22

## 作用域 · native_assistant_agent, live_voice_conversation

- [GT-02] 手机已有本机Agent，OpenRayneo暴露本地API供其接入。 -> 架构约束：语义理解与回复归本机Agent，不另建远程Agent。例外（2026-11-21）：实时对话可用第三方全双工语音模型作语音前台，闲聊直接接话，推理／工具／记忆委派本机Agent并沿用其会话身份。

## 作用域 · audio_capture_and_summary, speaker_channel_policy, live_interpretation, live_voice_entry

- [GT-04] 说话人策略：双路ch1默认本人（ASR＋固定本人归属），ch2做声纹与分段；“小雷小雷”唤醒轮整轮默认本人（插话他人也归本人，已接受）；全天智记等混合单声道全量分段。 -> 架构约束：不得把单声道一律当本人；落盘、补齐、转写来源、时间锚点与Agent交付保留通道出处并兼容旧资料。

## 作用域 · live_interpretation, live_provider_adapter

- [GT-08] 实时翻译两个通道都做，由Live模型撮合本人与对方对话；ASR→LLM→TTS级联实时性不达标。 -> 架构约束：用第三方端到端同传模型，ch1／ch2各开一路单向会话。

## 作用域 · interpretation_audio_route, live_interpretation, live_voice_conversation

- [GT-09] 雷鸟眼镜没有扬声器。 -> 架构约束：给本人的音频（译音、对话回答）只能走手机／Mac耳机，眼镜只收音和显示；无耳机时同传本人方向只显示HUD，实时对话可退回外放。

## 作用域 · glasses_native_navigation, android_navi

- [GT-10] 眼镜支持原生导航（用户已用官方App跑通）。官方511版：业务0x20，手机用高德AIoT智能眼镜SDK产出数据分片下发，眼镜端高德RTOS组件渲染、经手机HTTP代理0x60–0x66取瓦片；官方只接受walk／ride，驾车在手机端被排除。高德Key须绑“智能硬件”服务，未购技术服务许可仅限短期少量测试。 -> 架构约束：OpenRayneo不自建0x20（见graveyard）；若日后重启，须用户自备Key、不复用官方App内置Key、开源包不内置Key，并重议HTTP代理。

## 作用域 · native_assistant_agent

- [GT-11] 原生“小雷小雷”连续交互复用本机Agent对话（原GT-05）。 -> 架构约束：录音、任务、wakeID／SID与Agent会话身份分开管理，回复核对当前轮次；显式“新建对话”轮换身份，取消只影响归属请求。
  - 日期：2026-11-22
- [GT-19] 曾发生的眼镜唤醒恢复问题尚无单一因果结论。 -> 架构约束：正常连接后先查事件，不盲写AI配置或重复配对。
  - 日期：2026-11-22

## 作用域 · native_assistant_agent, speaker_channel_policy

- [GT-12] 用户要求Mac每次原生capture自动保存最近一轮完整WAV用于比对（原GT-06）。 -> 架构约束：无arm、等待窗口或60秒截断；下一完整轮成功后旧文件进废纸篓，异常轮保留上一有效latest并区分captureID。
  - 日期：2026-11-22

## 作用域 · mac_review_workspace, audio_capture_and_summary

- [GT-15] 记录同步：手机为权威源，Mac保存持久副本并可离线派生；文字／人物／总结默认补齐，原音按需经/v1/records/audio拉取。 -> 架构约束：手机LAN同步走独立入口8767与sync token；设备与Agent接口只监听回环。字段以同步契约为准。
  - 来源：docs/record-sync-contract.md · 日期：2026-11-22

## 作用域 · speaker_channel_policy

- [GT-16] 声纹漏认根因：旧人物门槛0.70高于CAM++生产计分下的同人区间（同人约0.58–0.75，异人≤0.2）。双端默认门槛已改0.50，候选差距0.08；Mac实机复测本人全认、合成多人对话他人误认0%。 -> 架构约束：门槛与计分方式联动调整，改参数前用case.json对照集复测；Android speakerThreshold留空即用默认。
  - 来源：analysis/speaker-debug-2026-11-16/case.json#thresholdCalibration · 日期：2026-11-22
- [GT-17] 唤醒轮后两端各自在本机自动更新本人声纹（默认开）：无参考时一致片段≥10秒／3段／占比≥50%才建档，有参考时只收top-3≥0.50的片段，autoSamples最多10个FIFO。空档案时若唤醒轮全是他人会建错档。 -> 架构约束：不改手动samples，导出与同步不含向量，Mac与手机声纹互不同步；建错档靠“清除自动样本”或手动登记纠正（已接受）。学习日志subsystem com.openrayneo.bridge／self-voice-learning。
  - 来源：analysis/speaker-debug-2026-11-16/case.json#selfLearningRepro · 日期：2026-11-22

## 作用域 · speaker_channel_policy, live_interpretation, live_voice_entry

- [GT-18] 眼镜双路串扰实测：电脑外放AI在ch1低约21dB，本人在ch2只低约5dB；ch1只在本人说话时触发。 -> 架构约束：ch2会混入本人声音，需要门控：同传在ch1有人声时不把ch2送模型；外放期间及尾音屏蔽ch2。ch1可作本人插话判断依据。
  - 来源：analysis/speaker-debug-2026-11-16/case.json#realtimeDualAIConversation · 日期：2026-11-22

## 作用域 · mobile_live_agent_access

- [GT-20] Android 的 PA 扩展复用默认 8766 的本机 Agent 入口，使用单次短时配对码换取独立令牌。当前支持眼镜短文字、通知档位和已回报电量。 -> 架构约束：PA 凭据只访问 /v1/pa，通知默认只转发紧急和提醒。权限与档位独立保存，语音、显示设置、相机保持未开放，光学显示以眼镜实测为准。
  - 来源：.agents/skills/openrayneo-api/references/api.md#android-pa-扩展 · 日期：2026-12-09
