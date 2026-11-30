# ADR-009 日志文档资源（Monaco）

这是 Windows 日志主视图离线 Monaco 资源的**可重建源**，由 ADR-009 的已验收候选演进而来。它只负责 JS/HTML/CSS 和打包资源；C# 宿主仍拥有记录、ID、筛选、语言、详情、删除、真实剪贴板和 WebView2 安全策略。

- 运行时不需要 Node/npm，也没有普通 MSBuild 或 npm 集成。
- 仓库不提交 `node_modules/`；映射目录只放下面列出的成品。
- 固定依赖：`monaco-editor@0.57.0`、`dompurify@3.4.18`（直接依赖 + `overrides`）、`esbuild@0.25.12`，见 `package-lock.json`。
- 源元数据版本：`1.0.0`；协议版本：`1`。
- `package-lock.json` SHA256：`661970A486D19C489F58358DB0BE3F1AB265CFB923F4ADEBC4150EB69EF5AD09`

## 重建

```powershell
cd platforms/windows/ClipBridgeShell_CS/LogDocumentSource
npm ci --ignore-scripts
npm run audit
npm test
npm run build -- --outdir ../ClipBridgeShell_CS/Assets/LogDocument
npm run verify
```

`npm ci --ignore-scripts` 是固定的安装方式：Monaco/esbuild/DOMPurify 的预编译包来自锁文件，不运行安装生命周期脚本。`npm run audit` 必须报告 0；`npm run verify` 会重新打包到临时目录，逐文件比较已发布资源的 SHA256，不改写映射目录。Node 仅用于重建和纯逻辑/静态测试。

## 成品

只写入 `ClipBridgeShell_CS/Assets/LogDocument/` 的固定文件；脚本、测试、源码和 sourcemap 不进入该目录。`Assets\**\*` 由现有 csproj glob 收录。

| 文件 | SHA256 |
| --- | --- |
| `index.html` | `9B47D1752F1165CAC9C583A170F2F9D52689C51233AF1C2CCE0F013B7BDD0235` |
| `editor.js` | `BDC2B02AEE39E3F5A6CD12933CE24BB92D0F8805C866F0532C056698C7635156` |
| `editor.css` | `5D0885540DAECC3A05F4C649C658D9A3851987F8E19D4AFE6129435D5CD2DADE` |
| `worker.js` | `E9A6CF61909693DF7847D38FAA7D5F0D01833A5FFFFB914117145762E040A6C1` |
| `page.css` | `86E0A9B4D1819FA908CBCFF1B8291BF7AE247C676CC29796064A2AE5E49CBCD7` |
| `LICENSE` | `33E4FF1A06EF62BA21788EA162564EE8165269A24A9CE6EF301837447EAB0AC6` |
| `Notices.txt` | `37EAE981811A9E286DDAEE13A70B1FC757E1E5E58E315D80096D66939DF3CCE4` |

`LICENSE` 是 Monaco 的 MIT 许可；`Notices.txt` 包含 Monaco 第三方声明，并追加了 DOMPurify 3.4.18 的 Apache-2.0 许可文本和 Cure53 归属。`Notices.txt` 不新增第 8 个文件，保持固定 7 文件集合。

## 源文件

- `editor.js`：页面入口、只读 Monaco、交互/菜单/滚动/复制意图、桥接消息。
- `projection.js`：LF 文档、半开记录区间、头裁/追加、容量和行上限。
- `protocol.js`：协议 v1 校验、页面消息构造、英/中菜单文案。
- `dompurify-shim.js`：仅用于替代 Monaco vendored DOMPurify 的默认导出包装。
- `worker.js`：Monaco editor worker 入口。
- `index.html`、`page.css`：页面骨架、严格 CSP、右键菜单样式。
- `tests/`：Node 纯逻辑、静态资源审计及成品 DOMPurify 来源检查，不启动浏览器、不写系统剪贴板。
- `build.mjs`：固定版本检查、精确 vendored DOMPurify 替换与 metafile 断言、禁止语言服务、打包、许可追加、成品集合检查、临时目录安全与 `--verify`。

