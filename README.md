# Kimi Code for fnOS

在飞牛 NAS（fnOS）上用浏览器使用 [Kimi Code](https://code.kimi.com/) 的应用包。管理页负责下载并启用官方引擎、授权项目目录、启停服务与查看日志；工作台沿用 Kimi 原生 Web，保留聊天、上传、编辑器与工具审批。

- 包标识 `kimicode`，展示名 **Kimi Code**，面向 x86 fnOS 管理员；版本以 [`app/manifest`](./app/manifest) 为准。
- 轻量 FPK：随包只有管理页、supervisor、网关、沙箱与版本安装器，**不内置 Kimi Code 服务程序**。首次使用在「服务版本」在线下载官方稳定版并显式启用。
- 当前交付批次支持开发者签名，不自动宣称正式稳定版；独立域名、多人共用与 ARM 不在首版范围。

## 快速开始

1. 安装 FPK：电脑或手机浏览器在飞牛应用中心「手动安装」选择完整包，或命令行 `appcenter-cli install-fpk /完整路径/kimicode-<版本>-x86.fpk`；然后打开桌面的「Kimi Code 管理」。
2. 「服务版本」：选择安装方式（npm 包 / Node.js 推荐，或原生二进制）与下载源，点「检查官方更新」，下载后点「启用此版本」。下载不会自动启用。
3. 「项目授权」：点「从飞牛选择目录」或手动填写 NAS 绝对路径，再点「核对并新增工作区」。新增授权不移动或复制项目文件。
4. 「服务概览」：点「启动服务」，运行后点「进入工作台」。Kimi 账号可稍后登录，也可在「高级配置」接入自定义供应商。

## 管理页功能面

| 入口 | 作用 |
|---|---|
| 服务概览 | 服务状态、当前引擎版本、进入工作台、启停、Kimi Web 内网访问、应用信息与最近错误 |
| 服务版本 | 安装方式与下载源、在线检查官方更新、下载与本地校验、启用或切换（切换前需先停止服务） |
| 项目授权 | 新增与移除目录授权；移除授权不删除 NAS 上的目录或文件 |
| 高级配置 | 自定义供应商、模型能力与思考档位；已保存的 API Key 不回传浏览器 |
| 管理日志 | 脱敏后的近期运行事件与异常记录 |

控制台只维护授权列表，工作区切换在原生 Kimi Web 内完成。「从 NAS 选择」由随包插件提供，只在飞牛入口可用；独立内网入口不注入该插件，普通附件上传不受影响。

## 目录结构

| 路径 | 内容 |
|---|---|
| `app/` | FPK 清单、桌面入口、权限与共享资源配置、图标与许可 |
| `cmd/` | 安装/升级/卸载/配置回调、生命周期、沙箱启动脚本与版本安装器 |
| `supervisor/` | Rust 管理服务：管理 API、网关转发、授权策略、进程与版本管理 |
| `web/` | Vue 3 + TypeScript 管理页；`web/public/plugins/fnos/` 为 NAS 文件插件 |
| `wizard/` | 飞牛应用中心的安装、升级、卸载向导文案 |
| `patches/` | 原生 Kimi Web 的子路径与实例适配补丁，默认不改变上游行为 |
| `scripts/`、`tools/` | 构建、审计、回归脚本与官方 fnpack 解析器 |
| `.agents/skills/local-dev/` | 本地开发流程技能；任务过程记录写入 `.local-dev/`（不入库） |

## 构建与验证

需要 Linux x86_64、Rust musl target、musl C 编译器、Python 3、git、Node 与 corepack/pnpm；fnpack 由 `tools/resolve-fnpack.py` 按固定摘要解析。

```bash
bash scripts/validate.sh
bash scripts/build.sh
python3 -B scripts/test-fpk-lifecycle.py scripts/out/kimicode-<版本>-x86.fpk
python3 -B scripts/test-engine-candidate.py scripts/out/kimicode-<版本>-x86.fpk
```

`validate` 覆盖源码审计、Python 与 namespace 回归、Rust fmt/check/test/clippy、安装引导状态回归和 Vue 构建。构建默认 `fnpack --nosign`；签名须显式设置 `FPK_SIGN=1 FPK_KEY=<仓库外私钥> FPK_CERT=<证书>`，私钥不入库、不随包分发。开发包使用独立 `FPK_OUT`、commit 与 SHA-256 区分，不覆盖已交付包。

## 安全与数据边界（摘要）

- 管理页与管理 API 只接受飞牛统一网关的 Unix 连接，并逐请求验证管理员。独立内网反代默认端口 5494，只服务工作台子路径，不信任客户端的飞牛身份头。
- 引擎固定监听 `127.0.0.1` 随机端口并始终启用内部令牌；已存凭据不回传浏览器、日志或导出。
- 工具只能访问有效授权工作区，会话绑定所选工作区与 `fnos` 环境。沙箱保留 `pivot_root` 隔离，但不建立独立网络命名空间：工具进程可经 NAS 访问回环与内网服务。
- 关闭内网鉴权后，能连接该入口的人都可使用已授权工作区；公网访问建议启用鉴权并通过 HTTPS 连接。
- 项目文件与 `.git` 始终留在原目录；卸载默认保留应用数据，选择删除也不包含项目。

完整约束见 [AGENTS.md](./AGENTS.md) 与设计方案中的[当前接口安全约束](./KimiCode-for-fnOS-设计方案.md#当前接口安全约束)。

## 文档导航

- [设计方案](./KimiCode-for-fnOS-设计方案.md)：产品行为、应用组成、安装记录与验收。
- [轻量安装与即时试用设计](./KimiCode-for-fnOS-轻量安装与即时试用设计.md)：引擎发现、校验、启用、迁移与恢复。
- [AGENTS.md](./AGENTS.md)：常驻开发约束与验证要求。
- [CI](./.github/workflows/ci.yml)、[PR 模板](./.github/pull_request_template.md)。

## 已知限制与待验

- 版本列表目前只标识「官方 / 已安装 / 使用中」，尚未按设计标注「待适配」或「需升级飞牛应用」。
- npm 安装方式需要 Node.js 24.16+；原生二进制方式暂不支持 Worktree。
- 真机验收（真实飞牛网关、包账号授权与撤权、应用中心安装升级、真实模型聊天与工具审批）按交付批次单独记录；文档中的历史记录不代表当前版本已通过。
