# 运行与发布

## 排查连接

- 手机扫码连接电脑的私网 IPv4。若选择错网卡，用 `npm run gateway -- 192.168.1.20` 并换成实际地址。检查同网段、访客隔离及防火墙。保持控制端口只在回环接口上监听。
- 首次启动眼镜保持空白。连接后等候 Agent 推送。检查 status 中 connected、wire、card 和 applied。网关重启后令牌、证书和全部快照更换，重新扫码并下发模板。
- 旋钮识别异常时，在手机选择眼镜旋钮校准，先逆时针再顺时针各转一格。切换到上一张或下一张后检查当前卡片 ID。
- 宿主在开发模式下已实测能够扫码授权动态局域网自签 WSS。上架前须向平台核实此类端点与 networkHosts 精确名单的审核要求。未做通配符放行。

## 开发检查

```sh
npm ci
npx --no-install rapp agent setup --client codex
npx --yes @rayneo/rapp-skills@1.0.0 install . --client codex
npm run lint -- --json
npm run check
npm run build
npx --no-install rapp verify build/RayneoGenUI.rpk --json
npm test
```

当 8769 空闲时，可串行运行原有集成回归。

```sh
uv run --isolated sh -c 'node gateway/display-test.mjs && node gateway/demo-test.mjs && node gateway/integration.mjs'
```

## 商店准备

[开发及上架指南](https://open.rayneo.cn/portal/guide/index.html) · [开放平台](https://open.rayneo.cn/) · [上架材料](../store/)

1. 从平台核对账号资质、包名和现有公钥。已有登记时使用对应的发行私钥。初次发行才在本机终端运行 `npx --no-install rapp signing init --type app-release`，按官方提示设置并备份口令与私钥。只向指定平台提供 developer-public.spki.der 公钥。
2. 确认商店图标和透明入口图标，按官方 rayneo-ops 要求将入口图标写入包内，核对版本号、权限和网络声明。商店导出工具使用 @rayneo/rapp-skills 1.0.0，按 rayneo-export 规则准备中英文材料。
3. 运行 `npm run build:release` 并检查命令报告的签名用途、包名及版本。开发包与发行包分开保存。确认真实渲染图、开发者资料、隐私政策及用户协议后再提交。平台审核结果以后台状态为准。

## 验证范围

- 0.4.0 在 RayNeo iO 实机验证了扫码、无语音主动更新、详情、返回与撤卡。
- 0.5.1 验证同模板多卡、增量回执和在线旋钮双向切换。0.5.2 验证原生图层播放和重新下发循环模板。
- 0.5.3 首页精简版通过静态检查、构建和开发验签。上架前复验冷启动、连接恢复、扫码拒绝、旋钮校准、手机退后台、眼镜隐藏与退出。以最终签名版本复验。官方预览导出与真实硬件结果分开保存。
