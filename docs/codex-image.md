# 独立绘图插件 image-ext 与持久存档

## 本机图片看板「映册」

Windows 已安装依赖时可双击 [start.cmd](../tools/image_dashboard/start.cmd)，保持窗口开启，访问下方地址。服务独立运行，退出窗口后需要重新启动。

在 `ica-plugin` 根目录用 Python 3.11+ 运行独立只读工具，无需重启 Bot。首次运行若缺依赖，先执行第一条：

```powershell
python -m pip install -r tools/image_dashboard/requirements.txt
python -B -X utf8 tools/image_dashboard/server.py
```

浏览器访问 [http://127.0.0.1:18632/](http://127.0.0.1:18632/)，`Ctrl+C` 退出。默认读 `config/image.toml`；若 Bot 使用另一份配置，运行时追加 `--config 路径`。端口冲突可用 `--port 18633`。看板随工具进程退出，不随 Bot 启停。

- **图片归档**按实际原图展示，不以任务成功为前提。按提示词、任务号、模型搜索，或筛出「有图但未成功」。点击查看原图、参考图、审核后提示词和请求时间线，左右键切换同页任务，Esc 关闭。隐藏预览只影响列表，点开详情仍会显示原图。
- **请求时间线**中点击「查看原文」，按次查看输入、审核理由、工具调用参数和润色结果。只显示服务商返回且归档的可读思考文本或摘要，不展示加密字段。请求成功仅表示调用完成，审核通过或拦截需看裁决。
- **任务记录**包含无图任务。超过确认期限的记录按已过期显示，审核或生成超过 30 分钟未更新时提示，均不改写数据库。任务成功不代表 QQ 已送达；没有持久回执的历史记录无法推断发送结果。
- **账号与配置**展示磁盘生图开关、并发与排队上限、模型、密钥是否配置、当前选中的脱敏订阅账号和本地过期时间。不查询远端、不刷新凭据，不将当前账号套用到历史任务。实时队列请看 `/admin services`。

使用现有 `codex` 归档，只读连接，不初始化或迁移表。前台每 30 秒刷新，详情打开时暂停刷新。缩略图只缓存在进程内，下载保留原始文件。仅监听 IPv4 回环，要求现代浏览器同源请求。**无独立登录，适用于可信单用户电脑**；任务详情直接显示发起人 QQ、群号和 Bot QQ，同机程序可以访问这些标识、私有提示词和图片。不要转发端口或公开代理。

回归验证：`python -B -m unittest discover -s tools/image_dashboard -v`，使用合成数据，无需数据库或真实账号。

## 安装与迁移

按[原生版部署](shared-host.md)整组构建，在 [shared.toml](examples/shared.toml) 的 `image` 项配置并启用绘图。修改清单需重启 Bot；只更换已登记的业务库可按 ID 热重载。
绘图读取 [config/image.toml 示例](examples/image.toml) 的 `[main]`。也可先让绘图清单指向旧 `config/codex.toml`；分开维护时复制原群白名单、PG 连接、审核和图片配置，不需要复制账单 Key。
保留原 `codex` schema 和任务编号。旧 `/codex image` 及其快捷命令只提示迁移，不会扣费。改用 `/image gpt <描述>`，操作既有任务直接用 `/image confirm <编号>` 等。

`/image gpt` 由管理员用 `image_backend` 选择 Codex 订阅或 OpenAI 图片 API。`text_backend` 单独选择 DeepSeek 或 OpenAI；`direct` 只跳过润色和后审，不跳过前审及确认。
`/codex check` 和自动提醒由 `codex-ext` 提供，绘图进程不查询额度。配置重载只影响新任务的后端选择。

### 订阅账号与额度查询相互独立

`/image gpt` 的 Codex 订阅账号只由绘图配置（`config/image.toml`）的 `dsh_home` 和 `dsh_account_email` 决定，与 `config/codex.toml` 的 `/codex check` 和自动提醒互不影响：

- `dsh_account_email = ""`：每次确认或重试生图时读取 DSH `.credentials.yaml` 的 `activeId`，跟随 DSH 当前选中的账号。
- `dsh_account_email = "user@example.com"`：只固定绘图订阅账号到该邮箱对应的唯一账号，不跟随 `activeId`，也不改变 `/codex check` 的查询对象。

两个插件分别按各自的邮箱配置匹配凭据；命中多个、找不到或登录过期都会报错，不回退到其他账号。若绘图清单迁移时仍复用 `config/codex.toml`，两边会共用同一文件；分别设置账号前请拆成独立配置。修改后热重载对应插件；绘图跟随 `activeId` 后，在 DSH 中切换账号无需再次重载，下一张确认或重试的图即按新账号读取登录态。

## MOSS 文生图与多通道对比

`/image moss` 使用 MOSS 独立的 Bearer Key，不改变 `/image gpt` 的默认后端。在实际清单指向的绘图配置 `[main]` 中设置 `moss_api_key` 和可选 `moss_image_model`（默认 `moss-image-sft-1.0`）。不要把 Key 写进示例、命令或提交。重载插件后生效。

```text
/image moss 一只纸鹤飞过晚霞
/image moss direct --size 1536x1024 一只纸鹤飞过晚霞
/image diff 一只纸鹤飞过晚霞
/image diff --size 1024x1024 一只纸鹤飞过晚霞
/image diff direct 一只纸鹤飞过晚霞
```

- MOSS 仅文生图，尺寸默认 `1024x1024`，每边 256–2048、为 16 的倍数，最多 2,097,152 像素。只支持 `--size`。最终提示词不超过 4000 字。固定关闭平台增强 `prompt_enhance=false`。收到结果后由插件下载并验证 PNG，临时 URL 不入库。生成和下载均不自动重复提交，结果不明时不要重新发起收费请求。见[接口](https://platform.moss.cn/docs/reference/images-generations)及[价格](https://platform.moss.cn/pricing)。
- `diff` 纯文字默认比较 GPT、Gemini 和 MOSS，三路分别计费或消耗额度；未配置 MOSS 密钥时会提示配置，不会静默降级。附图或引用图片时自动只用 GPT 和 Gemini。兼容旧的 `--moss` 写法，显式指定它时仍拒绝参考图。共用一次前审、润色和后审；`direct` 放在 `diff` 后，跳过润色和后审。每路收到同一份最终提示词，按各自通道计费或消耗额度，建议指定 `--size 1024x1024` 统一画幅。Gemini 按比例选尺寸，不保证像素完全相同。
- 预览会列出组主编号、各路编号及通道。本人在当前群仅有这一组待确认时，10 分钟内发送 `/image confirm` 即可确认所有仍待确认的通道；多组或管理员代办用 `/image confirm <主编号> all`（串行生成，一组占一个并发名额）。**每路分别计费**，只有全部确认才会逐路发起；单独 `/image confirm <编号>` 只生成对应一路。`/image cancel <编号>` 只取消对应一路。整组确认不能重复领取，剩余有效草稿可按各自编号确认。对比草稿不能 `set` 或 `attach`，更改输入请新建对比。
- 各路独立记录任务和结果，组号对应 GPT 主任务，审核记录在主任务。一个通道失败不会自动重发其他通道。映册筛选「对比任务」后点击任意组内任务即可并排查看，点击通道查看该路详情。

## Gemini / Nano Banana

`/image nano` 和 `/image gemini` 等价，使用 [Google Gemini 原生图片接口](https://ai.google.dev/gemini-api/docs/generate-content/image-generation)，不读取 DSH 登录，不走 OpenAI 或 Antigravity 订阅。`image_backend` **只管 `/image gpt`**；Gemini 无需修改该值。

```toml
# 加在本机 config/image.toml 的 [main] 内
gemini_api_key = ""  # 填 Google AI Studio Key，留空禁用该通道
gemini_image_model = "gemini-nano-banana-3"
gemini_proxy = ""    # 可选 HTTP(S) 代理，独立于 openai_proxy
```

- 在原白名单群发送 `/image nano 一只折纸狐狸`，预览中检查后端、模型和画幅后 `/image confirm`。引用原图发送 `/image gemini direct 只把狐狸改为蓝色` 可以改图。`direct` 继续执行前审。
- `--size` 默认为 `auto`，指定时按宽高比发送。例如 `--size 1536x1024` 请求 3:2，不保证固定像素。支持 1:1、2:3、3:2、3:4、4:3、4:5、5:4、9:16、16:9、21:9。`--model` 和非 auto 的 `--quality`、`--background` 仅限 GPT。
- 默认 Nano Banana 3。其他可配置模型见 [GEMINI_MODELS](../native-plugins/image/src/config.rs)，是否可用、计费和额度以对应 Google 项目为准。
- 图片请求仅发往 `https://generativelanguage.googleapis.com/{版本}/models/{model}:generateContent`（默认 `v1`），Key 仅进请求头。引用图按原顺序内联传递，存档只在请求中记摘要；最终图按实际 MIME（JPEG、PNG、WebP）保存和回传，忽略中间思考图。
- Google 不返回图片或拦截内容时不切换通道。HTTP 200 的拦截或异常响应不能重试；HTTP 4xx/5xx 可按下述规则显式重试。Google 错误正文不入库、不回显。
- `text_backend` 对所有绘图命令相同，创建前审核和润色也会把提示词与参考图发送到所配文本后端。

### Gemini 的分辨率和思考强度

```text
/image nano --max 雨后街道的微缩模型                  # 4K + HIGH
/image gemini --res 8K 雨后街道的微缩模型              # 仅指定 8K
/image nano --max --res8k 画一座山城                  # 8K + HIGH
/image nano --res 2K --thinking high 画一座山城        # 2K + HIGH
/image set --res 1K --thinking auto                   # 确认前修改
```

- `--max` 请求 **4K + HIGH**，不会隐式开启 8K。若同一条命令显式指定 `--res`，以该分辨率为准，思考仍为 HIGH。`/image set --max` 会把之前的 8K 改回 4K。
- `--res`（也可写 `--resolution`）与 `--thinking` 相互独立。`--res8k` 等于 `--res 8K`。`auto` 表示不下发对应字段；[Nano Banana 3](https://aistudio.google.com/docs/models/gemini-nano-banana-3) 默认 1K、MEDIUM。`--size` 仅指定宽高比，可与分辨率一起使用。
- 对照 [Google 生图指南](https://ai.google.dev/gemini-api/docs/generate-content/image-generation)，使用 `imageConfig.imageSize` 与 `thinkingConfig.thinkingLevel`，不是 GPT 的 `quality`。未支持的档位在送审前拒绝，不自动换模型。

| 模型 | 可显式指定的分辨率 | 可显式指定的思考档位 |
| --- | --- | --- |
| Nano Banana 3 | 1K、2K、4K、8K | minimal、medium、high |
| Nano Banana 2.1 | 1K、2K、4K | minimal、medium、high |
| 3.1 Flash Image | 512、1K、2K、4K | minimal、high |
| 3.1 Flash Lite Image | 1K | minimal、high |
| 3 Pro Image | 1K、2K、4K | 仅 auto |
| 2.5 Flash Image | 仅 auto | 仅 auto |

4K 和 8K 更贵，可能要等数分钟，不沿用普通 1K 耗时估计。只在 Nano Banana 3 显式选择 8K 时使用 `v1beta`。预览显示选定的分辨率与思考强度。确认或重试时按已保存的参数生成，发送前校验一致。
原图仍受 50 MiB 存档上限约束；超过宿主 32 MiB 发送上限时，保留原图，群内发送最长边 4096 像素的 JPEG 缩略图并提示。

## 连接与数据边界

在本地绘图配置的 `[main]` 设置 `pg_connection`。
运行时只读取 Bot 自己的配置，不再读取 DSH profile。配置必须保持 Git 忽略；不回显连接串，
不提交凭据。驱动错误转换为固定提示，不把 DSN、SQL 参数、原始异常发到群里。

正式 schema 固定为 codex，初始化只创建本模块的表；发现同名 schema 有未知数据时拒绝接管。
迁移在事务和迁移锁内执行，不修改其他 schema，不创建扩展或提升数据库用户权限。
当前结构版本为 6：从版本 5 升级只新增 `reference_sources` 来源索引，不改写旧任务或图片，生图服务首次使用时在迁移锁内自动升级。
更早版本依次补建 `jobs.image_params`、参考图 `position`、`generation_attempt` 和 `jobs.execution_config`；旧任务保留原有后端和配置语义。旧版插件无法打开版本 6 归档，回滚前请先备份并核对结构版本。
原生插件直接使用 `tokio-postgres` 与 `image` crate，无需额外引入 ORM 或独立中间服务；回图直接通过进程内 `Image::from_bytes` 交付宿主，不经临时磁盘文件往返。

## 归档内容

| 表 | 内容 |
| --- | --- |
| schema_version | 本模块结构版本，重复初始化不覆盖数据 |
| jobs | 命令来源、账号/群/发起者、原始及润色提示词、确认摘要、生成参数（尺寸/质量/背景）、冻结执行配置、有效期和任务状态 |
| requests | 每次前审、润色、后审、生图及额度请求的阶段、模型、请求正文、响应、HTTP 状态、上游请求 ID、usage 和时间 |
| assets | 实际图片 bytea、SHA-256、MIME、大小与尺寸，按摘要去重 |
| job_assets | 任务与参考图（可多张，按引用顺序）、生成原图、QQ 发送副本之间的关联 |
| reference_sources | 同一机器人账号、同一会话中，被引用消息的 ID 与已归档参考图的对应关系 |
| events | 草稿就绪、确认、取消、回图及恢复等审计事件 |

参考图与原图都保存二进制，不只记录本地路径或临时 CDN URL。备份 codex schema 时包含图片数据；
目前不自动删除或清理存档，也不复制群历史。认证头、API Key、Token、Cookie 和数据库连接信息不属于归档内容；
`execution_config` 只冻结后端、模型、端点与推理强度这类非秘密字段，密钥始终按用途从当前配置读取，不进入任务快照。

## 执行配置冻结

任务创建时把 `image_backend`、`image_model`、`image_base_url`、`text_backend`、`text_model`、
`text_base_url`、`text_reasoning_effort` 写入 `jobs.execution_config` 并与任务一起返回。
确认与手动重试都只读这份快照，配置热重载不会把已建任务从 API 计费切回订阅额度，或换掉审核/生图模型。
归档层在每次外发前核对请求的 provider、模型与端点必须与冻结值一致，重放同一来源也不会改写快照。
空快照表示历史任务，继续沿用 Codex 与 DeepSeek 路径，图片默认 2.5 Flare；不会批量回填或改写已有记录。
确认前显式 `set --model` 只更新图片模型；模型与质量等参数同一条 SQL 原子保存，
后端、端点和审核配置不变，确认后及 retry 均沿用最终确认的模型。Gemini 的 `set --res` 将分辨率和对应 API 版本原子保存，不影响审核。
历史空快照选模型时只记录图片模型覆盖，不套用当前全局后端配置。
大图可能明显增加数据库及备份体积，后续按真实用量决定是否增加保留策略，不提前搭建对象存储。

## 审核和确认的不变量

- direct 只发一次前审；润色模式按前审、润色、后审执行，前后审相互独立。审核请求只提供 pass、nsfw 两个函数工具。
- DeepSeek 文本后端使用 Chat Completions 的 tool_choice=required，并关闭思考模式；OpenAI 文本后端使用
  Responses 的 function 工具（`strict`、`parallel_tool_calls=false`、`reasoning.effort` 取冻结值）。
  两种后端都要求恰好一个合法工具调用：多个调用、缺少调用、参数异常、截断或请求失败均不放行，
  不降级成 auto，也不从 `output_text` 或正文推断通过（Responses 的 function_call 参数是 JSON 字符串）。
- 本地审核被拒绝的任务不能重试；生成本身被上游
  内容审核以 HTTP 4xx/5xx 拒绝时只允许管理员强制重试，任何后端都不会自动换模型或换计费模式重发。
- 润色是中间的独立调用，不提供审核工具；实际执行的审核工具调用和归一化 decision 都进入 requests。
- direct 跳过润色与后审，只审核原始描述和当前参考图；通过后展示草稿，仍需手动确认才生图。
- 一条消息最多引用 5 张图片，全部按引用顺序存档并一起送审、一起作为改图参考；摘要列表同样按位置比较，顺序变了就不算同一份草稿。
- 润色模式需两条不同、同属当前任务且阶段分别为 pre_review/post_review 的 pass 记录才能冻结草稿；direct 只需前审 pass，存档层还会核对提示词未变且任务未跑过润色，不伪造后审记录。
- 摘要涵盖原始提示词、润色提示词和参考图片摘要；审核开始后不能替换参考图，冻结后不能改提示词。
- 确认原子校验账号、群、发起者、状态和十分钟有效期；同一平台消息重放仍对应原任务。
- 每次确认或显式重试最多建立一条 generate 请求。普通用户只能重试已确认且生成收到普通 HTTP 4xx/5xx 的失败任务；宿主管理员还可手动强制重试已确认、实际生成过的上游内容审核拒绝。结果未知时保留原记录，不能手动或自动重发。
- 手动重试原子递增 `generation_attempt`，保留原提示词、参数、图片及审核摘要；同一条重试消息只消费一次，即使再次失败后重放也不会生成。
- 取消不代表上游未执行；迟到结果仍可归档，但不能把已取消任务恢复为可发送状态。

## 客户端接线要求

外部请求前必须先提交 started 记录；数据库不可用时不进入收费请求。
响应需先可靠保存再反馈给用户；后续直连层需要处理外部完成但数据库暂不可用的结果待补记，
恢复只补记或补投递已有结果，不自动重放模型生成。此条在归档模块之外实施，当前尚未接线。
HTTP/Socket.IO 受理仅记为 submitted，不能伪称 QQ 最终送达。

## 命令

~~~text
/image nano <描述>           Gemini 生图与改图，也可使用 /image gemini
/image gpt <描述>            GPT 文字生图；同条附图或引用图片时按改图处理
/image gpt direct <描述>     跳过润色，直接按原描述生成
/image set <编号>        确认前调整参数（含 Gemini 分辨率与思考强度）
/image attach <编号>     同条附图或引用含图片的消息，追加参考图并重新审核
/image confirm [编号]    确认后生成并回图；本人本群只有一个待确认任务或对比组时可省略
/image retry <编号>      按原内容重试 HTTP 失败的生图；编号必填，会再次消耗额度
/image cancel <编号>     取消草稿或任务
/image status [编号]     查看任务状态；不带编号时列出最近 5 条记录
/image help              生图帮助
~~~

`/image status` 不带编号时先返回当前群唯一的待确认任务；没有待确认任务，
就列出最近 5 条任务的任务号、状态与创建时间，不用先记住编号。

`confirm` 不带编号时仅确认本人在当前群唯一的待确认任务或对比组；多个任务或组时要求指定编号。
默认使用 UUID 前 4 位十六进制字符，不区分大小写。兼容原 8 位编号；重号时停止并列出 8 位候选，不猜测目标。

宿主配置的管理员（`IcaClient.status.admins`，不是 QQ 群管理员身份）可以用 `confirm` / `cancel` / `retry` 处理本群其他人的任务：
机器人账号与来源群仍然强制匹配，只是不再限制发起者，回执会标注“管理员代办”。
同一条 `/image retry <编号>` 命令对宿主管理员还可强制重试上游审核拒绝的已确认生成任务，回执标注“管理员强制重试”；普通用户没有这个权限。

聊天帮助分两层：`/image` 默认只显示简短速查，并提示详细帮助入口；
`/image help` 按需显示完整命令、参数、模型差异、尺寸限制、管理员权限及重试边界。
两者都在本地立即返回，不占查询冷却，不启动审核或生成任务；本文保留更完整的架构与存档说明。

### GPT 绘图参数

生成参数可写在描述前后；尺寸、质量、背景缺省为 auto，模型沿用配置或任务原值：

| 参数 | 取值 | 说明 |
| --- | --- | --- |
| --size | auto 或 512–2048 的 宽x高 | 例如 1024x1536 |
| --quality | auto/low/medium/high/xhigh/max | 上游渲染质量档位 |
| --model | flare/sunburst | 本次任务的图片模型；省略时沿用配置或任务原值 |
| --max | 无取值 | 固定选择 sunburst + 质量 max，优先于同条命令的 model/quality，与顺序无关 |
| --background | auto/transparent/opaque | 需要透明背景时指定 |

两种 GPT 后端的新任务默认请求 `gpt-image-2.6-flare`，`--model flare|sunburst` 与 `--max`
分别选择 2.6 对应模型。保留 2.5 Flare/Sunburst 别名及各自的 `-2026-09-08` 官方快照，
使已冻结任务仍能按原模型执行；GPT Image 2 等更早或未知模型仍直接拒绝。
质量选项原样透传，不降档；2.6 的 API Flare/low、Sunburst/medium 和 Sunburst/max 已实测出图。

**订阅接口只保证发送指定模型名，不能确认上游实际使用的模型。** 2026-11-05 实测中，
订阅接口对不存在的模型名也返回图片，且请求 1024x1024 实际返回 1254x1254；
因此订阅预览标为“请求模型”，不能把 HTTP 200 当作成功切换到 2.6 的证据。
公共 API 对同一个无效模型名返回 HTTP 400。详见 [2.6 双后端实测](codex-image-26-test.md)。
校验使用任务记录的模型，配置重载不会让旧任务换模型；确认前可显式 set 切换 Flare/Sunburst。
API 模式的尺寸宽高仍必须能被 16 整除；创建、调整时直接检查，确认阶段也在消费确认前复核参数。

### 官方尺寸约束与当前插件范围

[官方生图指南](https://developers.openai.com/api/docs/guides/image-generation#size-and-quality-options)
对 Flare/Sunburst 的自定义尺寸规定：

- 宽高均为 16 的倍数，宽高比在 1:3～3:1 之间。
- 任意单边不超过 3840 像素，总像素数在 655,360～8,294,400 之间。
- 超过 `2560x1440` 的分辨率属于实验性支持。
- 推荐 `1024x1024`、`1536x1024`、`1024x1536`；`auto` 由上游决定。

当前插件的命令入口仍限制每边 512–2048，API 模式额外检查 16 倍数；
这不是官方完整范围，也还没有本地检查总像素及比例。例如 `512x512` 虽能过本地校验，
却低于官方最小总像素，`512x2048` 则超出官方比例；4K 又会被插件的本地上限拦截。
当前优先使用上面的推荐尺寸或 auto；本次只修正说明，不改变尺寸校验行为。

官方定位：[Flare](https://developers.openai.com/api/docs/models/gpt-image-2.6-flare)
侧重快速的日常高质量生图；[Sunburst](https://developers.openai.com/api/docs/models/gpt-image-2.6-sunburst)
侧重精细构图与编辑。2.6 新增的 complexity 本次不提供命令选项，省略时官方默认 high；
质量缺省仍为 auto，不会自动升为 max。GPT 只接静态 PNG，不处理 GIF 或 SVG。

参数在创建任务时写入 `jobs.image_params`，预览展示的就是确认后发给上游的值。
示例（`direct` 同样支持这些选项）：

```text
/image gpt --model flare 一只纸鹤
/image gpt --model sunburst 精细修改参考图中的背景
/image gpt --max 一只纸鹤
/image set <编号> --model flare
/image set <编号> --max
```

确认前用 `/image set <编号> --quality high` 或 `--model`、`--max` 调整，只合并给出的键、不接受描述文本；
确认命令本身不带参数，一经确认便不能再改。重放同一来源不会改写已记录参数。

发出 `/image gpt`、`/image nano`（含 `gemini` 别名）时，可以在命令所在消息里直接附图，也可以引用带图消息。两边都有图时，先用引用图，再用本条附图，各自保留原顺序。
确认前也可用 `/image attach <编号>` 按同样的方式追加。一次命令的两处图片合计最多 5 张、总量 16 MB 以内；同一任务最多 5 张参考图。
参考图参与审核，所以追加会作废已冻结的草稿并把任务退回审核状态；direct 重新前审一次，润色模式重新跑前审、润色和后审，再给新预览；
原任务跑过润色就继续润色，direct 任务保持直出。

参考图第一次成功归档时，会分别按引用消息和命令所在消息登记来源。以后引用其中任一条消息时，若引用仍包含相同数量的图片，只从 PostgreSQL 读出属于那条消息的参考图，不再请求 QQ 地址。缓存跨插件重载和重启，不跨机器人账号或会话；若图片从未登记且 QQ 地址已失效，仍需重发。

确认或手动重试拿到生成名额后，按任务冻结的后端与图片模型显示预计耗时；未知组合提示 1–2 分钟。
估计值来自 2026-12-17 对 `codex.requests` 中 262 次成功生成的统计，只计 `generate` 阶段的 `finished_at - started_at`。
常规组合取 P10–P90，向外取整至 5 秒；不足 5 次的组合用观察到的最短、最长时间向外取整至 10 秒。
例如 Nano Banana 3 常规档暂估 10–25 秒，GPT Image 2.6 Sunburst 的 Codex 订阅估计 25–65 秒，OpenAI API 估计 70–120 秒。
这些范围是静态提示，不会在生成时额外查库，也不改变超时或重试规则。

成功回图的同一条消息显示“已生成图片，用时 12.3s”（秒数保留一位小数）；
计时只覆盖本次生成请求及响应处理/存档，不计排队、审核润色和发送图片，手动重试单独计时。

预览会展示模式、提示词、参数与 4 位任务编号，10 分钟内有效。确认只生效一次，
且只有原群、原发起者、当前机器人账号三者同时匹配才可操作。引用超限或非图片会被拒绝，
不会静默退化成文生图。

## 失败后重试

GPT 生成收到 HTTP 错误时，回执按中文原因、HTTP 状态、错误码、错误类型、相关参数、请求 ID、上游原文和建议分行展示，不再直接拼接 JSON。原文最多 1500 字；不会展示认证头、请求体或图片数据。普通 HTTP 400、429、5xx 等失败会附手动重试命令：

~~~text
/image retry <4 或 8 位任务编号>
~~~

这条命令就是对新一次生成的确认，会再次消耗额度，不需要另发 `confirm`。沿用原任务已确认的
提示词、尺寸、质量、背景和参考图顺序，不重新下载参考图、不重新润色或审核，也不更换模型。
已确认的失败任务不受草稿十分钟有效期限制；再次失败后可以发一条新的重试命令。

只允许已确认、生成请求已归档为失败且 HTTP 状态为 4xx/5xx 的任务；审核失败、未确认、
生成中、已成功、已取消，以及超时/断线/成功响应解析失败等结果不确定的任务不能重试，管理员也不例外。上游内容审核拒绝（`moderation_blocked`）仅允许宿主管理员手动强制重试，兼容旧版归档为普通 HTTP 失败的拒绝记录；普通用户仍被拒绝。
强制仅针对已通过本地审核（direct 单次前审、润色模式前后双审）、本人或管理员确认后实际发出过的生成请求，不跳过本地审核，不修改输入，也不关闭上游审核。再次被上游拒绝会再次停止，不自动重试。事件记录 `forced` 与实际操作人 `operator_id`。
HTTP 错误不保证换一次就成功；401/403 应先处理登录或权限，429 应先等待额度或限流恢复，
持续 400 则需检查生成参数或上游限制。程序不自动重试，不把重放旧命令当作新的生成授权。

### 错误映射依据

依据 [OpenAI 错误指南](https://developers.openai.com/api/docs/guides/error-codes)、[图片生成错误处理](https://developers.openai.com/api/docs/guides/image-generation#handling-blocked-requests-and-other-errors) 与 [官方 ResponseError 枚举](https://developers.openai.com/api/reference/resources/responses/methods/retrieve)，优先使用稳定的上游 code，不根据英文句子猜错误类别。仅将返回的错误翻译为说明，不套用其他 API 的自动恢复流程。

| 上游 code / 类型 | 中文原因与建议 |
| --- | --- |
| moderation_blocked | 上游内容审核未通过；普通用户修改输入后重新发起，宿主管理员可手动强制 retry |
| credit_balance_exhausted | 预付余额耗尽；先处理余额 |
| organization_spend_limit_exceeded / project_spend_limit_exceeded | 组织 / 项目支出上限；请账号管理员检查限制 |
| organization_usage_limit_exceeded | 组织用量上限；检查或申请提高限制 |
| slow_down | 请求速率增长过快；降低频率后手动操作 |
| server_is_overloaded | 模型暂时过载；稍后手动操作 |
| insufficient_quota / rate_limit_error | 分别提示余额/用量不足、频率限制；兼容旧版把 insufficient_quota 放在 code 的形式 |
| invalid_api_key / missing_scope / model_not_found / unsupported_country_region_territory | 登录凭据、Key 用途配对、模型/资源和地区访问条件；missing_scope 会提示检查两把 Key 是否用错通道 |
| invalid_prompt、invalid_image / invalid_image_format / invalid_base64_image 等图片错误 | 分别说明描述、格式、编码、地址、尺寸、色彩模式、文件大小/为空、下载或文件缺失等问题 |
| 其他 / 未知错误 | 按 type 或 HTTP 状态提供一般说明，同时保留未知码与上游原文 |

覆盖 HTTP 400、401、403、404、408、409、413、415、422、429、500、502、503、504 的常见说明，其他 5xx 使用服务端错误兜底。公共 API 的余额/组织/项目错误只在上游确实返回时解释，不能把订阅接口的 429 一律认作公共 API 欠费。

API 模式的 401/403/404/429 与订阅模式一样只停止并给出手动操作建议：程序不重发、不换 Key、不换模型、不切回订阅。
API 余额与账单在 OpenAI 控制台核对，插件不查询 API 余额；`/codex check` 仍然查询 Codex 订阅额度，
与生图后端选择无关。

当上游提供 moderation_details 时，显示公开类别 harassment / self-harm / sexual / violence 的中文名称，以及 moderation_stage=input/output/unknown。未知类别保留原名。旧订阅响应只有 message 中的 safety_violations=[...] 时只解析这个明确机器字段；没有字段就不猜。界面标为“上游标记”，不等同于程序确认用户内容有问题。

## 全局生图开关

- `/image off`：仅宿主管理员可在任一白名单群关闭全部白名单群的 GPT、Gemini、MOSS 和对比生图。新建、追加参考图、确认与重试暂停；排队请求退出，不消费确认。已经开始生成的任务继续执行和回图。
- `/image on`：重新开放，不自动恢复旧队列。有效期内的草稿可重新确认。
- `/image` 查看当前开关状态。关闭时仍可用帮助、状态、取消、调整草稿参数和管理员升级。
- 默认开启。关闭时在 `--config` 文件旁创建同名加 `.image-off` 后缀的空标记，开启时删除该标记；需要配置目录可写。使用同一份配置的插件重载或宿主重启后仍保留状态，不改动 TOML 或数据库。

## 并发与排队

只有收费的生成步骤受限：同时最多 `image_concurrency`（默认 3）个任务在生成，
其余确认或手动重试进入同一队列；等待超过 `image_queue_limit`（默认 5）个时直接拒绝本次操作，
提示稍后再确认，草稿在有效期内仍可确认。

创建任务、审核、润色、调整参数都不占这两个名额，一个慢任务不会挡住别人下一条命令。
排队中的手动重试可以用 `/image cancel <编号>` 取消，取消后即使取得名额也不再生成；停止或取消不会自动恢复。
插件卸载时排队的确认按取消处理，不再发起请求。

## GPT 模型调用示例

| 阶段 | 订阅 + DeepSeek（默认） | OpenAI API（独立计费） |
| --- | --- | --- |
| 前置审核 | deepseek-flash，关闭思考，tool_choice=required | gpt-6-luna，reasoning.effort=high，Responses function 工具 |
| 润色 | deepseek-flash，reasoning_effort=high | gpt-6-luna，reasoning.effort=high，max_output_tokens=10000 |
| 后置审核 | deepseek-flash，关闭思考，tool_choice=required | gpt-6-luna，reasoning.effort=high，Responses function 工具 |
| 生图 | gpt-image-2.6-flare，订阅图片接口 | gpt-image-2.6-flare，/images/generations 或 /images/edits |

生图参数（尺寸/质量/背景）取任务冻结值，两种后端共用同一套命令与确认流程。
API 模式的 Responses 回包里只有 `function_call` 与 reasoning 项，不依赖 `output_text`；
文本 Key 不能调用图片接口，图片 Key 也不能调用 Responses，插件始终按用途取 Key，不互相借用。

审核关闭思考是使用 required 的前提；润色使用 high 思考是为了让提示词更完整。
direct 记录一次前审，润色模式分别记录前后审；任何一步失败、超时或裁决异常都停在生图之前。

## 配置

本地 `config/image.toml` 的 `[main]` 增加：

~~~toml
# 从现有 DSH PostgreSQL 配置一次性复制；运行时不再读取 DSH profile。
pg_connection = "postgresql://...（本地保密，不提交）"
# 只写入本机配置；不要放进仓库、日志或聊天。
deepseek_api_key = "..."
deepseek_base_url = "https://api.deepseek.com"
deepseek_model = "deepseek-flash"

# 生图与文本后端：codex/deepseek 用订阅与 DeepSeek，openai 用官方 API（独立计费）。
image_backend = "openai"
text_backend = "openai"
codex_image_model = "gpt-image-2.6-flare"
openai_base_url = "https://api.openai.com/v1"
openai_text_model = "gpt-6-luna"
openai_image_model = "gpt-image-2.6-flare"
openai_reasoning_effort = "high"
# 两把用途独立的 Key 直接写在本地配置里（config* 已被 gitignore），插件加载时读取。
openai_text_api_key = "sk-...（外审与润色专用，不提交）"
openai_image_api_key = "sk-...（生图专用，不提交）"
# 本机直连 api.openai.com 会超时，按需配置 HTTP 代理；留空则不用代理。
openai_proxy = "http://127.0.0.1:7897"
~~~

Key 只进入请求头，不进入日志、异常文本、PG 存档、回执或测试快照。所选 OpenAI 后端缺 Key 时插件加载会警告，使用时会停止，
错误信息直接指出配置字段名（`openai_text_api_key` / `openai_image_api_key`），不会退化成运行时模糊报错。
缺少连接时，生图命令会明确提示不可用，其他额度查询功能不受影响。


原生实现的离线回归在 `ica-plugin/native-plugins` 下运行，不读取真实数据库连接、不调用真实外部服务：

~~~powershell
cargo test -p image-ext
~~~

现有 Rust 测试覆盖归档脱敏、冻结执行配置与请求守卫、审核裁决、命令解析、后端参数校验等关键规则。
旧 Python 实现及其 `test_codex_archive.py` 等 PG 回归测试已随旧插件一起移除；需要数据库联调时使用独立测试库和虚构数据，不触碰正式 codex schema。
