# KimiCode-for-fnOS 开发指引

本文件只保留常驻约束和导航。版本流水账、包摘要、截图与验收过程不追加到这里；公开记录写入设计文档，任务过程写入 `.local-dev/`。按任务阅读相关章节，不必每次通读历史。

## 交付边界

- 面向 x86 fnOS 管理员的 `kimicode` FPK（展示名 `Kimi Code`）；支持开发者签名，不自动宣称正式稳定版。版本以 `app/manifest` 为准，基线 Web 以 `scripts/kimi-2.9.0.lock` 为准；`workspace_available` / `workspace_message` 必须反映真实能力。
- 轻量 FPK 不内置引擎，随附适配基线 Web；首装从「服务版本」在线下载并显式启用官方稳定版，不恢复离线包导入或项目签名体系。管理页无引擎也可用，Kimi 登录不是启动条件。
- 安装使用电脑/手机浏览器 WebUI 或 CLI；签名包是否可在 APP 内安装须以新包真机结果为准，不沿用旧未签名包的 10900 结论。开发者证书和私钥保留在仓库外的受控路径，私钥不入库、不随包分发。
- 控制台只维护授权列表，原生 Kimi Web 切换工作区；保留原生聊天、上传和编辑器，NAS 选择通过独立插件扩展。独立域名、多人共用和 ARM 不在首版范围。

## 按需导航

