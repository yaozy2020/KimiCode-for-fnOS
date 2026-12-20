# 开发与验收

本项目的 GitHub 上游仓库只发布源码。飞牛应用中心提供正式安装和更新，应用版本以 [`app/manifest`](../app/manifest) 为准。Kimi Code 服务版本由用户单独下载和启用，不随应用升级自动切换。

## 适配上游 Kimi Code

[2.10.1 锁文件](../scripts/kimi-2.10.1.lock)固定兼容页面的构建输入。1.2.7 起，优先验证 npm 安装目录中的同版官方 Web。`supervisor/src/npm_web.rs` 核对包名、版本和页面布局，在响应入口模块前导入 `npm_web.js`，将会话路由和资源限定到工作台路径。项目选择由 `web/public/plugins/fnos/projects.js` 接入，沿用 `client.js` 的授权、确认和恢复流程。`client.js` 仅在官方 Web 的「设置 → 插件 → 我的插件」按需读取 `plugins/fnos/manifest.json`，显示扩展名称、版本、功能说明及侧栏目录偏好。手机设置保持官方布局，进入宽版界面时沿用官方提供的插件入口。验证升级与回切时，核对 `web_source`、脚本正文、实例 ID 和旧实例的 409 响应。布局不兼容时只使用原有兼容页面，同版 Web 回归应报告失败。上游发布兼容的新引擎时无需同步改锁文件、应用版本或重新送审。[监测任务](../.github/workflows/upstream.yml)每天读取官方 stable，按仓库提交和引擎版本复用通过的报告。手动运行可强制重新测试。工作流仅上传索引和测试报告，应用端不会下载 CI 代码或报告。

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

- 管理入口只接受飞牛统一网关并验证管理员；独立内网入口默认关闭，不提供管理和授权接口。会话、审批与事件按工作区校验，新增或撤销授权时关闭旧连接并重载，禁止回退为 `local`。详见[当前接口安全约束](../KimiCode-for-fnOS-设计方案.md#当前接口安全约束)。
- 沙箱使用 `pivot_root`，只读挂载必要工具和宿主 `/etc` 等运行资源。附件缓存跨执行器保留，项目依赖随授权目录复用。不隔离网络，工具可以经 NAS 访问回环和内网服务。
- 验证切换失败恢复、升级快照失败中止、保留数据重装，以及解绑和卸载不删除项目与 `.git`。自动升级快照合计最多三份，连续更新须保留最近一次完整快照，手动备份独立保留。检查常规升级只读取设置和凭据，旧版独立 home 迁移前归档完整活动数据。安装失败时以实际任务状态与 fnOS 错误码为准。
- 参照 [PR 模板](../.github/pull_request_template.md)记录实际检查结果与待验项，区分模拟网关和真机。应用中心安装、升级、包账号授权与撤销、真实聊天与工具审批应按实际包摘要、系统和引擎版本分别记录。不要提交账号信息、密钥或未脱敏日志。
