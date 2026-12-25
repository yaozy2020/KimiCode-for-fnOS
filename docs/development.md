# 开发与验收

本项目的 GitHub 上游仓库只发布源码。飞牛应用中心提供正式安装和更新，应用版本以 [`app/manifest`](../app/manifest) 为准。Kimi Code 服务版本由用户单独下载和启用，不随应用升级自动切换。

## 适配上游 Kimi Code

[2.10.1 锁文件](../scripts/kimi-2.10.1.lock)固定随包兼容页面的构建输入。1.2.7 起，npm 安装优先使用同版本目录内的官方 Web：`supervisor/src/npm_web.rs` 要求 `package/web-dist` 或 `package/dist-web` 具备 `boot.js`、单入口、单样式，以及 `kimi-desktop-server-origin`、`we-add-directory`、`showOpenDialog`、`data-dir-key` 四个锚点；全部满足时 `web_source=npm`，否则回退随安装保留的兼容副本（`web_source=compatibility`）。`npm_web.js` 在模块作用域限定路由、会话深链、服务地址和 Worker 路径，并把工作区/会话文件接口中的 `allow_external_symlinks=true` 改写为 `false`（含请求体与下载链接/iframe），与策略层一致。`<2.8` 的 npm 包由安装器以 `npm_dependencies_required` 拒绝，不进入工作台。

「飞牛适配增强」插件（1.4.0 对应 `manifest.json` 中版本 `0.5.0`）的脚本在 `web/public/plugins/fnos/`，注入与暴露规则如下：

| 入口与页面 | 页面标记与注入 | 插件脚本与接口边界 |
|---|---|---|
| 网关 npm 包布局（`npm_web` 通过） | `<meta name="fnos-entry" content="gateway">`，注入 `client.js` + `projects.js` | 脚本从 `/app/kimicode/plugins/fnos/` 读取；`client.js` 读 `/api/plugin/fnos/state`，`projects.js` 提供目录选择桥。网关 `client.js` 只对同源 `/web/` 和 `/api/plugin/fnos/` 写请求附加 CSRF。项目授权热更新返回 `204` 直接完成，回退重启 `202` 时保留草稿并重载恢复 |
| 网关旧兼容布局（`compatibility`） | `gateway`，仅注入 `client.js` | 不注入 `projects.js`；其余同上 |
| 独立内网入口（LAN） | `<meta name="fnos-entry" content="lan">`，仅注入受限模式 `client.js` | 只开放 `/app/kimicode/web/_plugins/fnos/` 下 `client.js`、`manifest.json`、`callback.html`、`callback.js` 四个精确静态路由（GET/HEAD，来自 `static_root` 即 `www/plugins/fnos/`，须有效 `Grant`；放在 Cookie `Path=/app/kimicode/web/` 覆盖范围内）。`projects.js` 与 `_plugins/` 其余路径一律 404（`projects.js` 顶部另有 `lan` 标记直接返回的防御）。LAN `client.js` 侧栏只读请求原生 `GET .../api/v1/workspaces`，不请求 CSRF 或 `/app/kimicode/api/*`，也不附加 CSRF |
| 原生二进制自带 Web（`native_web`） | 经 `proxy.rs` 的 `native_file` 处理 | 原生 HTML 不注入也不加载任何插件脚本（LAN 路由表中的 4 个静态文件路径独立于引擎类型存在，仅在请求时按 `Grant` 校验） |

LAN 除上述 4 个静态文件外，只额外开放 `/app/kimicode/web/api/plugin/fnos/` 下三个窄接口：`pick-begin`（POST）、`auth-result`（POST 与 GET，POST 体上限 32 KiB）、`file`（POST）。它们都在 `web_access.rs` 的 `gate` 之后：要求内网对端地址、内网 Host、`Grant` 会话、同源 `Origin`（非 GET/HEAD 请求）与非跨站 `Sec-Fetch-Site`。伪造 `X-Trim-*` 或持内网 Cookie 访问 `/app/kimicode/api/*` 仍为 404。

「从飞牛选择」附件流程（网关与 LAN 一致，LAN 不调用原生桥）：