## 依赖审计与 DOMPurify

Monaco 0.57.0 的 npm 依赖锁定了 `dompurify@3.4.15`，且其 ESM 包**另行内嵌**同一版本的 `esm/vs/base/browser/dompurify/dompurify.js`。仅修改 npm 解析虽然能让 `npm audit` 显示 0，但不会改到实际进入 `editor.js` 的字节；这条路径不能作为修复。

本目录采用 ADR-009 批准的窄修复：

- `package.json` 直接固定 `dompurify@3.4.18` 并设置 `overrides`，使 npm 审计树为 0；`npm audit` 在 clean TEMP 和本目录均须返回 0。
- `build.mjs` 只对 `monaco-editor/esm/vs/base/browser/domSanitize.js` 中精确解析到 `esm/vs/base/browser/dompurify/dompurify.js` 的导入做替换，映射到 `dompurify-shim.js`；不是广泛 alias。替换命中数必须恰为 1。
- 构建后检查 metafile：`node_modules/dompurify/dist/purify.es.mjs` 必须恰好出现 1 次，vendored `.../dompurify/dompurify.js` 必须为 0；`editor.js` 的输出输入也必须满足同样条件，否则构建失败。
- DOMPurify 3.4.18 的 SPDX 为 `(MPL-2.0 OR Apache-2.0)`；本分发选择 Apache-2.0，并把 Apache 文本、Cure53 归属和 SPDX 说明追加进 `Notices.txt`。`LICENSE` 继续承载 Monaco 的 MIT 许可。

`build.mjs` 的安全性：每次构建/校验都新建操作系统临时目录（`mkdtemp`，固定前缀），只把固定 7 个成品复制到 `--outdir`；**不会递归删除用户提供的输出目录**，也绝不删除临时目录之外的路径。目标目录若含固定集合之外的文件则失败而不是清理。唯一递归删除的是本进程创建并校验过路径前缀与临时根目录的 scratch。

本轮 clean TEMP 验证：`npm audit` 0 个漏洞；20 个 Node 测试通过；metafile 中 patched npm dist 恰好 1 个、vendored 0 个；7 个成品与 `Assets/LogDocument` 逐字节一致。真实 WebView2 页面回归和真实输入验收仍需宿主环境完成。

## 桥接协议 v1

全部为小写 JSON；页面只接受精确 URL `https://clipbridge-log.invalid/index.html` 的 `window.chrome.webview`。页面消息不含日志正文，也不含记录 ID。

宿主到页面：

- `init`：`protocol:1, session, version:1, lines[], locale, theme, follow`。会话只初始化一次。
- `patch`：`session, baseVersion, version, removeHead, append[], follow, live?`。版本必须连续；实时批次在按住/拖拽选区或 `following=false` 时被拒绝。
- `replace`：`session, baseVersion, version, lines[], follow, live, anchorLine?, anchorOffset?, locale?, theme?`。显式替换清空旧字符选区；`live:false, follow:false` 时可带锚点，`anchorOffset` 为 DIP，可为负（首行部分可见）。`markerEpoch` 使旧代次的延迟 `visible` 失效。
- `view`：`session, version（必须等于当前已发布版本）, follow?, clearSelection?, anchorLine?, anchorOffset?, locale?, theme?`。用于宿主恢复/暂停跟随、恢复阅读锚点、按代次更新语言/主题；不改变内容版本。`clearSelection:true` 在应用 follow/anchor 前同步清空浏览器选区，供“回到最新/浏览历史”原子归还选区；宿主可在收到随后的 `interaction`（held=false）后继续发布。

页面到宿主：

