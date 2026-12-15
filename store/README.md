# RayneoGenUI · RayNeo Park 上架材料

适用版本为 `io.github.tobi1chi.openrayneoui` 的 `0.5.5+11`。中英文文案、开发者故事和隐私政策均为待确认草稿。商店语言与程序界面语言分开，当前手机界面为中文。配对只需要相机，显示版没有麦克风权限。

导出以 [官方 AI Skill](https://open.rayneo.cn/portal/samples/index.html) 中 `@rayneo/rapp-skills@1.0.0` 的 `rayneo-export`、`rayneo-ops` 和 `export.schema.json` 为准。[开放平台上架指南](https://open.rayneo.cn/portal/guide/index.html) 的部分示例使用子目录和中文分类，官方 Skill 明确要求扁平目录，英文包分类写 `Efficiency Tools`。手动提交时按平台表单选对应类别。

## 审核接入资料

[电脑端展示 Skill](https://github.com/Tobi1chi/OpenRayneo/tree/main/skills/openrayneo-display) · [网关部署说明](https://github.com/Tobi1chi/OpenRayneo#第一次使用)

请将完整的 `openrayneo-display` 目录交给电脑端 Agent，保留脚本、示例及教程。链接供允许外链的资料栏使用，应用详情中仅写 Skill 名称。

## 需由发布者核实或提供

- [ ] 在[开放平台](https://open.rayneo.cn/)个人中心确认 App 帐号认证已通过，核对注册主体、适用资质及备案信息、技术与应急联系人。在 Park 应用管理确认是否已登记同名、同包名应用，旧应用还需检查最新通过审核的版本和原公钥。
- [ ] 提供真实的公开主体名、隐私联系渠道、隐私政策和用户协议链接。审核两份政策中的相机、电脑网关、操作事件、终端日志、未成年人、跨境及第三方处理说明。政策以官方大陆版和海外版模板起草，导出时填入开发者、联系方式和当日日期。
- [ ] 核实公开可用的电脑网关获取方式、部署文档及审核演示步骤。评审在可信局域网运行 `npm ci`、`npm run gateway`，手机扫码核对地址及证书，再由电脑 Agent 发送任务。勿将网关密钥和配对码写进审核说明。
- [ ] 核实正式宿主对动态私网 WSS、自签证书及 `networkHosts` 的审核要求。SDK 网络文档要求精确主机名或 IPv4，扫码授权说明仅涉及端点证书。需确认正式策略和发布包实测结果，避免把某台测试电脑 IP 当作全部用户的网络配置。
- [ ] 确认商店图标和线性入口图标，核实应用内图标与入口图标逐字节一致。复核每个语言的三张详情配图与当前版本功能、渲染及展示数据相符。截图来自预览渲染时须标明来源，另做真机视觉验收。
- [ ] 由正式签名身份持有人在本机签名并保管口令。已登记应用沿用原密钥，勿重建。私钥、口令及签名配置均不放入本目录。

## 准备官方工具

在工程根目录执行。SDK 由项目依赖提供。单独下载的官方技能保留在忽略目录，不写用户级配置。

```sh
npm ci
mkdir -p store/.tools
npm pack @rayneo/rapp-skills@1.0.0 --ignore-scripts --pack-destination store/.tools
tar -xzf store/.tools/rayneo-rapp-skills-1.0.0.tgz -C store/.tools
uv run store/export.py check
```

`check` 使用官方 JSON Schema 检查两份清单和故事卡。缺正式包、公钥、真实身份、图标或合成帧时以非零状态退出。它无法确认账号认证、隐私陈述、素材真实性或平台审核结果。

## 图标和配图

`icons/store.svg` 和 `icons/linear.svg` 沿用定稿 E1 的对话气泡、指令符与双面板构图，黑白母版见 `icons/mark.svg`。对应 PNG 分别为 256×256 商店图和 60×60 透明白线入口图。当前内置图标为 `res/app_icon.png`，与 `store/icons/linear.png` 完全相同，工程 `manifest.json` 的 `icon` 指向该 PNG。商店彩图只随导出包提供。

按[预览复现步骤](preview-source/README.md)执行 `bash store/preview-source/capture.sh`，用官方 capture 导出完整 540×220 RGBA 合成帧，放入 `store/preview-frames/zh/` 和 `store/preview-frames/en/`，按顺序使用 `window.png`（猫与窗外的蘑菇云）、`monitor.png`（四框显卡监视面板）和 `build.png`（任务进度）。三张图均为 Agent 提供的示例内容，监视面板没有摄像或环境识别功能。不使用旧 HTML、手机截图或黑底 RGB 图片代替。以下命令用官方 fuse 脚本为效率工具匹配 `utility-tools` 场景，在 `store/detail/{zh,en}/` 生成 676×420 PNG。

```sh
uv run store/export.py fuse
```

## 发布签名与本地导出

首次初始化前须确认没有应沿用的开发者签名。下列命令均在工程根目录执行，口令在本机交互输入。

```sh
npx --no-install rapp signing init --type app-release
npm run build:release
```

将真实主体名和公开联系方式分别设为本地环境变量 `STORE_DEVELOPER_NAME` 和 `STORE_CONTACT`。本机还需提供 `trash` 命令清理暂存目录。默认使用项目根目录的 `developer-public.spki.der` 和 `build/signed/RayneoGenUI.rpk`，可用 `--rpk` 指定实际正式包。脚本调用本工程的 SDK 验证签名与公钥、签名用途、包名版本和内置图标。

```sh
uv run store/export.py check
uv run store/export.py export
```

导出会使用已确认的详情图，在本地暂存并复核两套签名后，向 `store/export/{zh,en}/<包名>_<版本>_<日期>/` 各写入一套扁平材料，不覆盖同日已有导出。生成后检查故事与配图，再由发布者在控制台选择新建应用或上传更新包。脚本不会上传或提交审核。