- **菜单位置**：克隆原生 `+` 菜单首个 `.am-entry`（「文件」行）插入其后成为第 2 项（副标题「附件」），桌面写入 `.add-menu .am-scroll`、手机写入 `.msheet-add`，保留 `button.am-row[role="menuitem"]` 与上游 scoped 属性以继承样式和键盘导航；不改动 `.toolbar-left` 或模型行。无有效授权时不显示。
- **原生桥（仅网关且飞牛 App 内）**：非控制台内嵌 iframe，且 `getAppMessage` 预热返回 `appApi>=v1.0` 时调用 `flutter_inappwebview.callHandler('pickUserFile', ...)`（`directory:false`、`multiple:true`）；`code:1` 或空 `data` 视为静默取消，桥传输错误回退网页选择。
- **网页选择与回传**：后端 `POST .../pick-begin` 签发一次性 `state`（10 分钟 TTL）。选择页位于 `authBase`（网关取 `location.origin`；LAN 依次取 `localStorage['kimicode.fnos-auth-base']`、同源 `/app-auth/` 探测、`协议://主机:5666`），`redirectUri` 指回工作台自身源的 `callback.html`（网关 `/app/kimicode/plugins/fnos/callback.html`，LAN `/app/kimicode/web/_plugins/fnos/callback.html`）。结果经 `postMessage`、`localStorage` 与后端信箱三通道回传：回调页 `POST auth-result` 时消费 `state`（须匹配且回调 `status=success`、`appName=kimicode`），写入 5 分钟 TTL 的结果与 15 分钟 TTL 的路径授权表；工作台每 900ms 轮询 `GET auth-result`（未就绪 `200 {ok:false}`，命中一次性消费）。LAN 读工作区外文件凭该表一次性消费（读后即删），伪造 `state` 返回 404 且不产生授权。
- **附件读取权限**：选中文件交回原生文件输入框上传（原生上传上限 64 MiB，飞牛选择器读取上限 16 MiB）。网关 `plugin_file_core` 优先匹配有效授权工作区；工作区外文件须已通过 `trim.file.userAccess` 授予包用户 ACL，并由后端按当前 `uid` 调 `trim.file.checkUserACL`（4 秒超时，`config/resource` 已声明 `trim.file.userAcl` scope）核实 `readable == true`，失败、超时或开发模式无 IPC 一律 fail-closed。LAN 工作区外只走上述一次性路径表（不查 ACL），同样经 `static_files` 逐段 `O_NOFOLLOW`、拒隐藏段、只读普通文件。上游新增且未放行的接口（如 `/url-metadata`、`quota-reset-cards`）保持默认拒绝，不为消除局部提示放宽 SSRF 或账号权益边界。

本地探针曾按上述 `npm_web` 规则在 Chromium 中检查 `2.8.0`、`2.8.1`（`dist-web`）、`2.9.0`、`2.9.1`、`2.10.0`、`2.10.1` 与 `2.11.0` 官方 npm 预编译 Web：七版满足四锚点，桌面与手机下「从飞牛选择」菜单落位、原生桥模拟多选附件入框与成功提示、插件卡片版本及 `projects.js` 目录桥均通过；探针脚本与产物不入库、不随 FPK 分发，也不作为 1.4.0 成品或真机验收结论。`checkUserACL` 真实返回、`trim.file.userAcl` 新 scope 在真机覆盖升级后的确认、包账号 ACL 实际授予和选择器多选上限仍须真机单独验收。

2.11.0 的 npm 新适配在版本 ID 上与旧版区分：官方目录把 `2.11.0` 映射为 `2.11.0-o2-node`（`-o2` 仅允许 `2.11.0` 的 `node` 运行时），在 `prepare_npm_source` 的既有绑定/Worktree 规则之外额外匹配 `EXEC_SERVER_TIMEOUT_2110`，把执行器初始化默认超时从 1e4 ms 改为 6e4 ms；`compatibility.rs` 的预检建会话超时相应为 75 秒。旧的 `2.11.0-o1-node` 条目保留并存，只能由用户在「服务版本」手动下载和切换，FPK 升级不改当前引擎选择。运行期健康策略也已调整：瞬时探测失败只按单调时钟记录并在 15/60/180 秒分级提示（`health.transient_failed` / `level`），不自动停服；确认进程退出才回收并提示手动启动，明确 `dangerous_bypass_auth` 或非空版本不符仍立即停服。

验证升级与回切时，核对 `web_source`、脚本正文、实例 ID 和旧实例的 409 响应。布局不兼容时只使用原有兼容页面，同版 Web 回归应报告失败。上游发布兼容的新引擎时无需同步改锁文件、应用版本或重新送审。[监测任务](../.github/workflows/upstream.yml)每天读取官方 stable，按仓库提交和引擎版本复用通过的报告。手动运行可强制重新测试。工作流仅上传索引和测试报告，应用端不会下载 CI 代码或报告。

2.10.1 的原生二进制未通过会话预检。以下命令用 2.10.0 作对照，单独验证 npm 安装和可选补丁失配。报告里的 `runtimes` 标明实测范围。日常只检测 npm，去掉 `--exercise-fallback`，把 `--version` 换成待测稳定版。原生版使用 `python3 -B scripts/test-release-boundaries.py "$fpk" --scenario native` 单独核对官方制品、独立入口、授权和不兼容版本拒绝，不触发适配工单。