- `ready`：`{protocol:1}`。
- `applied`：`session, version, commitMs, lineCount, chars`。
- `rejected`：`session, version, reason`。稳定原因：`held`、`not-following`、`version`、`bad-lines`、`capacity`、`bad-patch`、`bad-anchor`、`bad-locale`、`bad-theme`、`bad-session`、`bad-message`、`not-initialized`、`already-initialized`、`stale-view`。
- `visible`：`session, version, targetLine, lastLine, visible, reason, top, bottom, clipHeight, lastRange, scrollTop, scrollHeight, scrollWidth, viewportWidth, horizontalOverflow`。
- `interaction`：`session, version, start, end, caret, held, following, anchorLine, anchorOffset`。
- `intent`：`session, version, action, start, end, caret, pointerOffset?`。

交互语义：

- `start/end` 是归一化后的 UTF-16 半开偏移；`caret` 是活动端 UTF-16 偏移，归一化后仍能区分前向/后向选区。
- `anchorLine` 是首个真实可见的 Monaco 行（1 基；空文档为 0）；`anchorOffset = getTopForLineNumber(anchorLine) - scrollTop`，为 DIP，首行被视口上缘裁掉时为负。
- 在编辑器中，上下滚动的实际位移结合滚轮、手势或导航键区分用户操作和布局调整。离开底部后保留阅读位置；用户滚回底部后恢复跟随意图。布局变化只维持已有追尾，不将浏览状态改为跟随。宿主的显式暂停或关闭跟随仍能阻止实时发布。
- 仅滚动引起的交互消息约 100 ms 合并；选区/光标/held/following 变化立即发送。live 批次在 held 或非跟随时拒绝。
- 只保留一个连续选区；Monaco 多光标/多选区会被归一化为第一个，避免 Ctrl/Alt 添加第二光标。
- `Ctrl+C`/`copy` 仅在 `start!=end` 时发送 `copySelection`；页面自身从不写剪贴板。菜单动作固定为 `copySelection/copyRecords/copyMessages/inspect/deleteSelected`，英/中文案完整。
- 右键有选区时以选区为准；空选区时鼠标菜单带 `pointerOffset`（命中正文才算），键盘菜单不带并让宿主用 `caret`。点击空白不借用最近记录。
- `Esc` 先关闭菜单，否则清空字符选区并归还选区前的跟随状态；手工暂停不被取消。
- 显式 `replace`/`view.clearSelection` 清旧选区；显式替换保留锚点；语言/主题可按代次更新，不另起第二套视图。
- 未实现 `find` 桥接命令：搜索仍由宿主/ADR-008 负责；页面不消费 Ctrl+F，也不从渲染文本反解析字段。宿主可继续用自己的 WebView2 加速键/SearchBox 路径。

## 安全与离线

- 页面用 WebView2 本地虚拟主机映射；无 CDN、localhost 服务或外网资源。生产不需要 Node。
- CSP：`default-src 'none'`、`script-src 'self'`、`style-src 'self' 'unsafe-inline'`、`worker-src 'self'`、`font-src 'self'`、`connect-src 'none'`、`frame-src 'none'`、`object-src 'none'`、`base-uri 'none'`、`form-action 'none'`。
- 不加载 HTML/JSON/TS 等语言服务；不启用 host object、通用 RPC 或 `AddHostObjectToScript`。
- 页面阻止外链接点击、浏览器剪贴板、原生 paste/drop/cut；没有诊断探针，也不读取/发送完整正文。

## 变更纪律

更改依赖时固定 Monaco 0.57.0、DOMPurify 3.4.18、esbuild 0.25.12 并重新生成锁文件；更新 `package.json`/锁的源元数据版本，保持精确 vendored DOMPurify 替换和 metafile 断言。然后重跑 `npm run audit`、测试、重建、`npm run verify`，并同步更新本 README、`SHA256SUMS` 和 ADR 证据。真实页面回归、性能、鼠标/键盘/IME/辅助技术的实页验收仍由宿主和手工验收完成；本目录不自行启动窗口、模拟输入、打包或发布。
