<!-- arch-grower：本文件由 .arch/records.json 生成，请勿手改；用 arch verify / open / rescope / legacy 等命令维护 -->
# 废弃分支与踩坑记录 (Graveyard)

- ❌ [节点 core_transform / 无状态网桥] 废弃原因：伴侣要承担音频、ASR、记录、同步与Agent接入，纯转发不够；语义决策仍交外部Agent。
  - GY-01
- ❌ [节点 entry_input / 手机优先网关] 废弃原因：改为双端各自接眼镜：Mac偏扩展与测试，手机偏日常与全天，记录走同步路径。
  - GY-02
- ❌ [节点 api_gateway / 单一接入节点] 废弃原因：设备控制、本机Agent与记录同步拆开：设备／Agent用回环Bearer，手机LAN同步独立入口与凭据。
  - GY-03
- ❌ [节点 speaker_channel_policy / 离线先切8秒VAD再各自聚类] 废弃原因：丢失连续上下文与全局成员关系，短段被丢、局部重叠污染整段；改连续整段分析，保留短段与真实交集。
  - GY-04
- ❌ [节点 speaker_channel_policy / 原音靠ASR确认流或手动arm保存] 废弃原因：确认后原音已丢，等待窗口又错过发言；改为每轮自动保存最近完整WAV。
  - GY-05
- ❌ [节点 speaker_channel_policy / 绑定人物时只复制匿名参考] 废弃原因：同一声音成了两个候选互相竞争而拒认；改为退休已绑定的匿名来源，只去完全相同的参考，不按相似度自动合并。
  - GY-06
- ❌ [节点 live_interpretation / ASR→LLM翻译→TTS级联] 废弃原因：三段延迟叠加，对话式同传不够实时；改端到端同传模型。
  - GY-07
- ❌ [节点 live_voice_entry / 在原生唤醒轮内接实时对话] 废弃原因：只有16k单路混合音频，插话判断不准，且受单轮10–600秒限制；改走实时提示0x17双路。
  - GY-08
- ❌ [节点 glasses_native_navigation / 自建高德SDK＋0x20原生导航] 废弃原因：需用户自备“智能硬件”Key（无许可仅限测试，开源包不能内置）并重启HTTP瓦片代理，官方又只支持步行／骑行；改为通知跟随＋跳转官方App。
  - GY-09