```bash
python3 -B scripts/test-engine-compatibility.py "$fpk" --version 2.10.1 --baseline 2.10.0 \
  --download-source npmmirror --exercise-fallback --output scripts/out/compatibility.json
```

- `compatible` 表示本次 npm 服务的普通会话、文件读回、手动审批模式、工作台心跳和回切均通过，npm 还通过了 Worktree 场景。`basic` 表示普通能力通过，npm 无 Worktree。搜索以 OpenAPI 和实际请求为准。两类结果均不自动建 Issue。
- `incompatible` 表示对照引擎通过后，在两份独立数据中重复遇到相同核心失败，脚本退出码为 2。仅在默认分支检测到高于 Web 基线的稳定版时，单独的任务按版本查重并建 Issue。网络、校验异常、浏览器故障、可选能力声明与实测不一致或结果无法复现都会使测试失败，留待排查和重试。
- `--exercise-fallback` 需要待测版本原本可完整适配。脚本只在临时解包的安装器中增加一条缺失的可选规则，核对基础版与适配版并存、跨页确认和回切。随后在内存中的官方入口副本上加入空格、注释和换行，确认适配输出与正常安装逐字节一致。下载和完整性校验始终使用原始制品。各安装方式及切换规则见[轻量安装设计](../KimiCode-for-fnOS-轻量安装与即时试用设计.md)。

从应用 1.2.0 起，npm 2.9+ 安装器用 [`worktree-match.cjs`](../cmd/worktree-match.cjs) 逐条解析顶层语句，按 [`engine-store.py`](../cmd/engine-store.py) 的规则比较语法树。匹配时保留运算符、标识符、字面量及语句顺序，并把位置换算为 UTF-8 字节偏移。规则只覆盖明确列出的结构，无法证明整个上游程序的行为相同。涉及新语法、变量重命名、队列模型或会话绑定调整时，应复核规则并重跑成品测试。安装后的服务启动和聊天不再调用该解析器。

若核心接口破坏兼容、需要恢复可选能力或计划升级随包 Web，再评估外壳改动。更新 Web 基线时核对官方制品、源码提交、构建脚本、安装器、监测任务和设备登录流程。用锁定源码验证 `patches/` 的子路径、实例绑定、会话深链和原生根路径。缓存指纹缺失或不匹配时改用干净的源码目录，不覆盖已有修改。

## 构建与检查

