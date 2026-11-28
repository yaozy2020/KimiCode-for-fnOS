# KimiCode-for-fnOS 开发指引

## 仓库现状

仓库已进入可构建、可联调的候选阶段。当前包含 Rust 管理后台、Vue 管理页、适配子路径的 Kimi Web、namespace 沙箱和 x86 FPK 构建与生命周期脚本。真实 Kimi 2.7.3 HTTP/WebSocket 代理、会话深链和 `exec-server` 项目隔离已在本地成品链路验证。

**当前提供统一网关候选模式，不等同正式发布。** 子路径、沙箱、核心会话环境绑定、列表过滤和 WebSocket 校验均已实现并在本地正反向验收。未签名调试 FPK 通过 `KIMICODE_WORKSPACE_CANDIDATE=1` 开放生产链路，供真实飞牛网关验收；正式签名构建会被构建脚本拒绝。管理 API 的 `workspace_available` 和 `workspace_message` 必须反映真实能力。

## 实机安装验收记录

- 2026-11-28 在独立测试机 fnOS `1.2.1102`（Linux x86_64）上，当前候选 FPK SHA-256 `1718080c797b5aed24b82d2a842b92ae39a257832bc46b5b90b7a239cba78b3d` 经 `appcenter-cli install-fpk` 完成安装并自动进入 `running`，随后 `stop → stopped → start → running` 通过。
- supervisor 以独立 `kimicode` 包账号运行，统一网关 UDS 已建立。直接访问 `/app/kimicode/` 无身份头返回 403；注入测试管理员身份头后管理页 200，`/api/status` 返回 Kimi 2.7.3、`workspace_available=true` 和停止状态。该项只覆盖安装、启停和网关基本链路，不替代桌面登录、真实聊天、项目授权和升级验收。
- 用户随后确认：同一候选 FPK 经 **WebUI 安装成功**，手机 APP 此前提示安装失败。后续在独立测试机上，APP 通过“选择 NAS 文件”安装同一 FPK 成功并进入 `running`，因此 CLI、WebUI 和 APP + NAS 三条安装路径均已有成功证据。
- 测试机的 APP 直接手机上传曾返回 **HTTP 408**，仅留下约 5.3 MiB 临时文件，而完整包约 74 MiB；改选 NAS 完整文件后成功。该证据说明大包直传可能超时，QwenPaw 较小包正常与此一致，但不把它反推为主 NAS 每次失败的唯一根因。
- 安装指引优先使用 WebUI、`appcenter-cli install-fpk`，或 APP 选择已完整上传到 NAS 的 FPK。主 NAS 的 APP + NAS 路径仍失败，不能用测试机成功覆盖该结果。
- **主 NAS 根因证据（fnOS 1.2.1202）**：APP 失败时后端 `CommonController.Status` 返回错误码 **10900**；本机前端将其定义为 `Package verification must be refreshed and confirmed again`。WebUI 成功日志在包内容校验前包含未签名包的授权确认，APP 日志没有该确认且未进入包内容校验。前端会对 10900 刷新安装信息、再次确认签名状态并重试，APP 当前未完成这套流程。
- 因此当前 APP 失败是未签名候选包与手机端确认/重试流程不兼容，不是 FPK 损坏或清单字段错误。修复方向是使用平台信任的开发者证书生成正式签名包，或由平台修复 APP 的 10900 流程；不得通过关闭校验或修改包内容绕过。测试机 fnOS 1.2.1102 的 APP 成功不能代表主 NAS 的 1.2.1202 行为。
- **当前无法取得平台信任证书，APP 内安装明确列为不支持。** 未签名候选的安装文档以电脑 WebUI、手机浏览器 WebUI 和 `appcenter-cli install-fpk` 为准；选择 NAS 文件不能规避 10900。安装后 APP 可继续作为使用入口，不能把“APP 内不能安装”写成“APP 不能使用”。具体用户指引见[设计方案](./KimiCode-for-fnOS-设计方案.md#当前候选包的安装方式)。
- 2026-11-29 在独立测试机 fnOS `1.2.1102` 上，保留数据卸载旧版后干净安装 `0.1.5` 候选包，SHA-256 为 `b944537bda8915775fc9897b788f6e70a788cf9568076a163ab45931a0b898fc`。通过真实桌面重新授权 `/vol1/1000/kimicode-validation`，管理页显示已授权、可读写，启动后健康检查通过；未登录 Kimi 也可跳过可选引导并进入原生工作台。浏览器成功建立 `/app/kimicode/web/api/v1/ws`，收到服务端心跳帧，未出现 403、socket error 或意外断开。该项不覆盖真实聊天、流式回复、工具审批和撤权清理。

## 首版范围

- 为 x86 飞牛 fnOS 提供独立 `kimicode` FPK。飞牛统一网关逐请求验证管理员身份，FPK 入口仅允许管理员；不再要求额外的“所有者确认”，也不把 Kimi 登录设为启动条件。用户选择并授权一个项目后直接进入原生 Kimi 工作台。
- 同时只启用一个项目，首版关闭工具自动批准。原生账号设置和可选设备登录不阻塞工作台；独立域名、多人共用、ARM、在线切换 Kimi 版本和管理页录入 API Key 留待后续。

## 从任务到合并

1. **先写可观察的结果。** 对照设计方案、Issue 和已有验收记录，用一句话写清谁在什么入口做什么、应该看到什么。遇到会改变交付范围的取舍，再找需求方确认。跨层功能按可单独演示的场景拆分，标明前置依赖。例如「用户刷新收藏的会话链接后，仍能回到同一会话」就可以单独验收。[设计方案](./KimiCode-for-fnOS-设计方案.md)
2. **用同一入口验证修复。** 先记录能触发现象的最小操作、版本和实际结果，一次只改变一个条件。例如排查手机安装失败时，用同一份 FPK 对比直传和选择 NAS 文件的结果。能自动化时，把复现写成针对公开行为的回归测试，亲眼看到它因预期原因失败。修复后重跑测试和原始场景。仅在真机出现的问题记录脱敏后的操作和结果。
3. **按需求和仓库约定审查 PR。** 作者在 PR 中附上验收条件和实际结果。审查者对照完整差异检查需求是否实现、原有用户是否受影响、项目约定是否满足。涉及授权、项目切换或数据迁移时，由维护者复核失败路径和恢复依据。评审意见写清触发条件、代码位置和影响，同类问题集中反馈。作者记录处理结果，复审聚焦新差异和待关闭的问题。[PR 模板](./.github/pull_request_template.md)
4. **核对将要合并的版本。** 合并前确认 `validate` 和 `candidate` 均通过。主分支有相关变更时，更新合并结果再验。使用 GitHub 合并队列时，CI 会检查队列生成的提交。真机验收记录关联候选包 SHA-256，注明入口、fnOS/Kimi 版本、已通过和仍待验证的场景。正式发布沿用「生产策略与剩余验收」中的条件。[CI 工作流](./.github/workflows/ci.yml)

以上做法取自 mattpocock/skills 的任务拆分、行为测试、故障诊断与评审方法。[上游技能与原文](https://github.com/mattpocock/skills/tree/bbadaa631c37af594e5a05c9cefacd9956136b18/skills/engineering)

## 目录与构建

- `supervisor/`：Rust/Axum 后台，负责飞牛身份、当前项目状态、Kimi 进程组、脱敏日志及 HTTP/WebSocket 代理。
- `web/`：Vue 3 + TypeScript + Vite 管理页，包含首次设置向导、项目切换、服务状态、设备码和日志。
- `app/`、`cmd/`、`wizard/`：FPK 清单、桌面入口、权限配置与安装、升级、卸载生命周期；`cmd/kimi-code-sandbox` 用 user/mount/PID namespace 隔离项目执行器。fnOS 会把外层 `cmd/` 与内部应用文件分到不同目录，生命周期必须从实际 `cmd_dir` 显式传入 `KIMICODE_SANDBOX` 和 `KIMICODE_EXECUTOR_BINARY`，不能从 `TRIM_APPDEST` 推导这两个程序。
- `patches/`：Kimi 2.7.3 的 fnOS Web 子路径补丁及回归测试，默认上游行为不变。
- `scripts/`：锁定官方制品、上游 stable 监测、构建 FPK 和源码/成品白名单审计；`tools/resolve-fnpack.py` 复用 QwenPaw 的官方 fnpack 解析器供 CI 使用。

Node 可来自 `PATH`，飞牛构建机也可使用 `/vol2/@appcenter/nodejs_v24/bin`。构建 FPK 还需要 Rust musl target、`fnpack`、`zstd`、Python 3、Git、Corepack/pnpm 10.33.0 和常用系统工具。

```bash
(cd supervisor && cargo fmt --check && cargo check --locked && cargo clippy --locked -- -D warnings)
(cd web && npm ci --no-audit --no-fund && npm run build)
./scripts/audit.sh --static
./scripts/build.sh
./scripts/audit.sh ./scripts/out/kimicode-0.1.0-x86.fpk
```

`scripts/build.sh` 校验官方 Kimi 2.7.3 压缩包和二进制 SHA-256，缺少制品或校验不符时必须失败。构建通过 `SOURCE_DATE_EPOCH` 固定上游写入 Web 的时间，默认 0，CI 使用当前提交时间；不得让墙钟时间进入候选制品。上游源码固定在提交 `a8f643ad2e7f197d6ec4409b7cdad8a544afad86`，仅允许应用 `patches/` 中的补丁；构建会运行相关测试、类型检查和完整 lint。fnpack 成品必须经 `scripts/normalize-fpk.py` 归一化两层 tar 的 root 数值属主、目录权限及 `app.tgz` 校验值；审计拒绝任何非零 UID/GID 或宿主用户名。默认生成未签名统一网关候选包；当前 `FPK_SIGN=1` 会明确失败，待真机验收并移除候选开关后才允许签名发布。构建目录、上游源码缓存、Node 依赖和 FPK 输出均已忽略，不要提交。

## Kimi 版本升级

- 2.7.3 是当前 FPK 的可复现构建和兼容基线，不是永久禁止升级。用户通过应用中心安装版本号更高的新 FPK 完成升级；当前没有管理页在线更新，也不得在已安装目录原位替换 Kimi 二进制或开放上游自动更新。
- 跟进新版本时必须同步更新 `scripts/kimi-*.lock` 中的官方制品地址及 SHA-256、构建脚本中的版本和源码提交、`patches/` 中匹配的 Web 补丁、`supervisor/src/device.rs` 的设备登录兼容基线以及安装/升级向导文案；提高 `app/manifest` 的外壳版本。缺少其中任一项都不能把新包称为已适配。
- 每个新版都要重新运行上游测试、类型检查、lint、Rust/前端检查、FPK 构建与审计，并在 fnOS 真机验证从上一版经应用中心升级、私有数据快照、原账号和原会话恢复。升级失败不得清除用户项目。
- 后续可增加“检查新版 FPK/适配状态”入口，但检查更新不等于绕过新 FPK 验收；不得把上游最新版本直接标记为兼容。
- `.github/workflows/upstream.yml` 每天读取官方 stable，只为新版本创建一个开放的适配 Issue，不自动修改版本钉或发布。适配提交由 `.github/workflows/ci.yml` 运行静态检查、Rust/前端门禁、真实上游补丁测试和两次 FPK 构建，字节一致后才上传保留 14 天的未签名候选制品；候选仍须人工完成 fnOS 安装与升级验收。正式签名和 Release 在候选门禁解除前不加入工作流。

## 应用中心安装诊断

- 手机端“无法安装 Kimi Code”只是通用标题，不能据此推断属主、包大小、签名或清单根因。先取得 `/app-center/v1/install/task` 和 `/app-center/v1/install/status` 的响应体及 fnOS 错误码；HTTP 200 不代表安装成功。
- 对照已安装的 QwenPaw 只能用于理解接口与平台行为，不能把其他版本或其他包的结论套到当前失败。未获得真实响应前不得继续叠加猜测式打包修复。
- 诊断记录不保存登录 Cookie、Token、完整请求头或客户端 IP；任务 ID 只用于当次关联，不写入长期文档。

## 安全与数据保护

- 生产仅接受可信飞牛网关的 Unix 连接，逐请求校验管理员身份。写请求和 WebSocket 校验来源。平台令牌、Kimi 凭证和内部临时令牌只留在受控后台，禁止进入浏览器、日志或导出文件。
- 在开放生产 Shell、Git 和构建命令前，先验证系统级执行隔离。工具进程只能访问当前授权项目、必要的只读工具和专用临时目录。隔离须覆盖网页 API、内置文件工具、Shell 及子进程和软链接；仅设置工作目录或文件权限不足以建立隔离。
- 打开、续聊和审批时须校验会话所属项目及当前授权。撤权或切换项目时关闭旧连接、作废待审批操作并停止旧实例及子进程，确认退出后才启动新实例。重连和重启不得自动重放未完成命令。
- 账号、设置和会话放在应用私有数据目录，缓存独立存放。解绑、切换、升级和卸载始终保护项目原目录及 `.git`。私有数据迁移前先创建可恢复快照，失败则中止升级。卸载默认保留私有数据，明确选择删除时才清理，且始终排除用户项目。

## QwenPaw 复用边界

- `supervisor/src/gateway_socket.rs` 复用 QwenPaw 的私有 Socket 权限、活动实例检查、stale 替换核验和同 inode 清理。
- `supervisor/src/static_files.rs` 复用 QwenPaw 的 `openat + O_NOFOLLOW` 逐层静态文件打开；Kimi 管理页和原生 Web 共用这条路径，禁止 symlink、目录穿越和超大资源。
- `supervisor/src/process.rs` 复用 QwenPaw 的启动时刻及可执行文件身份匹配。Kimi 运行时会调整进程组，停止时按已核验根进程与 `/proc` 后代关系回收，不依赖组 ID 保持不变。
- 复用文件以文件头记录来源和修改。不要移植 QwenPaw 的 PyPI/venv、Cookie 登录或压缩 JS 字符串替换；Kimi 继续使用自己的协议补丁和沙箱。

## 生产策略与剩余验收

- 新建会话由后台强制写入当前项目、`environment_id = "fnos"`、`environment_cwd` 和手动审批模式，支持当前 `workspace_id`，拒绝跨项目及 `local` 环境。修改这些约束时必须同时做正反向验收。
- 列表、读取、续聊、审批、批量操作和 WebSocket 订阅/事件均核对会话环境；旧 `local` 会话被拒绝。当前工作区信任可操作，其他工作区被拒绝。
- 任意工作区创建、直接文件系统浏览、附件、跨会话搜索、远程宿主及配置写操作在生产策略中禁止，不能为了界面方便重新开放本机旁路。
- 包账号须在实际 fnOS 上验证 namespace、共享目录授权、撤权停止、进程组清理、真实聊天和允许/拒绝审批。候选模式只用于这些验收；完成前不得签名发布，也不得把候选包称为正式首版。

## 子代理与安全审查协作

- 子代理返回 `[object Object]` 等无信息错误时，先查会话的 `wire.jsonl` 和 `logs/kimi-code.log`，不得直接判断为配额、框架故障或账号封禁。
- 上游返回 `451 cyber_policy` 时立即停止当前安全相关调用，不并行重试、不更换代理重复提交。出现 `403 cyber_policy_session_blocked` 时停止该会话内的重试，待用户确认解除后使用新会话或重新发起必要任务。
- 安全审查任务必须准确说明这是本项目自有代码、授权范围内的防御性测试，目标是限制凭证、目录和进程访问。保持内容真实，不为绕过审查而伪装或改写请求。
- 本项目 AgentSwarm 同时运行上限为 **2**。启动 Kimi Code 前设置 `export KIMI_CODE_AGENT_SWARM_MAX_CONCURRENCY=2`；该变量由官方环境变量文档定义，不要写成无效的 `config.toml` 字段。运行中的进程需在下次启动后应用，并在任务中主动保持同样上限。
- 首个风控或鉴权信号出现后先查明根因，避免所有子代理重复触发同一策略。
- 记录故障时只保留错误码、时间和请求类型，不记录 API Key、完整请求内容、IP 或其他账号敏感信息。

## 验证要求

- 以[设计方案](./KimiCode-for-fnOS-设计方案.md)为实现依据。每次变更后运行上述构建和审计，并用真实 API 或浏览器调用验证实际场景，不只检查模块能否导入。
- 在 x86 fnOS 真机上使用包账号、一个测试管理员和两个测试项目验收，记录 fnOS 与 Kimi 版本。检查设备码登录及重启后的登录与会话、页面刷新、流式回复、允许与拒绝审批、项目读写和 Git、跨项目及凭证访问拦截、撤权和切换后的进程清理。
- 发布前从应用中心安装候选 FPK，在桌面浏览器和飞牛手机端走通主要流程。验证端口冲突不会连错实例、断线重连不重复执行、日志导出脱敏、升级失败恢复和两种卸载均保护项目文件。
- 当前普通 Linux 验证不能替代 fnOS 网关身份、共享授权、真实聊天审批、系统隔离和应用中心安装验收。
