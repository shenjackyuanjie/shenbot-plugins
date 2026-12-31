# 插件市场更新日志

## 2026-12-31 MOSS 生图与跨通道对比

- 生图请求总超时延长至 600 秒。支持按编号手动重试超时、断线及其他非审核失败的生成请求，提醒可能重复计费。禁止重试审核拒绝，按原消息及请求代次防重。
- 本人当前群只有一组待确认图片时，`/image confirm` 一次确认整组，排队前锁定目标。默认展示 4 位编号，兼容旧 8 位，重号时要求明确选择。
- 映册新增 MOSS 通道筛选和配置状态，可按对比任务筛选并排查看同组原图、模型、耗时和失败状态。
- `/image moss` 接入独立文生图通道，固定关闭平台润色。`/image diff` 和 `direct` 模式纯文字默认对比 GPT、Gemini、MOSS，附图或引用图片时仅对比 GPT 和 Gemini。明确预览计费通道，支持单路或整组确认。见[使用说明](docs/codex-image.md)。

## 2026-12-31 绘图后台看板

- 本机映册在任务详情中分行显示完整的发起人 QQ、群号和 Bot QQ，订阅邮箱仍保持脱敏。Windows 可双击 `tools/image_dashboard/start.cmd` 启动看板。
- 映册的请求时间线可展开每次审核与润色，显示本次输入、审核裁决、工具参数、服务商返回的可读思考文本或摘要以及最终输出，不返回整包响应。
- 映册支持跟随系统和手动切换深浅色；画廊与详情缩略图只等比缩小，状态和尺寸移至图下，不裁切、不遮挡。
- 新增[映册](docs/codex-image.md)：在本机按实际归档浏览原图和参考图、筛选任务和查看请求时间线，展示脱敏订阅账号、绘图开关与通道配置。独立只读运行，无需重启 Bot。

## 2026-12-31 0.10 构建入口迁移

- `shenctl` 迁至相邻的 `ica-bot` 工作区。请在 Bot 根目录构建和启动，新清单按该目录填写。业务库、升级锁与 Git 更新仍在插件仓；已有清单不自动迁移。见[构建与验收](docs/shared-host.md)。

## 2026-12-31 0.10 深度清理、去耦合与原生插件统一

- **依赖解耦与宿主改进**：断开 `ext-common` 对 `shenctl` 的反向依赖（不再把 CLI 依赖编入常驻 `shen_engine`），升级器自动定位 `native-plugins` 工作区并以逻辑插件 ID 发起构建；抽出共享 `ext_common::dsh` 断开 `image` 对 `codex` 的跨业务插件耦合；`host` 支持 `--help`、启动时自动清理 `.loaded/` 未占用历史影子副本并移除过时保留词；原生宿主和 `ds-monitor` 的 `windows-sys` 直接依赖已统一到 `0.101.0`，Tokio 更新到 `1.55.1`。
- **DS Monitor 构建**：直接编译 `web_craw` 0.7.7 的原生入口，删除旧 SDK 的源码改写；保留信任清单与摘要验证。原有清单请移除参数中的 `serve-ica`，命令和权限保持 0.10 行为。
- **原生插件全面对齐 0.10 SDK**：同步 `HostSnapshot`、`Image::from_bytes` 进程内直传（移除 `image` 与 `noticer` 的临时文件/Base64 绕行）与独立 `on_system_message` 回调；修复 `noticer` 启动警告 `if/else` 反转 Bug；`admin` 签到、`noticer` 与 `query` 的 `/sr` 接入 `CommandRegistry`；`codex` 轮询迁移至 `HostClient::spawn`；`codex`、`image`、`namer` 接入 `ServiceStatus` 供 `/admin services` 查询；移除死代码 `build-shared.ps1`、`bootstrap/` 与 `admin::state::connection_snapshot`。
- **清理停用 Python 插件、破损测试与冗余依赖**：删除全部 9 个 `*.py_disable` 插件、孤立字体 `NotoSansMonoCJKsc-VF.ttf` 与 8 个已失效测试；将旧 `plugins/namerena.py` 移至 `tools/namerena.py` 消除与原生 `namer` 的 ID 冲突；精简 `requirements.txt` 零引用依赖，更新 `shenbot_api.py` 至 `0.10.0` 并清理过时/重复文档。

## 2026-12-30 0.10 共享服务

- 同步 Bot 的消息、房间成员与权限服务。Python 高层动作绑定当前回调连接；房间、好友、群与跨房搜索结果按 `allow_rooms` 过滤。隔离验收新增 Python 与原生共存、成员回包、越权拒绝和重连测试。

## 2026-12-30 0.10 单进程原生版

- `shenctl` 整组构建 `shenbot`、引擎及业务库。移除独立插件、NDJSON、共享子进程启动器和分散清单。旧部署需在新目录整组迁移，配置、回环验收与回退见[部署指南](docs/shared-host.md)。
- 状态、缓存和管理使用 Bot 内置插件；现有业务库直接调用同进程服务。保留单库重载、摘要检查和失败恢复，原生崩溃不再与 Bot 隔离。

## 2026-12-30 0.10 命令与服务

- Admin、Codex、Image、Namer 迁移命令注册表，保留别名、权限和原始参数语义。Admin 新增 `/admin services`，读取同一共享进程内 Query 本代计数和 Noticer 队列状态。
- 与对应的 0.10 Bot/SDK 同步整组重建。服务在切换活动代时一起替换，独立插件不提供跨进程服务发现。

## 2026-12-30 适配 shenbot 0.10

- 共用 Bot 仓库的 `shen-runtime` 管理共享插件。宿主仍负责清单和 DLL/SO 工厂，旧管理器已移除；系统消息、授权、回退和独立 stdio 保持原行为。
- 六个原生插件使用 `ext_common::upgrade!`，构建策略和 Git 快进迁入 `shenctl`。Noticer 定时清理由实例作用域取消，服务和发送队列仍显式排空。
- 升级时同时检出两仓 0.10 代码并在新目录整组构建，不能单独替换旧引擎或业务库。详见 [部署步骤](docs/shared-host.md)。

## 2026-12-30 Linux 共享宿主

- 支持 glibc Linux 的同工具链动态链接、按摘要换代及旧映射保留。Windows 和 Linux 使用相同的 `shenctl` 和离线验收入口；详见 [发布与回退](docs/shared-host.md)。

## 2026-12-30 原生插件 Linux 环境适配

- Codex 在 Unix 使用本机家目录，名竞跳过没有执行位的引擎并在切换目录前固定程序路径。

## 2026-12-30 shenctl

- 新增 `shenctl build [插件 ID]`，统一整组构建、单插件兼容检查及发布。默认随宿主部署，旧 PowerShell 命令仅转发。

## 2026-12-30 Windows 共享插件宿主

- 新增锁步 Rust 动态库部署与独立子实例管理，原有五个 ext、名竞及可选监测处理器可共用同一进程和运行时。提供 [迁移与回退](docs/shared-host.md)、独立构建脚本和离线联调。

## 2026-12-30 共享监测适配器

- 增加 `ds-monitor-ext`，在构建时校验指定的外仓源码。共享模式由同一宿主挂载命令和监听器，保留原业务 watch 进程；自动发布和外仓自升级默认不接入。参见 [版本及许可要求](docs/ds-monitor-shared.md)。

## 2026-12-30 名竞 Rust 插件

- `namer-ext` 支持独立 stdio 和工厂两种入口，本地属性、队伍、base、评分/战斗、队友评、CQP、DIY 及结构化存档由 Rust 适配。保留原 JS、tswn 引擎与 Python 回退路径。见 [命令与配置](docs/namer-commands.md)。

## 2026-12-30 可复用的原生插件实例

- Admin、Codex、Image、Noticer、Query 增加工厂入口，保留原独立进程模式。日志按实例隔离，强化队列与后台任务退出，Noticer 端口占用和配置错误向管理器报告。

## 2026-12-23 `image-ext` 0.3.2 支持命令消息直接附图

- `/image gpt`、`/image nano` 和 `/image attach` 支持同一条命令里直接附图，也可同时引用另一条带图消息。两处参考图分别登记来源，以后引用命令消息也可复用其中已归档的图片。

## 2026-12-21 `image-ext` 0.3.1 复用过期引用图片

