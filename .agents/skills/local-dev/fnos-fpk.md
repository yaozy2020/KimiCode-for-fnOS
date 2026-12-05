# fnOS FPK 专项规则

任务涉及飞牛 fnOS 应用、`.fpk`、应用中心、统一网关或应用授权时适用。最后按官方完整文档核对日期：2026-12-05。开始新任务仍须查看更新日志和相关页面，不能把本文件当作永久有效的接口快照。

## 1. 固定事实与验收范围

- 先读项目 `AGENTS.md`、`app/manifest`、`config/privilege`、`config/resource`、`app/ui/config`、生命周期脚本、向导和 CI，确认包名、版本、平台、Native/Docker 运行方式、入口、依赖及数据目录。
- 记录目标 fnOS、飞牛 App、fnpack 和运行时版本。官方文档说明平台接口与最低版本；项目约定可以增加安全限制，但不能用参考项目或记忆代替当前官方接口。
- 从 [文档索引](https://developer.fnnas.com/llms.txt) 按任务读取相关页面，并先看[更新日志](https://developer.fnnas.com/docs/update-log)。`llms-full.txt` 适合完整审阅，不必每次塞进上下文。发现页面、项目记录和实测不一致时，保留证据并缩小结论，不擅自选择较宽松的解释。
- 把验收写成用户可操作的场景。改动安装、升级、配置或卸载时，同时定义干净安装、重复回调、失败恢复、数据保留或删除等受影响的场景。
- 其他 FPK 项目只用于发现实现方案和风险。复用代码前核对许可证、版本和边界；不能复制其权限假设、端口、目录、签名或真机通过结论，也不能由另一个包的成功推断当前包可用。

## 2. 包结构、权限与数据

- `manifest` 使用当前公开字段：`platform` 取代旧 `arch`；`x86`、`arm`、`all` 必须对应真实产物或镜像架构。按实际测试范围声明 `os_min_version` / `os_max_version`，不扩大兼容承诺。
- 路径优先使用 `TRIM_APPDEST`、`TRIM_PKGETC`、`TRIM_PKGVAR` 等变量，不硬编码 `/var/apps/...` 或从无关路径推导。输入和向导值在使用前校验，密钥不写日志。
- 默认使用专用包用户。不得为了省事让长期 Web 服务以 root 运行；硬件访问优先考虑必要的 `join-groups`，不使用 `chmod 777` 或特权容器绕过权限。
- `data-share` 只声明确实需要由系统创建和用户管理的共享目录。由系统建立目录及 ACL，应用检查实际访问能力，不自行改 ACL、强求固定 POSIX 权限或把账号、会话、令牌等私有数据放进共享目录。
- 授权路径和应用用户 ACL 不等于当前用户权限。文件展示、读取、写入、删除前仍按当前用户检查相应权限。
- 所有外部路径都按不可信输入处理：使用实际文件操作所采用的解码结果，规范化路径，检查真实存储卷与完整目录边界，并防范 `../`、双重解码、前缀伪装、软链接和检查后被替换。不能以 `startsWith('/vol')`、cwd 或普通文件权限代替授权与隔离。

## 3. 入口、网关与开放 API

- 官方在 2026-12-02 移除了 `index.cgi` 方案；新实现不要重新引入。需要系统域名、登录态、静态页面、常驻 API 或 WebSocket 时，优先使用统一网关；独立端口不自动获得 NAS 登录态。
- 统一网关入口同时配置稳定的 `gatewayPrefix` 和 `gatewaySocket`。Socket 只写文件名并位于 `TRIM_APPDEST`；HTTP 与 WebSocket 路由都限制在声明前缀下。该模式忽略 `protocol` 和 `port`，仅为网关服务时不必虚构 `service_port`。
- 独立端口服务的 `manifest.service_port`、入口端口和 Docker 宿主机映射必须一致。多端口及向导变量要求 fnOS `1.2.1200` 及以上，并设置相应 `os_min_version`。
- 只有请求确实来自受控的网关 Unix Socket 时，才把 `X-Trim-Userid`、`X-Trim-Isadmin`、`X-Trim-Username` 作为网关身份上下文。独立 TCP 入口不得信任这些头；网关只证明登录状态，应用仍须逐请求检查管理员、资源归属和业务权限，WebSocket 建立后绑定用户。
- 使用开放 API 前，在 `config/resource` 中只声明实际需要的 `api-scope`。前端 JS SDK 要求 `manifest` 设置 `micro_app=true`，并根据 `isStandaloneWeb` 选择宿主直调或 `openAppAuth`；回调须校验业务 `state`、同源和消息类型，并保留手动刷新路径。
- 后端开放 API 只经官方 Unix Socket 调用。每次从当前进程环境读取 `TRIM_API_TOKEN`，不得持久化、写日志、返回浏览器或嵌入静态文件。主题和语言 `$on` 仅用于 Web 宿主，不能在移动 App 内嵌页或独立浏览器中伪造可用性。

## 4. 生命周期、构建与签名

- 生命周期脚本应可重复执行，并按真实平台顺序测试：`install_init` 在文件安装前，`install_callback` 在文件安装后。不要假设安装前已经存在平台分配的 `target`、`var` 或共享目录，也不要用自行 `mkdir` 掩盖平台布局错误。
- `start` 不仅创建后台进程，还要在合理超时内确认服务就绪；失败向 `TRIM_TEMP_LOGFILE` 写明确、无敏感信息的原因并非零退出。`status` 运行返回 0、未运行返回 3，未知操作返回 1；`stop` 核验进程身份并按项目要求处理后代，不能只按模糊进程名误杀。
- 升级、迁移和切换先定义快照、提交点和失败恢复。失败不得覆盖原选择或破坏用户数据；卸载默认尊重保留选择，显式删除也只能清理允许的私有路径，不能误删项目和共享内容。
- 从官方页面获取 fnpack，并按项目已有锁定机制核对工具身份。调试可用 `fnpack build --nosign`；正式上架使用当前开发者有效证书签名。私钥保留在仓库外的受控位置，不提交、不随包分发、不进入日志。
- 签名后不得再修改包内容或做会改变签名覆盖内容的归一化；有变化就重新构建签名。一次性自签证书只能验证本地密码学完整性，不能证明平台信任、证书有效或未注销、开发者与应用归属。
- FPK 按项目交付批次定版，试构建不自动升版。开发包使用独立输出目录并记录摘要，不覆盖已交付包，不把未签名开发包描述成正式稳定版。

## 5. 分层验证，禁止跨层外推

1. **源码与单元回归：** 运行项目标准检查和受影响场景的正反向用例。缺陷先在同入口复现，不能靠跳过审计、放宽权限或删除断言转绿。
2. **实际 FPK：** 对最终包检查两层归档、元数据、可执行位、资源和签名；从包内取出真实脚本验证生命周期，而非只测源码副本。安装阶段测试必须覆盖平台目录尚不存在的真实顺序。
3. **真实运行入口：** 用实际服务、API 和浏览器验证用户流程及负向权限场景。测试替身、模拟身份、本地网关和普通 Linux 结果必须明确标注，不能替代真实飞牛网关、包账号 namespace 或平台 ACL。
4. **真实 fnOS：** 按改动范围验证干净安装、启停/重启、升级、保留或删除卸载、管理员/普通用户、授权/撤权、HTTP/WS 和最终签名包。需要外部账号或模型时另列真实调用与审批结果，未运行就写待验。

失败时先保留真实响应、错误码、命令和退出码。HTTP 200、通用安装失败提示、进程已创建或另一个项目成功都不是根因证据。不得通过关闭平台校验、更换信任源、无限重试或伪造接口可用性清障。

交付记录至少包含：FPK 路径与 SHA-256、签名状态、fnpack 版本、目标 fnOS/App 版本、验证入口、已验场景和逐项待验范围。用户只确认“安装成功”时，就只记录安装成功，不能扩展为升级、聊天、审批或全部功能通过。

## 官方文档导航

- [Manifest](https://developer.fnnas.com/docs/core-concepts/manifest) · [框架与生命周期](https://developer.fnnas.com/docs/core-concepts/framework) · [环境变量](https://developer.fnnas.com/docs/core-concepts/environment-variables)
- [应用权限](https://developer.fnnas.com/docs/core-concepts/privilege) · [应用资源](https://developer.fnnas.com/docs/core-concepts/resource) · [应用入口](https://developer.fnnas.com/docs/core-concepts/app-entry)
- [统一网关](https://developer.fnnas.com/docs/core-concepts/gateway-registration) · [应用签名](https://developer.fnnas.com/docs/quick-started/app-signing) · [fnpack](https://developer.fnnas.com/docs/cli/fnpack)
- [开放 API 调用方式](https://developer.fnnas.com/api/calling) · [授权与文件](https://developer.fnnas.com/api/authorization/overview) · [文件权限检查](https://developer.fnnas.com/api/authorization/file-acl) · [错误码](https://developer.fnnas.com/api/error-codes)