- 公开说明、功能面与目录导航见 [README](./README.md)；本文件只保留常驻约束。
- 产品行为、安装记录、发布验收：[设计方案](./KimiCode-for-fnOS-设计方案.md)。原生 Web 的功能面与保留边界见[全量适配清单](./KimiCode-for-fnOS-设计方案.md#kimi-web-全量适配清单)。涉及会话、文件、配置、插件或代理时，先读[当前接口安全约束](./KimiCode-for-fnOS-设计方案.md#当前接口安全约束)，再查 `supervisor/src/policy.rs` 与回归测试。
- 引擎下载、切换、迁移与恢复：[轻量安装设计](./KimiCode-for-fnOS-轻量安装与即时试用设计.md)、[多版本管理](./KimiCode-for-fnOS-设计方案.md#多版本管理)。文档中的目标、历史记录与当前实现须区分，不把旧版验收套给新版本。
- `supervisor/src/`：`api.rs` 管理入口，`proxy.rs` 转发，`policy.rs` 授权策略，`process.rs` 进程，`engines.rs` 版本，`discovery.rs` / `offline_providers.rs` 供应商。
- `web/src/`：Vue 3 / TypeScript 管理页；`web/public/plugins/fnos/`：NAS 文件插件；`patches/`：原生 Web 的子路径/实例适配，默认上游行为不变。
- `app/`、`cmd/`、`wizard/`：FPK、安装与生命周期；`scripts/`：构建、审计和回归；`tools/resolve-fnpack.py`：官方 fnpack 解析器。

## 开发与验证

- 用一句话定义可观察的结果，先复现再修复，用原入口验证。跨层任务拆成独立场景；改变交付范围先与用户确认。可用 `/skill:local-dev 任务描述`，过程记录见[本地开发技能](./.agents/skills/local-dev/SKILL.md)。
- 实现变更运行统一检查、构建审计，并用真实 API/浏览器验证相关场景；纯文档整理检查链接、差异和约束保留，不为此改版本或生成新 FPK。

```bash
bash scripts/validate.sh
bash scripts/build.sh
python3 -B scripts/test-engine-candidate.py scripts/out/kimicode-<版本>-x86.fpk
```

- `validate` 覆盖源码审计、Python/namespace 回归、Rust fmt/check/test/clippy、安装引导状态回归和 Vue 构建。候选脚本使用实际 FPK、官方引擎、隔离执行器和 Chromium；OAuth 设备码及实际模型调用是可选探测，未运行不得声称通过。
- PR 附验收条件、实际结果及待验项；授权、切换和迁移须复核失败与恢复路径。合并前 `validate`、`candidate` 均须通过，基线变动后重验合并结果。CI 的 candidate 做双构建比较与审计，不替代完整成品回归。见 [PR 模板](./.github/pull_request_template.md)、[CI](./.github/workflows/ci.yml)。
- 真机记录绑定 FPK SHA-256、fnOS/Kimi 版本、入口及已验/待验范围。普通 Linux 或模拟身份不能替代真实网关、包账号 namespace、授权/撤权、聊天审批与应用中心验收；发布检查见[开发顺序和验收](./KimiCode-for-fnOS-设计方案.md#五开发顺序和验收)。

## 不可放宽的安全与数据边界

- 控制面板与管理 API 仅接受可信飞牛网关的 Unix 连接，逐请求验证管理员。独立 Kimi Web 反代默认端口 5494，仅接受内网连接；鉴权可开关，公网访问明确建议鉴权与 HTTPS。TCP 入口不信任飞牛身份头、不暴露管理/授权接口；HTTP 与 WS 共用来源和访问校验。引擎固定 `127.0.0.1` 随机端口，内部令牌始终启用且只留后台，已存凭据不回传浏览器、日志或导出。
- 工具仅访问有效授权工作区集合、必要只读工具和专用临时目录；会话绑定所选工作区与 `fnos` 环境，禁止退化为 `local`。API、文件工具、Shell/子进程及软链接均须受约束，不能用 cwd 或普通文件权限代替系统隔离。
- 打开、续聊、审批、列表和 WS 事件都校验归属。新增/撤销/失效授权须关闭旧连接、作废旧审批并确认旧实例及子进程退出后重载；原生工作区切换不重启，重连不重放未完成命令。
- 新会话默认手动审批；用户可显式选 `manual/auto/yolo`，已有会话省略字段时保留当前模式。原生接口按字段、路径和动作约束，不以整类 403 代替适配，也不删除校验伪造可用性；详见接口安全约束。
- 版本共享私有 home；停止服务后切换，仅在临时副本预检，失败保留原选择和数据。FPK 升级在迁移前保存可恢复快照，失败中止。解绑、切换、升级、卸载始终保护项目及 `.git`；卸载默认保留私有数据，显式删除也排除项目。
- Worktree 仅对 `runtime=node` 且 `adaptation=fnos-worktree-v1` 的条目开放，路径、恢复和迁移继续受会话策略校验；native/未适配条目不开放。修改上述边界必须有正反向回归。

## 构建与运行易错点

- FPK 按交付批次定版，不按提交、小功能或试构建次数升版；文档、CI、重构、补测及同一里程碑内的修复默认不改 manifest。外发升级包才统一确定里程碑/修订号，已交付号不回退或重用；开发包用独立 `FPK_OUT`、commit 和 SHA-256 区分。见[版本与交付节奏](./KimiCode-for-fnOS-设计方案.md#版本与交付节奏)。外壳与引擎独立迭代，受管引擎关闭自行更新。
- 构建需要 Rust musl target、musl C 编译器、fnpack、Python 3、git、Node 和 corepack/pnpm；fnOS Node 可用 `/vol2/@appcenter/nodejs_v24/bin`。只配置 `CC_x86_64_unknown_linux_musl`，不要覆盖 rustc 链接器或用 `RUSTFLAGS` 改链接；supervisor 必须是 static-pie（ELF DYN），非 PIE 静态程序曾在真机 SIGSEGV。
- 上游源码按锁定提交构建；补丁缓存联合指纹缺失/不匹配须拒绝复用，不擅自重置源码树。构建执行补丁测试、typecheck、lint；默认 `fnpack --nosign`，仅 `FPK_SIGN=1 FPK_KEY=<仓库外私钥> FPK_CERT=<证书>` 显式签名。成品经 `scripts/normalize-fpk.py` 归一化两层 tar 属主、权限和校验值，签名包须另核对证书且不含私钥。不提交构建缓存、依赖或 FPK。
- 引擎安装方式与下载源可显式选择：npm 支持官方仓库和固定 npmmirror HTTPS 镜像，元数据与 SHA-512 始终取自 npm 官方；native 只使用 Kimi 官方 manifest/双重校验和。校验每次重定向和实际版本，npm 另核对唯一适配锚点；显式 npm 缺 Node.js 24.16+ 时拒绝，仅旧 API 自动回退 native。npm/native 用独立版本 ID，可同版本并存，下载源仅作真实来源记录，不改变发布渠道；旧条目保留兼容。项目工具不能写版本库。
- fnOS 的 `cmd/` 与应用文件分开安装：从实际 `cmd_dir` 显式传 `KIMICODE_SANDBOX`，引擎服务/执行器/Web 路径固定到已校验条目，不能从 `TRIM_APPDEST` 推导。
- 沙箱保留 `pivot_root` 隔离；仅私有缓存绑定到 `/tmp/kimi-code` 跨 executor 保存附件，其余 `/tmp` 为独立 tmpfs。只读挂载 fnOS Node，项目已有 `node_modules` 随授权目录复用，不开放整卷。
- QwenPaw 复用代码保留来源头：`gateway_socket.rs` 的私有 Socket/同 inode 清理、`static_files.rs` 的 `openat + O_NOFOLLOW`、`process.rs` 的 PID/启动时间/程序身份核验。根进程退出后仍回收已跟踪后代；不移植 PyPI/venv、Cookie 登录或压缩 JS 字符串替换。

## 协作与故障记录

- 安装失败先取真实任务/status 响应与 fnOS 错误码，HTTP 200 和通用提示不是根因；不要拿另一台机器或 QwenPaw 的成功推断当前包。见[早期安装诊断](./KimiCode-for-fnOS-设计方案.md#早期安装诊断)。
- 子代理仅在获授权时使用，并发最多 2；启用 swarm 前设置 `KIMI_CODE_AGENT_SWARM_MAX_CONCURRENCY=2`，不写成 config.toml 字段，运行中的进程下次启动才生效。
- `[object Object]` 等无信息错误先查会话 `wire.jsonl`、`logs/kimi-code.log`，不猜配额或封禁。首个风控/鉴权信号先查根因；`451 cyber_policy` 立即停止相关调用，不并行重试或换代理；`403 cyber_policy_session_blocked` 停止会话重试，待用户确认解除后再新建会话或重发必要任务。
- 安全审查准确说明自有代码与授权范围，不为绕过审查伪装请求。故障记录只保留错误码、时间、请求类型，不保存密钥、Cookie、完整请求、IP 或账号敏感信息。