- `/image gpt`、`/image nano` 和 `/image attach` 可复用同一会话里已归档的引用图片，即使 QQ 下载地址已经失效。只新增来源索引，不另存一份图；旧版归档未记录引用来源，无法自动回填。

## 2026-12-20 明确绘图订阅账号与额度查询账号独立配置

- `/image gpt` 的 Codex 订阅账号由 `image.toml` 的 `dsh_account_email` 独立决定：留空跟随 DSH `activeId`，填写后只固定绘图账号；`/codex check` 与自动提醒继续由 `codex.toml` 的同名字段独立控制。补充[绘图说明](docs/codex-image.md)和[配置示例](docs/examples/image.toml)。

## 2026-12-17 `image-ext` 0.3.0 全局生图开关

- 宿主管理员可用 `/image off` 和 `/image on` 同时控制所有白名单群的 GPT 与 Gemini 生图，`/image` 显示状态。关闭时取消排队，不自动恢复；在途生成仍会回图。关闭状态跨热重载和重启保留。

## 2026-12-17 原生插件支持管理员自助升级

- `admin-ext` / `query-ext` 0.1.1、`noticer-ext` 0.5.1、`codex-ext` / `image-ext` 0.2.1：新增 `/<插件ID> upgrade [git]`，由 SDK 统一校验宿主管理员并互斥构建；加 `git` 先快进更新。构建成功才请求热重载。
- 清单示例开启 `allow_self_reload`。已有部署先同步相邻 `ica-bot` 的 SDK，按[部署说明](README.md#管理员升级原生插件)更新清单并重启宿主。

## 2026-12-17 `image-ext` 0.2.0 支持 Gemini 高画质和独立 8K

- `/image nano` 与 `/image gemini` 支持 `--max`（4K + HIGH）、`--thinking` 和 `--res`。8K 仅由显式 `--res 8K` 或 `--res8k` 开启；`/image set` 可调整，确认后按已保存的档位生成和重试。GPT 的 `--max` 仍为 Sunburst + max。
- 预览标注高分辨率费用与耗时；适配 8192×8192 原图存档，超过 32 MiB 时仅压缩发送副本。详见[绘图说明](docs/codex-image.md)。

## 2026-12-17 `image-ext` 0.1.2 更新 Nano Banana 3 等待提示

- 纳入新增样本后，Nano Banana 3 的预计生成时间从 10–20 秒调整为 10–25 秒，其他通道不变。

## 2026-12-17 `image-ext` 0.1.1 校准生图等待提示

- 确认和手动重试时，按已确认的图片模型和通道显示历史生成耗时范围，不再统一提示 1–2 分钟。没有历史样本的组合仍显示 1–2 分钟。

## 2026-12-17 绘图从 `codex-ext` 拆为独立插件 `image-ext`

- `/image nano` 和 `/image gemini` 接入 Google AI Studio Key，默认 Nano Banana 3，支持文生图与引用改图。按任务冻结模型、画幅和后端，不回退 GPT；按真实 MIME 发送 JPEG、PNG、WebP。

- `codex-ext` 0.2.0 保留订阅查询和提醒；旧绘图命令只返回迁移提示。请另装 [image-ext 0.1.0](docs/codex-image.md)，以 `/image gpt <描述>` 新建，`/image confirm` 等操作既有任务。
- GPT 仍按 `image_backend` 使用 Codex 订阅或 OpenAI 图片 Key，审核、润色、原群确认和 PG 存档不变。支持沿用旧配置或独立维护 [image.toml](docs/examples/image.toml)。

## 2026-12-15 `noticer-ext` 升级到 Noticer 0.5.0 单账号协议，支持 `/v1/ask` 提问与 SSE

- `noticer-ext`（**0.4.2 → 0.5.0**）：
  - - 新配置格式 `[noticer]`：`token` 为单账号 Bearer 令牌（必填），`host`/`port`、`queue_capacity`、`send_timeout_seconds`、`retry_attempts`、`retry_delay_seconds` 与 `max_body_size_bytes`、`max_image_size_bytes`、`max_image_count`、`max_total_image_size_bytes`、`max_queued_image_bytes`、`idempotency_ttl_seconds`、`idempotency_max_entries` 的默认值和硬上限对齐 CPUI 内建 Noticer；房间写在 `[noticer.rooms.<别名>]` 的 `room_id`/`description`。显式 `enabled = false` 时不启动 HTTP 服务。示例见 [noticer.toml](docs/examples/noticer.toml)。
  - - 旧 `[main]`/`[rooms]` 配置继续有效：`auth_token` 与 `direct_token` 都作为同一账号的兼容令牌，两枚都为空时保持旧版免鉴权；房间 `id`/`desc` 与 `room_id`/`description` 两种写法都接受。配置校验失败只记录脱敏日志并跳过 HTTP 启动，不影响插件进程与 `/noticer` 命令回复。
  - - HTTP 对齐 0.5.0：新增 `GET /config`；`GET /status` 新增 `account`（uin/authenticated/online/identity_confirmed/rooms_ready/room_count/ready）、`limits`、房间 `in_directory`、`config_endpoint`，保留 `client_ready` 兼容旧客户端；`GET /ready` 同时要求客户端就绪与队列可用。除 `/`、`/health`、`/ready` 外的端点统一使用 `Authorization: Bearer <token>`，错误体统一为 `{"status":"error","error":{"code","message"},"request_id"}`。
  - - 发送链路：`/v1/send`、`/v1/send/direct` 使用同一账号令牌，直发校验 `room_id` 在当前会话目录内；严格字段白名单、图片文件头与声明 MIME 一致、按配置限额校验、`Idempotency-Key` 同键同内容复用任务/不同内容 409、可配 TTL 与条数上限。宿主明示失败按配置重试；发送超时返回 `504 outcome_unknown` 且不重试；宿主通道关闭直接 `500 send_failed`。单次发送图片超过 8 MiB 仍落临时文件绕开 stdio 帧上限。
  - - 新增提问式上报：`POST /v1/ask`、`POST /v1/ask/direct` 支持 `responders`（正整数 QQ 白名单）与 `timeout_seconds`（默认 300 秒、最长 24 小时），成功响应带 `ask_id`；同房间已有未决提问返回 `409 ask_pending`，容量满返回 `429 too_many_asks`。`GET /v1/asks/{id}` 返回完整快照；`GET /v1/asks/{id}/events` 为 SSE 快照流（先推当前快照、变化重推、终态后关闭）；`POST /v1/asks/{id}/cancel` 取消未决提问且重复调用幂等。
  - - 回复匹配：插件新增订阅 `all_messages` 与 `delete_messages`。机器人自发回显按房间 FIFO 绑定提问消息 ID（普通发送与 `/noticer` 命令回复也登记出站记录）；群聊只认引用该提问消息的回复，私聊认待答期间对端下一条消息；`responders` 之外、已撤回的消息不算回复；首条有效回复定案。宿主连接断开或停机时未决提问转为 `cancelled`，TTL 到期转为 `expired`。
  - - 保留旧兼容入口 `POST /send`（旧错误体 `{"error": ...}` 与弃用 `room_id` 路由）以及群聊 `/noticer`、`/noticer help` 命令，帮助文案更新到 0.5.0。
  - - 与 CPUI 内建版本的差异：外部插件进程只绑定一个宿主账号，不支持多账号与跨账号隔离；`account` 字段由握手与连接事件近似；系统消息不订阅即天然忽略，隐藏消息没有等价事件；宿主对每条消息回调并发调度，回显绑定依赖消息到达顺序。
  - - 验证：`cargo fmt -p noticer-ext`、`cargo clippy -p noticer-ext --all-targets`、`cargo test -p noticer-ext`（状态/配置/发送/幂等重试、提问匹配与 SSE、旧配置迁移、队列背压与优雅停机、stdio 握手与宿主发送回执）。

## 2026-12-15 修复 `codex-ext` 套餐识别与固定 DSH 账号，并移除旧 Python 实现

- `codex-ext`（**0.1.0 → 0.1.1**）：
  - `/codex check` 与额度提醒把 `Prolite`、`pro_lite`、`pro lite`、`Pro-Lite` 等写法识别为 `Pro Lite`；未收录的新档位按词首字母大写展示，缺失或无法识别才显示“未知”。
  - `[main]` 新增可选 `dsh_account_email`：填写后按 DSH 账号库的 `credential.email`（忽略首尾空白与 ASCII 大小写）固定查询该账号，不再跟随 `activeId`；找不到、命中多个账号、登录态不完整或已过期时直接报错，不回退其他账号。群消息与日志不输出邮箱，输出标题为“Codex 订阅（DSH 指定账号）”，提醒基准按实际选中的账号隔离；留空保持跟随 DSH 当前账号。
- 移除已停用的旧 Python 实现 `plugins/codex.py_disable`、`plugins/codex_support/` 及 5 个旧测试（`test_codex.py`、`test_codex_poll.py`、`test_codex_clients.py`、`test_codex_image_flow.py`、`test_codex_archive.py`），Codex 功能仅保留原生 `codex-ext`；同步更新使用说明、清单模板注释与验证命令。

## 2026-12-09 `query-ext` 支持邀测链接自动解析与正文链接提取，并移除旧 `hm_market.py_disable`

- `query-ext`（`hm_market` **0.9.4 → 0.10.0**）：
  - 消息包含应用市场应用/专题、游戏中心链接或纯血鸿蒙邀测链接（`/apptest/<inviteCode>`、`/apptest/join/<taskId>`、`/link/invite-test-wap?...`）即可自动提取解析，不再要求链接位于消息开头；支持基本清洗（`trim`、HTML `&amp;`、全角 `？`、尾部粘连中文/标点/表情标记）、单条消息内去重与条数上限，并保持 `/hm` 命令优先。
  - 邀测链接通过 `hm_api_url` 的 `/api/v0/miaomiao/apptest` 与 `/api/v0/miaomiao/invite-test` 查询，展示应用名称、版本号、任务状态、起止时间、支持设备（补充折叠屏 `14`）、简介与测试说明，并对 `/apptest/<inviteCode>` 及 `/apptest/join/<taskId>` 自动拼出 `https://appgallery.huawei.com/link/invite-test-wap?taskId=...` 链接。
- 移除已停用的旧 Python 插件 `plugins/hm_market.py_disable` 及对应旧测试 `tests/test_hm_market.py`，鸿蒙应用市场功能仅保留原生 `query-ext`。

## 2026-12-08 新增 `native-plugins/` Rust workspace 并迁移 6 个 Python 插件至原生 ext

- 新增 `native-plugins/` Cargo workspace（Rust 2024 / `ica-ext-sdk` 0.9.8），提取公共库 `ext-common`（`HostLogLayer` 启动缓冲 + 宿主结构化 Log API，零 stderr 双写）。
- 将原独立仓库 `codex-ext` 迁入 [native-plugins/codex](native-plugins/codex/README.md) 并复用 `ext-common`，更新 [codex.plugins.toml 模板](docs/examples/codex.plugins.toml) 指向 `native-plugins/target/release/codex-ext.exe`。
- 新增 3 个 Rust 原生外部进程插件及清单模板，保持既有 `config/*.toml` 与命令/协议行为兼容：
  - `noticer-ext`（[noticer.plugins.toml](docs/examples/noticer.plugins.toml)）：替代 [noticer.py_disable](plugins/noticer.py_disable)，支持握手即就绪、全部 HTTP 路由与鉴权/幂等/多图校验、`reload_mode = "serial"` 优雅释放端口。
  - `admin-ext`（[admin.plugins.toml](docs/examples/admin.plugins.toml)）：合并替代 [group_door.py_disable](plugins/group_door.py_disable)、[bridge_query.py_disable](plugins/bridge_query.py_disable) 与 [sign.py_disable](plugins/sign.py_disable)。
  - `query-ext`（[query.plugins.toml](docs/examples/query.plugins.toml)）：合并替代 [sr_info.py_disable](plugins/sr_info.py_disable) 与 [hm_market.py_disable](plugins/hm_market.py_disable)。
- 将上述 6 个旧 Python 插件归档为 `*.py_disable`（保留 `base.py`、`status.py`、`bmcl.py`、`hyp_vote.py`、`namerena.py`、`score.py`）。

## 2026-12-05 停用旧 Python Codex 插件并切换 ext

- [codex.py](plugins/codex.py_disable) 归档为 `.py_disable`，宿主不再扫描；现行切换为 Rust 原生外部插件 `codex-ext`（`reload_mode = "overlap"`、`drain_timeout_ms = 300000`），清单模板见 [codex.plugins.toml](docs/examples/codex.plugins.toml)。

## 2026-12-05 Codex 原生外部插件模板

- 新增 [codex.plugins.toml 模板](docs/examples/codex.plugins.toml)：配合独立 Rust 原生实现 `codex-ext`（`reload_mode = "overlap"`、`drain_timeout_ms = 300000`），沿用既有 `config/codex.toml` `[main]` 结构与 PostgreSQL `codex` schema v5。
- 当前先保留 [codex.py](plugins/codex.py) 继续在 Python 宿主运行；待真机验收 `codex-ext` 后再将模板复制到 `plugins/codex.plugins.toml` 并归档 `codex.py` 为 `.py_disable`。

## 2026-11-20 停用旧 Python 监测插件

- [ds_monitor.py](plugins/ds_monitor.py_disable) 归档为 `.py_disable`，宿主不再扫描；现行部署使用 Rust ds-monitor 0.6.0+ 的原生 `serve-ica` 外部插件，清单格式见 [模板](docs/examples/ds_monitor.plugins.toml)。
- [监测插件维护说明](docs/ds-monitor.md)改为以原生运行为主，Python 时代的运行副本与更新说明保留作历史参考。

## 2026-11-20 ds-monitor 原生插件清单

- 新增 [ds_monitor.plugins.toml 模板](docs/examples/ds_monitor.plugins.toml)：shenbot 0.9.6 起可把 ds-monitor 作为外部进程插件运行，清单放插件目录、文件名即插件 ID，与同名 Python 脚本二选一。
- [监测插件维护说明](docs/ds-monitor.md)补充原生入口、与 Python 版的差异和迁移顺序；Python 插件版本与命令不变。

宿主版本对应 [shenbot_api.py](shenbot_api.py) 的 `__version__`；ICA/Tailchat API 与各插件的 `VERSION` 分别管理。

## 2026-11-19 名竞评分（0.13.0）

- 新增 cqd、bcp、fzp、dp，分别是 cqp、cp、fp、wcp 的别名。支持命令存档与历史重算。
- 队友评支持同一行或多行输入 `A+B`。按两人组队后的属性和技能冻结 A，只有 A 和预设队友参战。
- CQP 直接评测原始选手和带权靶子，保留镜像组合的 50% 规则。队友评同样使用原始靶子。
- PF 将 tswn 的逐项结果整理成与 JS 对齐的分数行，pp/pd/qp/qd 只显示对应指标。base 将底层属性和技能数组以逗号分隔，放在括号内。

## 2026-11-14 namerena 资产收进 support 包

- [namerena](plugins/namerena.py)：`md5/`、`name_utils/`、`sqrtools/` 从 `plugins/` 根目录移入 `namerena_support/`，根目录只剩入口文件与 support 包。入口与 `namerena_support/history.py` 改为按 support 目录定位 JS 运行时、`tswn-cli` 与快照资产，查找顺序与行为不变。
- `.gitignore` 里本地 `tswn-cli` 二进制的路径同步到新位置，文档的依赖说明随之更新。
- 手工同步过这几个目录的部署需要重新拷一次，或把 `tswn_cli_path` 指到新路径。

## 2026-11-14 优化各插件用户文案并修复 Ruff 告警

- [codex](plugins/codex.py) **0.8.0 → 0.8.1**、[ds_monitor](plugins/ds_monitor.py) **0.5.8 → 0.5.9**、[bridge_query](plugins/bridge_query.py) **0.1.0 → 0.1.1**、[namerena](plugins/namerena.py) **0.12.0 → 0.12.1**、[score](plugins/score.py) **0.3.4 → 0.3.5**、[sign](plugins/sign.py) **0.3.4 → 0.3.5**：简化帮助与错误提示中的防御性表述，改为正面、自然的人话。
- 修复 `codex_support/archive.py` 中 `claim_retry` 缺少 `administrator` 定义的错误，以及修改涉及文件的 Ruff 告警。

## 2026-11-11 DeepSeek 监测可指定更新上报群

- [ds_monitor](plugins/ds_monitor.py) **0.5.7 → 0.5.8**：插件配置新增 `room_id`，填正整数群号后 watch 与一次性 check/analyze/render 的 noticer 通知都直发该群；留空或 0 时继续跟随 ds-monitor `config.toml` 的 room/rooms 广播。
- 直发通道沿用 ds-monitor 的 `direct_url`/`direct_token`；`/monitor` 显示当前上报群，配置不是正整数时忽略并记日志，不把群号写进日志。
- 复用生命周期回归验证配置的群号一路传到 watch 命令，未配置时不追加房间参数。
- 多群上报不改代码：在 noticer 的 `[rooms]` 增加房间名，再到 ds-monitor 的 `config.toml` `[noticer] rooms` 列出，`room_id` 留 0 即按房间广播逐个发送；直发只覆盖一个会话。

## 2026-11-10 DeepSeek 监测先通知再补发分析

- [ds_monitor](plugins/ds_monitor.py) **0.5.6 → 0.5.7**：配套 Rust ds-monitor 0.5.7，说明与检查回执改为“先推送基本信息，同时分析，完成后补发结果”。即时摘要由 Rust 发送，插件不重复转发 stdout。
- 保留检查结果与整轮完成标记分工：前者立即唤醒查询，后者仍在分析和通知结束后触发看板自动发布；复用 stdout 核心回归确认中途基本信息与分析日志不触发发布。
- 更新维护文档的通知时序与生效步骤；需要 `/monitor update` 更新运行副本，单独重载 Python 插件不会改变旧 EXE 行为。

## 2026-11-05 Codex 静态生图支持 Images 2.6

- [codex](plugins/codex.py) **0.7.3 → 0.8.0**：订阅与 API 新任务默认请求 2.6 Flare，任务级 Flare/Sunburst 与 --max 选择 2.6 对应模型；保留已支持的 2.5 别名/快照和历史空快照的原模型，不在确认或重试时自动升级模型、替换后端。
- 实测公共 API 的 2.6 Flare/low、Sunburst/medium 和 Sunburst/max 均返回有效静态 PNG；本轮不接 GIF、SVG 或新增 complexity 参数，不改变尺寸校验。
- 订阅接口对不存在模型名也返回图片，无法验证实际模型；预览明确标为“请求模型”，文档记录该限制，不把 HTTP 200 当作成功切到 2.6 的证明。[双后端实测报告](docs/codex-image-26-test.md)保留耗时、实际尺寸、2.5 对照和无效模型反证。
- 复用两后端核心流程验证 2.6 默认与显式选择，补充默认升级后旧 2.5 草稿仍按冻结模型确认的回归；原子调参与旧模型拒绝规则继续有效。

## 2026-11-02 Codex 成功回图显示用时

- [codex](plugins/codex.py) **0.7.2 → 0.7.3**：成功返回图片的同一条消息增加“已生成图片，用时 xxx.xs”，不额外发送收尾文本；订阅/API、初次生成/手动重试共用计时逻辑。
- 采用单调时钟，统计本次生成请求及响应处理/存档，不含排队、审核润色或回图发送；失败与取消后迟到结果的停止规则不变。复用生成流程回归验证精确用时随图片返回，保留一次确认与取消不回图的核心保护。

## 2026-11-02 Codex 生图帮助分层

- [codex](plugins/codex.py) **0.7.1 → 0.7.2**：`/codex image` 默认只显示摘要与详细帮助入口；`/codex image help` 返回完整命令、参数、模型差异、尺寸与重试/权限/计费规则，无需离开聊天翻仓库文档。
- 两种帮助都本地返回，不占查询冷却、不启动 worker；复用真实命令入口回归，验证摘要与详情正确分派，查询忙时仍可获取。文档同步分层用法；不改变生图、尺寸校验或数据库行为。

## 2026-11-02 精简 Codex 生图帮助

- [codex](plugins/codex.py) **0.7.0 → 0.7.1**：生图帮助改为常用命令与参数速查，保留模型差异、`--max`、推荐尺寸、确认与计费提示；完整审核流程、管理员权限及重试边界留在使用文档，减少群聊长消息。
- 文档区分官方尺寸约束和插件当前 512–2048 的本地范围，补充 16 倍数、比例、总像素、单边上限与实验性分辨率说明；不改动尺寸校验逻辑。
- 复用帮助入口回归，验证查询忙碌和冷却期间普通/生图帮助都立即本地返回，不启动网络 worker。

## 2026-11-02 Codex 支持任务级模型与 --max

- [codex](plugins/codex.py) **0.6.4 → 0.7.0**：创建、direct 与确认前 set 新增 `--model flare|sunburst`；`--max` 无取值，固定为 Sunburst + 质量 max，优先于同条命令的 model/quality 且与顺序无关。普通帮助和生图帮助均补充两个模型的官方定位。
- 图片模型写入任务执行快照，显式 set 时与尺寸/质量/背景同条 SQL 原子更新，保留原后端、端点与审核配置；确认领取后的快照用于回执和生成，retry 不换模型。确认后不能再调参。
- 无需数据库结构迁移或批量回填：现有模型记录不变，历史空快照仍默认 Flare；历史任务显式选模型只记图片模型覆盖，继续走原订阅/DeepSeek 路径。
- 复用核心流程验证命令入口、max 优先级、两后端显式选模型、热重载后调参及模型/参数冻结；更新 PG 原子调参与确认闸门回归，不发真实生图或 QQ 请求。

## 2026-11-02 Codex 只允许 Flare/Sunburst 图片模型

- [codex](plugins/codex.py) **0.6.3 → 0.6.4**：按新要求移除旧模型兼容，两种后端只允许 GPT Image 2.5 Flare/Sunburst 及各自 `-2026-09-08` 官方快照；其他图片模型即使使用 auto/high 也直接拒绝，不自动替换模型。
- 创建、调整、确认均按任务冻结模型检查；历史旧模型任务在消费确认前停止，需要改配置后重新发起。质量档位统一支持到 max，缺省 auto 与 API 尺寸约束不变。
- 离线核心回归覆盖两种后端拒绝旧模型、旧任务调参与确认无法绕过限制，以及 2.5 API 尺寸约束。

## 2026-11-02 修复 Codex API 图片质量上限

- [codex](plugins/codex.py) **0.6.2 → 0.6.3**：API 模式按任务冻结的图片模型校验质量，GPT Image 2.5 Flare/Sunburst 及各自 `-2026-09-08` 快照支持 xhigh/max；较早及未知模型继续限制到 high，尺寸 16 倍数约束与缺省 auto 不变。
- 创建、调整、确认共用模型规则，配置重载不改变已建任务的质量能力；参数原样传给生图与改图请求，不降档、不换模型。帮助与使用说明同步修正，并补充两模型的官方定位。
- 复用离线流程回归验证 Flare max 直出、Sunburst 快照高质量改图和热重载后调整/确认；旧模型的不支持参数仍在收费确认前被拦截，不发真实图片请求。

## 2026-11-02 历史重算支持独立进程稳定分片

- 离线 CLI 新增 shard-count/shard-index，按来源身份稳定分片，支持四个独立进程续算，不重复领取其它分片的输入；非法编号在读取配置或接触数据库前拒绝。
- 分片只影响调度，不改变计算指纹、引擎、资产、轮数与种子；resume 继续跳过已有成功。流程回归验证四片覆盖且无重复、既有成功调用保持不变。

## 2026-11-02 修复 PF 真实指标输出适配

- 修复当前 tswn-cli namer-pf 按名字逐条输出 pp/pd/qp/qd/sum 时被误判 parse_failed；按完整指标周期与输入序号保存，不按名字合并重复输入，兼容旧管道数值行及分隔空白。
- PF 实际调用输入按每个非空行独立建组，不再受普通战斗的空行分队规则影响；残缺指标仍明确失败。新增同名加空行的流程回归，并用虚构 A/A/B、n=1 真实双引擎验证调用及请求汇总全部成功。

## 2026-11-02 namer 历史原始输入离线重算

- 新增离线 CLI：只从只读历史源读取原命令，按当前固定引擎/资产和原命令语义重算，不解析旧回复、不构造假 client、不发消息。默认评分10000轮/pair1000轮，支持筛选、限量、每进程及每请求超时的小批试算。
- 存档 schema v1 → v2：稳定 history_key、原请求时间、account=NULL 与 history_recompute 来源；历史领取短事务清空该 job 旧结果与 calls，再保存当次 started/终态，直接覆盖、不保留多版本、不影响实时数据。
- 同来源独占会话锁与瞬时 writer 所有权栅栏防并发覆盖和旧worker写回，支持 overwrite/resume/retry-failed；resume 限额只计真实尝试。非法输入保留逐行词法，不丢掉其它有效名字或空白。
- 增加覆盖重试、无消息纯计算、非法输入保全与失锁停止回归，并补充命令及覆盖语义说明。

## 2026-11-02 namer 全链路结构化请求存档

- [namerena](plugins/namerena.py) **0.11.0 → 0.12.0**：启用预留 telemetry，新增本地 pg_connection 和 Tailchat 账号归属配置；独立 namerena schema 的 jobs/calls 保存结构化输入、实际引擎输出与按输入/引擎对齐的业务结果，不存命令原文、CLI 文本、完整输出或回复文案。
- md5 包装层同步新增 TypeScript/JavaScript JSON 模式，保留原始累计评分/胜场和实际完成轮数；tswn 使用现有机器输出能力，评分文本集中适配且解析失败显式记录，不虚构有效身份、种子、轮数或完整赢家集。
- 调用前提交 started，记录退出码、耗时、版本、资产摘要与失败；来源唯一键防重复，ContextVar 隔离并发/后台请求，后台真正完成才收尾。缺 PG 保持旧功能并明确警告，已配置的严格存档失败则阻止新计算；结果提交失败保留未完成。
- 核心回归保护 PF 部分成功与同名输入对齐、本地特殊名字存档一致、并发后台归属；PG 随机隔离 schema 联调验证初始化、去重、跨账号隔离和终态不覆写，完成后清理。历史回填不在本次范围。
- [命令说明](docs/namer-commands.md) 补充配置、存档字段、词法输入契约与故障行为。

## 2026-11-01 Codex check 显示月度上限与按上限剩余

- [codex](plugins/codex.py) **0.6.1 → 0.6.2**：用量段改用 **UTC 本月 1 日至今**窗口，并追加 `GET /v1/organization/spend_limit` 的月度上限，输出「本月上限 / 已花费估算 / 按上限剩余（估算）」；上限窗口与已花费同口径。
- 单位换算写清：`costs.amount` 是美元小数，`spend_limit.threshold_amount` 是分（10000 = $100）、`currency` 为大写代码，统一换算成美元展示；文案只写「按上限剩余（估算）」，不出现账户余额。
- 上限接口 404（组织未设置月度预算）显示「组织未设置月度预算上限，可在 OpenAI 控制台 Settings → Limits 设置」；403 缺 `api.management.read` 显示权限提示；两者都不影响已花费展示。权限说明补全 `api.usage.read` 与 `api.management.read`。
- 真实调用确认 `costs` 200、`spend_limit` 走 404 未配置分支；测试覆盖分→美元换算、大写 USD、缺权限与未配置提示、上限失败不影响花费段。

## 2026-11-01 Codex check 附带 OpenAI API 用量

- [codex](plugins/codex.py) **0.6.0 → 0.6.1**：新增可选 `openai_usage_api_key`。配置后 `/codex check` 在订阅额度后追加最近 7 天的组织级已花费（`GET /v1/organization/costs`，按天 bucket 汇总），明确标注「已花费（估算）」而不是余额；没有任何 secret key 接口能查剩余余额，余额只能看 OpenAI 控制台。未配置时零额外请求，输出保持原样。
- 缺 `api.usage.read` 时只给一行可执行提示（需要 Admin key：Settings → Organization → Admin keys）；网络、代理、401、5xx 失败不影响订阅额度展示。结果缓存 5 分钟，沿用 check 冷却与 `openai_proxy`，不重试、不跟随重定向。
- 测试覆盖未配置零请求、已花费汇总展示、403 缺 scope 提示且不影响订阅段；真实调用确认 403 提示路径（当前 key 均缺 `api.usage.read`）。

## 2026-11-01 Codex 密钥改为内联配置

- 两把 OpenAI Key 从独立文件改为直接写在 `config/codex.toml` 的 `openai_text_api_key`（外审/润色）与 `openai_image_api_key`（生图）；删除 `openai_key_file` 配置项与文件读取路径，不保留双通道。`config*` 已被 gitignore，Key 仍不进入提交、日志、异常文本、PG 存档或回执。
- 所选后端为 openai 但对应 Key 为空时只在日志告警并指出字段名，插件照常加载，`/codex check` 与额度提醒不受影响；真正调用 API 时才在消费确认前报明确错误。测试改为断言内联 Key 生效、缺 Key 仅告警、repr 与日志不含 Key，以及默认订阅 + DeepSeek 不配任何 OpenAI Key 也能正常加载。

## 2026-11-01 Codex check 始终查询订阅额度

- 修正 0.6.0 中「切到 API 后端就停止查询订阅额度」的行为：`/codex check` 在两种后端下都走原有订阅查询、缓存与冷却逻辑，输出与订阅模式一致；每两分钟的额度提醒也恢复只按 `alert_groups` 判断，不再看 `image_backend`。
- 订阅额度与 OpenAI API 计费是两条独立链路：API 费用在 OpenAI 控制台查看，插件不查询 API 余额，也不把订阅额度当作 API 余额。帮助与文档同步说明。
- 回归测试改为验证「API 后端下仍启动订阅查询并回传查询结果」，移除原先断言跳过查询的用例。

## 2026-11-01 Codex 支持订阅 / OpenAI API 双后端

- [codex](plugins/codex.py) **0.5.5 → 0.6.0**：新增 `image_backend`（codex/openai）与 `text_backend`（deepseek/openai），生图与文本外审/润色可分别切到 OpenAI 官方 API（独立计费）；默认值保持原订阅 + DeepSeek 行为。API 模式外审/润色用 gpt-6-luna 且 reasoning.effort=high，生图继续用 gpt-image-2.5-flare。
- 新增 `openai_text_api_key` 与 `openai_image_api_key`：两把用途独立的 Key 直接写在本地被忽略的 `config/codex.toml`，插件加载时读取并校验；Key 不进入日志、异常文本、PG 存档、回执与测试快照。新增 `openai_proxy` 支持显式 HTTP 代理（本机直连 api.openai.com 会超时），订阅额度查询链路不受影响。
- API 模式的审核改用 Responses function 工具：严格解析唯一的 `pass`/`nsfw` function_call（arguments 为 JSON 字符串，不读 output_text），`parallel_tool_calls=false` 与本地严格校验都保留；direct 仍只前审一次，润色模式仍是前审 → 润色 → 后审。API 模式参数范围更窄：质量仅 auto/low/medium/high，尺寸宽高需能被 16 整除，创建或调整时直接拒绝。
- `codex` schema 结构版本 4 → 5：新增 `jobs.execution_config`，任务创建时冻结后端、模型、端点与推理强度，确认与手动重试只按冻结值执行，配置热重载只影响新任务；外发前核对请求的 provider/模型/端点，防止串到另一条计费通道。历史任务保持空快照并沿用原 Codex/DeepSeek 路径。
- `/codex check` 与额度提醒始终查询 Codex 订阅额度，不受生图/文本后端选择影响；API 费用在 OpenAI 控制台核对，插件不查询 API 余额。帮助文本说明模式切换、冻结语义与费用归属。补充 401 missing_scope、404 model_not_found 等错误说明，不自动重试或换模型。
- 真实联调（low quality、共 2 次生图）：gpt-6-luna high 外审对普通描述返回 pass、对露骨描述返回 nsfw；gpt-image-2.5-flare 直出 1024x1024 与引用图改图均返回 PNG；两把 Key 分通道调用正常。

## 2026-11-01 Codex 直出只做一次前审

- [codex](plugins/codex.py) **0.5.4 → 0.5.5**：`/codex direct` 不润色，只审核原始描述和参考图一次，通过后仍须手动确认；润色模式保留前审、润色、后审。
- 存档确认闸门支持 direct 的单条前审 pass，不补造后审记录；提示词被改动、任务跑过润色或参考图追加后沿用旧审核时均拒绝冻结草稿。追加参考图后按原模式重新审核。
- 复用现有表结构与确认、手动 retry、取消规则，无需数据库结构迁移；帮助与使用说明同步更新。

## 2026-10-30 Codex 管理员手动强制重试

- [codex](plugins/codex.py) **0.5.3 → 0.5.4**：宿主管理员使用原命令 `/codex retry <编号>` 即可手动强制重试已确认、已实际生成且被上游内容审核拒绝的任务，兼容旧版 generic HTTP 失败记录；普通用户仍不能强制重试。
- 强制领取仍在数据库行锁内校验原机器人、原群、已冻结审核及生成失败记录，保留同一命令防重与每次尝试唯一约束；记录操作人和 forced 标记，回执明确显示“管理员强制重试”。
- 不跳过本地双审核，不修改提示词、参数或参考图，也不关闭上游审核；已成功、已取消和结果不确定的任务不放开。排队中的强制重试可以取消，取消后不再生成，所有重试仍只由新命令手动触发。

## 2026-10-30 Codex 上游错误说明格式化

- 根据 OpenAI 官方错误指南与图片生成指南，将报错改成中文原因、HTTP 状态、上游错误码/类型、相关参数、请求 ID、上游原文及操作建议的分行展示，替代整段 JSON。
- 按稳定 code 优先区分内容审核拒绝、预付余额、组织/项目支出上限、组织用量上限、请求过快和模型过载，再按 type、HTTP 状态兜底；未知错误仍展示原始码与说明，不把所有 429 当作频率限制。
- 审核拒绝展示上游公开类别与输入/输出阶段；兼容订阅后端旧 message 中的 safety_violations 字段，明确为上游标记，不据此断言用户描述确实违规。仅改善展示，不增加自动重试或放开停止任务。

## 2026-10-30 Codex 管理员代办修复

- [codex](plugins/codex.py) **0.5.2 → 0.5.3**：修正管理员名单读取位置，从不存在的 `client.admins` 改为 `client.status.admins`；机器人账号与管理员名单取自同一宿主 status，管理员可正常定位、代办本群其他人的任务，账号/群隔离与停止状态限制保持不变。
- 补充真实宿主接口形状的入口回归，防止属性读取失败后把管理员静默降为普通用户；不增加 QQ 群管理员或其他身份的自动授权。

## 2026-10-30 Codex 生图失败重试

- [codex](plugins/codex.py) **0.5.1 → 0.5.2**：新增 `/codex retry <8 位任务编号>`（也支持 `/codex image retry`），手动重试已确认且收到普通 HTTP 4xx/5xx 错误的生图任务（上游内容审核拒绝除外）；原任务号、审核提示词、生成参数及参考图顺序保持不变，不重新润色或审核，重试不受草稿十分钟有效期限制。
- 失败回执展示任务号、HTTP 状态及上游原始错误字段（code/type/param/message，过长截断，不展示认证头、请求体或图片）；可重试时附手动命令及再次消耗额度的说明。`moderation_blocked` 明确停止，历史笼统 HTTP 错误同样识别；超时、断线、成功响应解析失败等不确定结果不重试，所有失败都不自动重发或换模型。重试沿用生成并发队列及账号/群/本人权限，管理员可在原群代办；排队重试可取消，取消后不再生成。
- `codex` schema 结构版本 3 → 4：生成唯一约束改为“每次确认或显式重试最多一条生成请求”，每次尝试独立归档；原子领取与消息来源去重防止并发重试及失败后重放旧命令重复消耗额度。生图服务首次使用时自动初始化或迁移，不覆盖历史数据。

## 2026-10-26 Codex 生图命令

- [codex](plugins/codex.py) **0.4.0 → 0.5.1**：新增 `/codex image` 系列命令，前审、润色、后审通过后展示提示词，本人确认再生图并引用当前消息回图；可引用一张图片改图。
- 前审、后审关闭思考并使用 `tool_choice=required` 的 pass/nsfw 工具，润色单独启用 `reasoning_effort=high`；两次审核分别归档，任何异常都不进入生图。
- 单槽位执行，10 分钟草稿、账号/群/发起者三方绑定、确认只消费一次；结果不确定时不自动重试。
- 生图与审核请求全部先落 PG 再外发；图片保存二进制，认证字段不归档。
- 新增命令分派、审核拦截、确认一次生成与忙时拒绝的离线回归，以及真实 DS 审核、润色与订阅生图各一次连通性验证（生图 1/10）。
- `/codex` 帮助同步为“Codex 帮助”：补上 `direct` 子命令、`/codex image help` 入口、提醒群限制与尺寸参数范围；插件名改为“Codex 订阅与生图”，描述覆盖查询、生图与提醒群。
- 新增 `alert_groups` 配置：额度自动提醒只发指定群（支持多个）；留空沿用 `allowed_groups`，白名单里其他群仍可手动 `/codex check`，提醒进度仍按群独立记录。
- 插件日志改走宿主 `shenbot_api.info/warn`：生图各阶段与额度自动轮询的失败提示进入 Bot tracing 日志（带时间戳与级别），不再直接 `print`；`shenbot_api` 同步声明 `debug/info/warn`（宿主 0.9.7 起提供）。
- 生图子命令支持省略 `image` 前缀：`/codex confirm`、`/codex cancel`、`/codex status`、`/codex set`、`/codex attach`、`/codex direct` 与带前缀时等价。
- 预览补回 `/codex attach` 提示：引用带图片的消息即可给待确认任务追加参考图。
- 预览的编号只出现在标题行，命令保持短形式并提示“需要指定任务时带上开头的编号”；`direct` 模式不再复述用户原话，只标注模式与参数。
- `/codex image status` 不带编号时列出最近 5 条任务（任务号、状态、创建时间），失败提示也直接带上任务号，不用先自己记编号。
- 润色 `max_tokens` 由 2048 提到 10000（上游实测接受），避免 high 思考占满预算导致 `finish_reason=length` 被截断；审核或润色解析失败时同时归档响应正文，便于定位是截断还是格式问题。
- `/codex image confirm|cancel|status|set|attach` 支持省略编号：本人在当前群只剩一个待确认任务时直接操作它，有多个则列出现有编号；宿主管理员可用 `confirm`/`cancel` 代办本群其他人的任务，账号与群仍然强制匹配，回执标注“管理员代办”。
- 新增 `/codex image attach <编号>`：引用带图片的消息即可给待确认任务追加参考图；参考图参与审核，追加会作废旧草稿并重跑前审与后审，沿用原任务的润色/直出模式，返回新预览。
- 支持一条消息引用多张图片：最多 5 张，按引用顺序存档、送审并一起作为改图参考；`job_assets` 增加 `position`，主键扩为 `(job_id, role, position)`，`codex` schema 结构版本 2 → 3 自动迁移。
- 生图改为名额池：同时最多 `image_concurrency`（默认 3）个生成，超出排队，等待超过 `image_queue_limit`（默认 5）才拒绝确认；创建任务、审核、润色与调整参数不再被生成阻塞。插件卸载时排队的确认按取消处理。
- 新增 `/codex image set <编号>` [--size WxH] [--quality 级别] [--background 模式]`：创建任务后、确认前可调整生成参数，只合并给出的键且不接受描述文本；确认后拒绝修改，预览与生成保持一致。参数调整记入 `events.params_updated`。
- 生图支持 `--size 1024x1536`、`--quality low/medium/high/xhigh/max`、`--background transparent/opaque`，可写在描述前后，缺省 auto；参数在创建任务时冻结进 `jobs.image_params`，确认命令不接受参数，预览展示的取值就是最终请求值。
- `codex` schema 结构版本 1 → 2：初始化时自动补 `jobs.image_params` 列，不改动已有任务，重复初始化保持幂等。
- 新增 `/codex image direct <描述>`：跳过润色，前审与后审仍各自独立执行并都作用于原始描述，预览标注“直接生成（未润色）”；其余确认、冻结与回图流程不变。
- 确认后立即回执“正在生成”，生成完成直接以引用消息回图；去掉生成后多余的“已生成图片并发送到当前群”文本，确认时不再出现长时间无反馈。
- 生图从创建任务到投递原图逐阶段输出控制台进度日志：任务短号、审核裁决、带耗时的请求结果、回图字节数；只记录阶段与计数，提示词、群消息与凭据不进入日志。
- 润色指令按有无参考图拆成两条：有参考图时只写“保留……，只改……”，不复述画面内容、不补充原图没有的元素、不臆测看不清的细节、不增删用户没提到的人物与文字，用户要求改哪方面就只写哪方面；没有参考图时写清主体、场景、构图、风格、光影与画幅。两条都只给通用写法，不按措辞区分意图，也不输出 `--ar`、`--v` 等平台参数。
- 润色产物不再写“无裸露”“画面健康”“无不良内容”这类合规声明（此前 7 条润色结果里 6 条带）：合规约束只作用于提示词自身，是否放行仍由前审与后审裁决。

## 2026-10-26 Codex 直连协议层

- 引入 OpenAI Python SDK 作为唯一模型 HTTP 客户端，显式关闭自动重试与重定向；DS 使用 Chat Completions，Codex 图片仍走现有订阅后端，不切换公共计费接口。
- 前审与后审请求关闭思考模式并使用 `tool_choice=required`，只提供 `pass`/`nsfw` 两个函数工具；本地仍要求恰好一个合法调用，正文声称通过、多个工具、截断或异常一律不放行。
- 图片请求体中的 Base64 只在发送时存在，归档副本改存 SHA-256 摘要；响应只接受一张严格 PNG，失败不换模型重试。
- 离线验证使用 SDK 真实客户端与 HTTPX2 模拟传输，覆盖 required 审核、拒重复收费请求与矛盾裁决拒绝。尚未接入群命令或调用真实模型。

## 2026-10-26 Codex 持久存档基础层

- 新增独立 `codex` schema 的任务、逐请求、事件及图片二进制归档，连接由本地配置提供，不依赖 DSH 运行时或 profile。认证字段不存档，驱动错误不透传。
- 增加双独立审核闸门、冻结草稿、账号/群/本人原子确认及每任务单次生成约束；图片按摘要去重并实际保存 `bytea`，不只留路径。
- 通过真实 PG 临时 schema 验证确认并发、跨群隔离、重放防重、未知结果不重新生成及图片持久读取。详见 [存档说明](docs/codex-image.md)。此提交仅为基础层，尚未接入群命令或真实生图。

## 2026-10-26 Codex 子命令整理

- [codex](plugins/codex.py) **0.3.0 → 0.4.0**：`/codex` 改为本地帮助，保留 `/codex help`；手动额度查询改为 `/codex check`，仍共用原有查询槽位、冷却、限流与卸载保护。
- 帮助不读取凭据、不联网、不占用查询冷却；未知子命令不触发额度查询。生图规划使用 `/codex image ...`，本次尚未接入或启用。自动额度提醒保持两分钟及原有 reset 规则。
- 同步 [使用说明](docs/codex.md) 与入口回归，验证白名单边界、帮助在查询期间可用及未实现生图命令不会误查额度。

## 2026-10-26 Codex 帮助与 reset 提醒

- [codex](plugins/codex.py) **0.2.1 → 0.3.0**：新增白名单群内 `/codex help`，本地显示查询命令、自动提醒与 reset 规则，不联网、不占用查询冷却。
- 自动额度轮询由十分钟缩短为 **两分钟（120 秒）**，保留原有下降跨档提醒与同周期去重。
- 同账号、同窗口剩余额度比上次上涨时报告 reset，不要求重置时间变化；上次余额非 0% 时附上“浪费了xx%额度😭”。实际余额与周期最低余额分开记录，确保浪费值来自上次实际查询，不重复报告已提醒的下降档位。首次查询和切换账号仍静默建立基准，失败保留记录。
- 更新 [使用说明](docs/codex.md)，复用已有轮询回归，补充本地帮助、reset/未用额度和多群发送进度的关键流程验证。

## 2026-10-24 类型声明同步

- [ica_typing.py](ica_typing.py) 补充宿主已有的 `on_ica_message_candidate` 单快照参数声明及来源边界说明；入口检查同步接受该回调。仅对齐已有接口，不新增消息发送或运行时行为。

## 2026-10-24 其他插件故障修复

- [sign](plugins/sign.py) **0.3.3 → 0.3.4**：最近活跃群的筛选以本次操作时间计算，修复每日状态重置时间较早时，把超过半天/七天未活跃的群也纳入签到的问题。
- [bmcl](plugins/bmcl.py) **2.9.3-rs → 2.9.4-rs**：空榜单正常反馈；HTTP 成功不再依赖 reason 文案；面板请求失败后立即停止，不继续查询版本并重复报错；网络、响应解析与处理异常不再向聊天发送堆栈、原始异常或上游正文。
- [score](plugins/score.py) **0.3.3 → 0.3.4**：每次启用使用独立取消事件，停用后重新启用不再让旧查询回包；仅展示插件控制的固定登录提示，未知异常只记录类别，防止浏览器/上游细节进入聊天。
- 仅为以上已复现故障补充必要流程回归，复用已有成绩查询用例；验证使用隔离替身，不执行真实签到、不打开浏览器、不请求远端业务服务。

## 2026-10-24 测试精简

- 删除重复的命令常量/版本/类型声明快照、提示文案、假数据直通和低风险异常排列；清理相应辅助代码，插件入口只保留必要的 manifest 与 hook 可调用性检查。
- Codex 保留账号/群隔离、实际摘要和倒计时、跨档去重、限流恢复及卸载停止；其他插件保留签到幂等、更新回滚、发布去重、跨房间权限和关键外部格式兼容流程。缩短监测更新、输出与归档测试中的过大异常矩阵。
- 工作区及本仓库 [AGENTS.md](AGENTS.md#测试) 明确只保留最重要、最必要的测试，不以数量或覆盖率为目标，不用巨型参数矩阵掩盖重复。业务插件与本机配置不变。

## 2026-10-24 ds_monitor 0.5.6

- [监测插件](plugins/ds_monitor.py) **0.5.5 → 0.5.6**，对齐 Rust ds-monitor **0.5.0**：
  状态页查询补齐五类独立监测禁用参数，关闭分析与通知出口，避免现场查询顺带抓取、写缓存或补发通知。
- 更新先构建、暂存并备份，旧 watch 继续运行；成功后才短暂停机、原子替换。启动失败或首轮前退出回滚旧副本，
  停止失败保留活进程句柄并禁止覆盖；原先关闭的监测保持关闭，off/unload 撤销排队的开启、检查和更新切换。
- 更新与发布原子互斥占位；发布期间变化合并补一次，连续失败三次真正熔断，手动发布成功后恢复。
  缺部署脚本也纳入失败计数；通知须校验 HTTP 与 JSON 业务确认，部分广播失败不算全部成功，也不因此重复部署。
- 周期标记严格校验完整行、ASCII 非负计数、状态枚举与进程代次；检查结果之后仅消费一次完成标记。
  状态查询保留退出码、超时、跳过和缺失结论；指纹失败不再显示成“无事发生”，暂停意图与实际进程状态分开展示。
- 显式配置不存在或 TOML 无效时拒绝启动，不再让错误路径触发 Rust 默认配置创建；配置解析诊断不回显原文。
  外置配置运行目录与 Cargo 源码目录分别定位；损坏归档按目标报错，损坏公开索引不伪报全部历史为新增。
- 新增生命周期、状态探测、发布与 stdout/归档四组离线流程回归，覆盖取消交错、失败回滚、熔断恢复及本地 HTTP 确认。

## 2026-10-24 Codex 订阅查询

- [codex](plugins/codex.py) **0.2.0 → 0.2.1**：重置时间后显示距重置还剩几天、几小时、几分钟，手动查询与自动提醒共用；不足一分钟、重置时间已到、缺失或无效时间分别处理，并增加边界回归。
- [codex](plugins/codex.py) **0.1.0 → 0.2.0**：白名单群默认启用每十分钟额度轮询，剩余额度向下跨过 95%、90%、85% 等 5 个百分点档位时提醒；一次跨多档或多个窗口合并发送，首次查询、重置和切账号静默建立基准。同周期去重、失败保留基准、多群分别跟踪发送进度，复用宿主 Scheduler 与连接代际检查；不依赖收到聊天，不保留旧 client。新增轮询、阈值与生命周期回归。
- 新增 [codex](plugins/codex.py) **0.1.0**：仅在配置的白名单群响应 `/codex`，只读复用 DSH 当前 Codex 账号，查询套餐、5 小时/周剩余额度、重置时间与额外 Credits。
- 不增加登录或订阅管理，不保存/刷新凭据、不切换其他来源；DSH 未运行或重启时仍可复用有效登录态，过期时提示到 DSH 刷新。每次重新读取当前账号，失败不回放旧额度。
- 增加后台单查询槽位、可配置超时/冷却、HTTP 429 退避、卸载后旧代不回包、错误脱敏与重定向拒绝；新增 PyYAML 依赖和专项回归测试。配置及边界见 [使用说明](docs/codex.md)。

## 2026-10-23 插件查询体验与缺陷修复

宿主及 ICA/Tailchat API 版本保持不变，以下插件分别递增版本：

- [hm_market](plugins/hm_market.py) **0.9.2 → 0.9.4**：搜索唯一结果直接展示单应用摘要；更多结果提示缩小关键词范围；应用市场直链正确区分 App ID 与包名，趋势查询使用完整 App ID 匹配；排行榜按组保留成功结果并反馈失败或空数据。
- [hyp_vote](plugins/hyp_vote.py) **1.2.1 → 1.2.2**：清空投票仅限管理员并反馈结果；查看投票统一校验 0–23 小时，缺少参数和空结果提供明确提示。
- [sign](plugins/sign.py) **0.3.2 → 0.3.3**：签到预约按群去重，提前改期使旧回调失效，调度失败恢复原预约；跨日保留有效预约但不将预约记作已签到，批量签到和预约回调避免同日重复提交。
- [bmcl](plugins/bmcl.py) **2.9.2-rs → 2.9.3-rs**：别名保留多词节点名并兼容连续空白，命令严格按词路由；帮助不再依赖网络，首次面板查询不重复获取版本。
- [sr_info](plugins/sr_info.py) **0.2.1 → 0.2.2**：严格解析 `/sr info <ID>`，格式错误时返回用法，避免缺少分隔符导致 ID 首位丢失。
- [score](plugins/score.py) **0.3.2 → 0.3.3**：命令入口原子占用查询槽位，避免后台线程启动前的重复排队；启动、查询和发送结果异常时释放槽位。
- [status](plugins/status.py) **0.0.2 → 0.0.3**：查询时以同一时间刷新两个平台的速率窗口，清除静默平台的过期统计。
- [ds_monitor](plugins/ds_monitor.py) **0.5.4 → 0.5.5**：唯一文档变更直接附上 URL；变更清单显示总数与剩余数量，新增 `/monitor last <目标> [页码]`，每页 8 项；本地摘要允许连续翻页，联网及重分析命令冷却保持不变。
- 增加权限、调度幂等、跨日边界、参数解析、部分结果保留、查询占位与清单分页等离线回归测试；整合上游后的完整测试 **123 项通过**，本次改动的 Ruff 静态检查与测试格式检查通过。不调用真实签到、浏览器或远端业务服务。

## shenbot 0.9.6 / ICA API 2.0.6

- 宿主声明由 **0.9.5 → 0.9.6**，ICA API 保持 **2.0.6**，Tailchat API 保持 **2.0.0**；类型签名、hook 和实际插件版本均保持不变。
- Bot 恢复原有 `new_msg`、`set_messages` 和 `messageSuccess` 彩色终端输出；正常业务显示与无效事件的聚合警告分开，接收容错、缓存和插件事件投递保持。
- 同步版本契约与指南；`messageSuccess` 仍是广播提示，不作为单次发送的确定成功回执。

### 名竞小工具 0.11.0

- 新增 `/namer-todiy`：把名字导出成 `+ol:{...}` 覆盖格式，与 Openbox 的 `to-diy` 面板同一套实现，一行对应一组。
- 组内多个号改用 `++` 分隔输出：`+ol:{...}` 的技能强化值本身带 `+`，而单 `+` 拼接的无队伍双号会被 tswn 当成「一个号 + 武器」，回读后只剩一个号。输入侧同理，`mario+luigi` 需写成 `mario++luigi`。
- 同一个组里的同队号先算组队加成再冻结进导出，数字与 `/namer-team` 逐项一致；分成两行输入则不成组、不互相加成。
- 转换复用 `tswn-cli to-diy -f … -o …` 的文件模式（stdout 带 CLI banner，只有 `-o` 写出的文件是纯结果），缺少 `tswn-cli` 时提示配置 `tswn_cli_path`；行数不一致会直接报错而不是静默错位。
- 新增 [namer 命令说明](docs/namer-commands.md)：命令表、外部依赖与配置项、`/namer-todiy` 的导出格式与回读约定。
- 新增 [test_namer_todiy.py](tests/test_namer_todiy.py)：离线用例覆盖分隔符、技能值里的 `+`、行数校验与错误分支；装有 `tswn-cli` 时额外校验真实导出、`++` 往返、组队加成与 `/namer-team` 一致性。

## shenbot 0.9.5 / ICA API 2.0.6

- 宿主声明由 **0.9.4 → 0.9.5**，ICA API 仍为 **2.0.6**，Tailchat API 仍为 **2.0.0**；方法、hook 和插件版本保持不变。
- 同步 Bot 接收兼容说明：历史/引用文件可没有下载 URL，附件 `url` 规范化为空字符串，仍保留 `fid` 与大小；坏可选字段或引用不会连带丢失合法正文。
- `raw_data` 保留完整输入，结构化 getter 返回可用的规范化值；未知接收 @ 标记和无效原时间返回 `None`。关键消息身份、来源房间和更新补丁继续严格校验。
- 无效 Bridge 事件首次警告，同类重复事件每 30 秒最多一次聚合提示，不原样记录消息内容；同步版本契约与 API 指南。

## shenbot 0.9.4 / ICA API 2.0.6

### 版本与 API

- 宿主声明由 **0.9.3 → 0.9.4**，ICA API 由 **2.0.5 → 2.0.6**；旧 `_version_` 别名继续指向宿主版本，Tailchat API 保持 **2.0.0**。
- [ICA 类型声明](ica_typing.py) 同步 Bot 的结构化媒体、引用、时间、规范化 JSON 与协议节点链；区分接收 `at` 标记和发送 mention 数组，消息时间为毫秒，FakeMessage 时间为秒。
- 补齐真实返回消息的历史/关键词/发言人/上下文/图片查询、有界缓存访问、通用 emit/ACK、联系人/系统申请、转发、分片文件与专用 fileMgr 接口。
- 新增 client-first `on_ica_message_updated` 与 `on_ica_bridge_event` 声明和契约检查，旧消息、回复及撤回接口保持兼容。
- [API 指南](docs/oicq-plugin-api.md) 说明传输受理、真实 ACK 与 QQ 最终执行成功的区别，以及 `reportRead` 未注册、普通文件回复/@ 不进入 QQ 文件链等服务端边界。Bridge 协议仍为 **2.26.7**；JSON 字节数组上传需同步独立 Bridge 的 **4 MiB** 接收上限。

### 查询插件 0.1.0

- 首次提供 [bridge_query](plugins/bridge_query.py) **0.1.0**：管理员显式使用 `/bot-history [1..20]`、`/bot-search <关键词>`、回复消息 `/bot-media`。
- 只查询当前房间，每次输出一条限长纯文本摘要；不下载媒体、不展示资源 URL、不自动查询或重放历史消息。旧宿主缺少对应 API 时提示升级。

### 测试与依赖

- 增加查询插件与 API 契约离线测试；规范依赖名称解析，接受版本约束、extras、marker 和具名 URL。
- 既有 CQP 测试仅在测试侧 mock 外部 tswn 转换，保留单人/双人目标路由覆盖，不修改插件生产逻辑。
- **58 项离线测试通过**，新插件和专项测试 Ruff 检查通过。现有 requirements 已允许最新版，Python 3.12 最新依赖组合解析通过；未更改实际安装环境。