环境与命令见 [README](../README.md#构建与验证)。构建 supervisor 时只用 `CC_x86_64_unknown_linux_musl` 指定 musl C 编译器，不替换 Rust 链接器。成品必须是 static PIE（ELF DYN）。fnOS 单独安装 `cmd/`，运行时从实际 `cmd_dir` 传入 `KIMICODE_SANDBOX`，不要从 `TRIM_APPDEST` 推导。

- `npm ci --prefix web` 按锁文件安装 Acorn 8.19.2（MIT），单独运行 `python3 -B scripts/test-engine-store.py` 前也需要这一步。构建只从该依赖提取 `cmd/acorn.cjs` 和 `cmd/acorn-LICENSE`，NAS 无需安装 npm 依赖。更新解析器版本时，同时核对 npm 锁文件及 [`scripts/audit.py`](../scripts/audit.py) 的两项 SHA-256，再验证历史版本输出与格式变体。
- 合并前检查 [CI](../.github/workflows/ci.yml) 的 `validate` 和 `candidate`。前者检查源码、沙箱、管理服务和前端，后者用同一提交构建两次未签名 FPK，审计并逐字节比较，只在日志记录摘要和工具信息，不上传 FPK。基线变化后重验合并结果。
- 本地构建用独立 `FPK_OUT`，以提交和 SHA-256 区分。`scripts/fpk_layout.py` 是 fnpack 输入路径、安装钩子、权限及内外层归档清单的单一来源。新增 `cmd/`、`wizard/` 或 `app/config/` 输入时，先明确登记，再由静态审计检查，减少构建脚本和审计各自维护清单造成的漏项。未签名包由 `scripts/normalize-fpk.py` 归一化。签名包使用官方 fnpack 验签，签名后不得再次改写。安装包、签名材料和构建缓存不入库。文档和 CI 调整不单独升版，见[版本与交付节奏](../KimiCode-for-fnOS-设计方案.md#版本与交付节奏)。
- 查看一个实际 FPK 的入口、最低 fnOS 版本、权限/共享目录、向导字段、组件和签名验证结果，可运行 `python3 -B scripts/audit.py --capabilities <FPK>`。该命令先执行完整成品审计，再从两层归档生成 JSON 与 SHA-256。报告描述包内声明和文件是否存在，不能替代对应 fnOS 设备上的安装、授权或运行验收。
- 成品回归需要支持 Linux namespace 的环境、Chromium、Python Playwright 与 websocket-client。截图默认写入 `scripts/out/screenshots/`，可通过 `FPK_SCREENSHOTS` 指定独立目录。成品回归使用两个独立浏览器上下文打开同一会话，核对项目文件变更、服务重启后旧请求被拒绝、恢复入口与重新打开后的本机草稿。真实 OAuth 与模型调用默认关闭；可选模型探测仅在显式指定 `--a2a-url` 和 `--a2a-prompt-key` 时交互输入专用测试密钥，不读取个人配置。

## 控制台样式与共享层

管理页的样式分三层：`web/src/styles/theme.css` 是配色与组件几何 token，
`web/src/styles/local.css` 是本项目独有的结构差异，骨架与两套风格层来自
[`fnos-console-ui`](https://github.com/yaozy2020/fnos-console-ui)（依赖钉在 tarball 上）。

- 加载顺序不能改：`local.css` → 共享层 → `theme.css`。共享层收编了
  `.card-title` / `.btn-sm` / `.btn-xs` 等双方共用的类，本地层必须排在共享层之后，
  否则这些类的取值会被共享层盖掉；主题层最后，它提供颜色与组件几何 token。
- 改样式后的验收标准是**计算样式对比为零差异**：12 个「风格 × 深浅主题 × 视口」
  组合下逐元素比对全部计算样式与盒模型，改造前后必须 0 处差异。工具是共享层的
  `tools/compare-computed-styles.mjs`，用法见它的 README。
- 抽取本地层时，参照版本必须是**改造前钉住的那个共享层版本**，不能用最新版：
  共享层后来新增的同名选择器在改造前并不存在，拿最新版做参照会把原本生效的
  本地声明当成死规则删掉。
- `fnos-console-ui` 里的 `Mx*` 组件按第三版设计稿写成，与当前界面不同构，
  本项目不使用；统一的是骨架类名与几何 token。

## 验收边界

- 管理入口只接受飞牛统一网关并验证管理员；独立内网入口默认关闭，不提供管理接口或 `projects.js`（面板级新增项目授权须走网关），仅开放上述受限插件静态资源与文件选择窄接口。会话、审批与事件按当前有效授权工作区校验，禁止回退为 `local`；新增、移除、续期或授权失效优先热更新 `fnos` 执行环境并保持主服务实例在线，失败回退完整停启，全部有效授权失效时停止服务。详见[当前接口安全约束](../KimiCode-for-fnOS-设计方案.md#当前接口安全约束)。
- 沙箱使用 `pivot_root` 并丢弃 `CAP_SYS_ADMIN`，只读挂载必要工具和指定运行资源，`/etc/resolv.conf` 按解析目标单文件只读挂载。外层临时根位于经生命周期校验的 `TRIM_PKGTMP`（`…/sandbox`，路径或权限不符拒绝启动）；执行器内 `TMPDIR=/var/tmp` 绑定每次独立的私有落盘目录并在退出清理，私有附件缓存同时挂在 `/tmp/kimi-code` 与 `/var/tmp/kimi-code` 跨执行器复用。项目依赖随授权目录复用，私有 `.gitconfig` 只写当前挂载项目的精确 `safe.directory`。沙箱不隔离网络，工具可以经 NAS 访问回环和内网服务。
- 运行期瞬时健康探测失败只做分级提示（15、60、180 秒升级，成功一次即清零），不按次数或时长自动停服；确认进程退出回收进程组并提示手动启动，明确鉴权绕过或版本不符立即停服。沙箱与授权测试须同时覆盖正反向用例。
- 验证切换失败恢复、升级快照失败中止、保留数据重装，以及解绑和卸载不删除项目与 `.git`。自动升级快照合计最多三份，连续更新须保留最近一次完整快照，手动备份独立保留。检查常规升级只读取设置和凭据，旧版独立 home 迁移前归档完整活动数据。安装失败时以实际任务状态与 fnOS 错误码为准。
- 参照 [PR 模板](../.github/pull_request_template.md)记录实际检查结果与待验项，区分模拟网关、本地隔离测试和真机。应用中心安装、升级、包账号授权与撤销、真实聊天与工具审批应按实际包摘要、系统和引擎版本分别记录。`1.3.1`–`1.3.7` 是合并进 `1.4.0` 的内部迭代编号，历史内部测试结论不直接写成 `1.4.0` 或商店 `1.3.0 → 1.4.0` 升级已通过。不要提交账号信息、密钥或未脱敏日志。
