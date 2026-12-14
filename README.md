# a11 — 综合通讯平台（Rust）

集登录认证、企业通讯录、聊天（群聊/私聊统一）、消息持久化与离线补发于一体的协同平台。
服务端用 Rust + Tokio + Axum + SQLite，前端为纯静态 HTML/CSS/JS（无需 npm 构建），由服务端直接托管。
**对外一律 HTTPS**：进程内由 axum-server + rustls 终结（自签/正式证书，`A11_TLS=1`），或由 Caddy 反向代理终结 TLS。

桌面端 **nvwa（Tauri 2 壳）与网页同步开发**，加载同一份前端、复用同一套服务端协议；离线能力是 Tauri 壳的优势。

> 项目最终目标：Win10/11 上的 Rust EPC 综合管理平台（聊天 + 流程 + 计划 + 界面 + 登录权限）。
> 本版本先落地登录、通讯录与聊天基座。

## 产品形态：网页与 Tauri 壳并行（双轨同步）

- **功能同源**：网页版与 Tauri 壳加载的是同一份前端（登录、改密、通讯录、录入、聊天等），共用 `/api/cmd` 与 `/api/events` 协议。不存在"网页版是功能子集"或"壳专用业务功能"。
- **分工不同**：
  - **网页版**：零安装、浏览器直达，适合联网场景，以及管理层审查、流程、计划等管理动作。
  - **Tauri 壳（nvwa）**：WebView2 直连服务器，业务前端 100% 复用；提供托盘、服务器地址设置、自签证书信任、设备暗线握手（`terminal_hello`）等桌面能力。**离线能力是 Tauri 壳的优势**——网页版依赖在线连接。
- **架构约束**：服务端 HTTP(S) API 是唯一通讯内核；壳不另起后端、不打包业务前端，只负责承载与设备侧能力。

## 功能

**认证与账号**
- 登录标识**只有工号**（用户 id 的十进制字符串）；姓名 / 企业邮箱 / 手机号 / 身份证四类旧标识已全部关闭，无登录名字段
- 密码用 argon2 哈希存储，永不落明文；服务端会话用 HttpOnly Cookie（`a11_sid`），HTTPS 下带 `Secure`
- 修改密码由用户从工具列「改密」主动发起（校验旧密码）；**无强制首登改密机制**
- 创世种子 **PANGU**：工号 `0`，由**盘古工具建库时**写入，初始密码硬编码为哈希；权限与普通用户完全一致（无角色字段）
- 设备台账同样由盘古定义：建库时除兜底 `Terminal:0` 外，采集**当前运行的一台**机器写入 `terminals`（`status=confirmed`）；其他设备暂不补录，后续由桌面壳 `terminal_hello` 登记
- **设备采集核心独立为 `a11-terminal` 库**，盘古（开天时补录）、nvwa（启动时采集、`terminal_fingerprint` 命令）、`asset`（固定资产 egui 工具，原 `pc_ledger`）共用同一份代码；设备信息的独立提取 / 采集样本查看 / 库内台账只读已完全移交 `asset`，盘古不再提供 `--device` 与设备面板；认定规则仍在 `a11::terminal`，采集端只负责取值与组报文；采集用的 PowerShell 子进程带 `CREATE_NO_WINDOW`，图形界面双击不闪控制台（手动命令行调用仍可见）
- **设备表时间统一**：`terminals.os_install_time` / `first_seen` / `last_hello` 存 `BeijingDateTime` 内部 i64 毫秒（旧 TEXT 行由盘古打开时换算，管理页读时兼容）；asset 台账、管理口终端表、asset 表头一律用英文字段名，时间列显示时换算回 `YYYY-MM-DD HH:MM:SS`
- 企业邮箱**可选**（花名册 K 列，可留空或 `/` 占位；填了须小写完整地址），不查重、不建唯一索引，只作联系方式；身份证压缩值独立存 `id_cards` 表，经专用接口查阅，不进全员快照
- **身份库与花名册导入都只在盘古工具**（`pangu.exe`）：服务端不新建身份库文件、不迁移结构、不注入创世账号，避免逻辑形成后门。Excel 解析/批量写库在 pangu 本地完成，逐行严格校验、宁少勿错，不合规行整行拒绝并列出原因；漏掉的人用网页「录入人员」逐个补录，网页没有 Excel 导入
- 权限全员一致：写权即改权，人人可建群、录入、查阅身份证（无 admin/user/hr 概念）

**统一会话模型**
- 领域层用 `Group` 表达会话，成员关系用 `Relation`（多父 DAG）表达，线上仍以 `conversation` 命名保持前端兼容
- 成员恰好 2 人 = 私聊；≥3 人 = 群聊
- 同一对用户之间反复发起私聊会复用已有会话，不产生重复会话

**消息**
- 全量消息持久化到 SQLite；对方离线时进入离线队列，登录时自动补发
- 在线消息实时推送；历史分页与增量块同步（`pull_blocks`）

**安全**
- HTTPS（进程内或 Caddy 终结）、HSTS / CSP 安全响应头、CORS 白名单（默认只允许同源）
- 登录三级限流（按工号 / PANGU 从严 / 按 IP 全局）、会话空闲过期、审计日志落盘
- 详见下方「HTTPS 与安全部署」

## 目录结构

```
a11/
├── Cargo.toml                # workspace：六个 crate，统一依赖版本
├── crates/
│   ├── a11-core/             # 鸿蒙：领域内核 + 库结构（建库仅盘古调用）+ 花名册解析（roster）
│   │   └── src/model/        # Id / DateTime / principal / relation / sync / delta / entities
│   ├── a11-terminal/           # 设备采集共享库：本机指纹取值 / 规范化锚点 / terminals 补录 / terminal_hello 报文
│   ├── a11-server/           # 服务端 bin（默认运行）：Axum HTTP(S) + 按职责拆分的业务模块
│   │   ├── src/server/       # main（axum::serve / bind_rustls）/ config / tls / audit
│   │   │                     # http（Axum 路由与中间件）/ state / db / query
│   │   │                     # api / api_auth / api_chat / api_admin / api_terminal / util
│   │   └── tests/            # e2e.py（11 项）、e2e_enroll.py
│   ├── asset/                # 固定资产工具（egui GUI + CLI，原 pc_ledger）：设备信息提取/采集样本查看/库内台账只读；双击开窗口导出「设备信息登记表-时间戳.xlsx」，CLI 另有 --xlsx/--json/--out/--hello
│   ├── pangu/                # 本地数据库初始化工具（GUI 预览确认建库 + --init CLI；唯一能建身份库/写花名册的入口）
│   │                         #  exe 内嵌 a11 图标（蓝圆+大写 A）、GUI 子系统不弹 cmd；
│   │                         #  GUI 不选花名册也能「开天」建空库，之后在网页逐人录入；
│   │                         #  设备查看/提取已移交 asset，开天时仍补录本机设备并绑 owner=PANGU
│   └── nvwa/                 # Tauri 2 桌面壳：WebView 直连服务器 + 托盘 + 设置 + 设备指纹采集
├── frontend/                 # 纯静态网页，由服务端托管，壳也直接复用
│   ├── index.html            # 页面骨架（登录、改密、三列工作台、录入）
│   ├── css/                  # theme / auth / app / enroll 分层样式
│   └── js/                   # core / auth / chat / enroll / workbench / app 分层脚本
├── docs/                     # 分库设计研判、身份库结构清单、旧代码提取备用
├── deploy-secure/            # Caddy 配置样例、安全版启动脚本、部署说明
└── Cargo.lock
```

## 编译与运行

前置条件：Rust（edition 2024，建议 1.85+）、Windows 10/11、现代浏览器；Tauri 壳另需 WebView2 与 MSVC 工具链。

```bash
cd a11
cargo build --bin server --bin pangu

# 第一步：用盘古工具建身份库（GUI 选花名册预览后「开天」，或 CLI 只建库）
pangu.exe --init a11_identity.db             # 可选 --roster 花名册.xlsx；开天时补录本机设备并绑 owner=PANGU

# 设备信息提取与查看：双击 asset.exe 打开 egui 窗口（采集样本 / 台账只读 / 导出资产表）
# 命令行：asset.exe --json | --hello | --out <文件> | --xlsx <文件>

# 第二步：启动服务端（只打开既有库，库不存在会报错退出）
set A11_TLS=1
server.exe 0.0.0.0:42024                     # 进程内 HTTPS
```

浏览器打开 `https://127.0.0.1:42024`（自签证书首次访问：高级 → 继续前往）。
用 **PANGU（工号 0）** 和初始密码登录，从工作台「录入人员」建档后即可用新工号登录体验私聊、群聊与离线补发。
同一浏览器多个标签页共享会话；不同浏览器可同时登录不同账号。

正式部署推荐 `deploy-secure/start-secure.bat` + Caddy（见 `deploy-secure/安全部署说明.txt` 与 `Caddyfile-局域网.conf` / `Caddyfile-广域网.conf`），后端只监听 `127.0.0.1`，由 Caddy 对外提供 HTTPS。

**当前正式运行目录：`D:\Program Files\a11`**（2026-11-29 定）。该目录自包含 exe / frontend / tls / 数据库 / 审计日志，`start.bat` 显式把 `A11_DB` 固定为本目录的 `a11_identity.db`，资源库同目录推导，审计与证书路径也固定在本目录。旧 `01-deploy/` 保留为历史备份，不再作为默认运行目录。

源码改完后执行：

```powershell
powershell -ExecutionPolicy Bypass -File scripts\sync-release.ps1
```

程序图标统一规范（由 `scripts/gen_icons.py` 生成，免 PIL）：蓝色圆底 + 白色字母——
`pangu` 用大写 **A**（建库主入口），`nvwa / asset / server` 统一用小写 **a**。
每个 crate 的 `icons/icon.png`（窗口/托盘图标）与 `icons/icon.ico`（exe 文件图标，经 `icon.rc` 嵌入）都由脚本产出；重做图标只需改脚本再跑一次，然后重新 `sync-release.ps1`。

脚本在源码 `target/release` 编译 `server / pangu / asset / nvwa` 四个二进制，然后：
- 四个 exe 同步到 `D:\Program Files\a11`，旧 exe 自动加时间戳备份；
- **三个客户端下载包** `pangu.exe / nvwa.exe / asset.exe` 同步到 `frontend/dl/`，供启动页下载——所以发版后从启动页下载的永远是同一批源码编出来的客户端，不会新版服务端配旧客户端；
- `frontend/` 整目录同步到运行目录。

**不会触碰数据库文件**。首次在新目录建库用 `pangu.exe --init a11_identity.db`。`frontend/dl/*.exe` 不入库（由脚本从构建产物生成），只提交源码。

客户端更新流程：改完源码 → 跑一次 `sync-release.ps1`（服务端 + 三客户端 + 下载包一起刷新）→ 管理口点「优雅重启」让服务端加载新 exe；用户下次从启动页下载即得到新客户端，本机已有 exe 需自行覆盖。

## 回环管理口（配置 / 关停 / 重启 / 身份库阅读）

业务口对局域网开放，管理动作不能混在里面：服务端另开一个**只绑 `127.0.0.1`** 的回环管理口，默认 `http://127.0.0.1:42025`，端口可在管理页或 `server.json` 改（`A11_MANAGE_PORT` 优先级更高），业务口地址由 `addr` 决定，两口不能同端口。管理口用 **PANGU（工号 0）+ 业务密码** 登录，会话 cookie 与业务口完全隔离；局域网设备连不上。

管理页分两个页签：

- **运行与配置**：监听地址 / HTTPS / 运行时长 / 用户与在线数；阈值、白名单、审计路径与两口端口写入 `server.json`（下次重启生效，环境变量覆盖项会明确提示）。服务控制有两个按钮：
  - **优雅重启**：`POST /api/restart`，经 watch 通道发 `Restart`，等业务口与管理口都在途收尾退出、端口释放后，由旧进程用相同命令行参数与环境变量拉起新进程重新接管（`CREATE_NEW_CONSOLE` 独立控制台）；管理 token 只在内存，重启即失效需重新登录。审计事件 `mgmt_restart`。
  - **优雅关停**：`POST /api/shutdown`，同样收尾流程但不再拉起新进程，审计事件 `mgmt_shutdown`。两者都避免在途 SQLite 写入被强杀。
- **身份库阅读**：为检查分库实行情况提供的**只读**视图，不提供任何写操作。
  - 总览展示服务端**实际打开**的身份库/会话库/资源库路径、审计日志位置、PANGU 创世种子与兜底终端 `Terminal:0` 是否已注入；
  - 结构核对按开库校验的同一套清单逐表列出必需列、实际列、缺失列与废弃列（如 `users` 不应再有 `id_card_i64` / `role` / `created_at`）；
  - 表内容可切换 `users` / `id_cards` / `departments` / `department_members` / `terminals` / `app_log`，列全部显式白名单，**任何视图都不含 `password` 哈希**；身份证列默认打码，可勾选显示完整号码；id 一律按工号文本输出，避免浏览器精度丢失；会话表在独立的 `a11_message.db`，不进身份库阅读页；
  - 审计日志尾部可直接查看，验证「每次阅读身份库都写审计」本身已落实。

对应只读接口（均需管理口登录）：`GET /api/identity/overview`、`GET /api/identity/table?name=<白名单表名>`、`GET /api/identity/audit?lines=<1..500>`。每次阅读写一条 `mgmt_identity_read` 审计记录；表名白名单外一律 400。

## HTTPS 与安全部署

两种 HTTPS 方式，按部署场景二选一：

| 方式 | 配置 | Cookie Secure / HSTS | 适用 |
| --- | --- | --- | --- |
| 进程内 HTTPS | `A11_TLS=1`（axum-server + rustls，自动生成自签证书） | 自动开启 | 单机 / 局域网直连 |
| Caddy 反代 | `A11_PUBLIC_SCHEME=https`，后端只监听 `127.0.0.1` | 由该变量显式开启 | 局域网 / 广域网正式部署 |

主要环境变量（完整表见 `crates/a11-server/src/server/config.rs`）：

| 变量 | 默认 | 含义 |
| --- | --- | --- |
| `A11_TLS` | 关 | 进程内 HTTPS（rustls） |
| `A11_TLS_CERT` / `A11_TLS_KEY` | `tls/a11_cert.pem` / `tls/a11_key.pem` | 证书与私钥，可换 CA 签发证书 |
| `A11_PUBLIC_SCHEME` | `http` | 对外协议；`https` 时启用 Secure Cookie + HSTS（反代场景） |
| `A11_ALLOWED_ORIGINS` | 空 | 跨源 Origin 白名单（逗号分隔）；空 = 只允许同源 |
| `A11_SESSION_HOURS` | 24 | 会话空闲过期（小时） |
| `A11_LOGIN_MAX_FAIL` / `A11_IP_LOGIN_MAX_FAIL` | 5 / 20 | 按工号 / 按 IP 的登录失败阈值 |
| `A11_LOGIN_LOCK_MINUTES` | 15 | 限流锁定时长（分钟） |
| `A11_AUDIT_LOG` | `a11_audit.log` | 审计日志文件 |

## 端到端测试

服务端运行后另开终端（11 项：登录、录入、私聊复用、建群、消息收发、离线补发、分页、块同步、身份证查阅）。临时库必须先由盘古 CLI 建好：

```bash
pangu.exe --init <临时目录>/a11_identity.db
set A11_DB=<临时目录>/a11_identity.db
server.exe 127.0.0.1:42024
python3 crates/a11-server/tests/e2e.py
```

单人录入另有独立临时库测试：`python3 crates/a11-server/tests/e2e_enroll.py`（脚本内部调盘古 CLI 建库）。
两者都会在临时库上跑，避免污染生产数据；`A11_DB` 指向的身份库必须已由盘古建好。

## 数据存储

分库后由**盘古工具先建好三个** SQLite 库，服务端只打开/写入数据：

- `a11_identity.db`（身份库，可用 `A11_DB` 环境变量覆盖路径）：
  `users` / `departments` / `department_members` / `id_cards` / `terminals` / `app_log`（v3.7 起运行日志归位身份库）
- `a11_message.db`（会话库，自动在身份库同目录推导，**不设独立环境变量**）：
  `groups` / `relations` / `messages` / `offline_queue`；旧库若把会话表留在身份库会直接拒绝启动，需先迁移
- `a11_resource.db`（资源库，同目录推导）：当前无表，保留文件供后续资源模型落表（建表权仍在盘古）

一个 SQLite 连接同时 ATTACH 三库（`AS msg` / `AS res`），业务 SQL 未限定表名自动路由，无需改查询代码。身份库不再承载任何会话数据。

所有主键均为 **INTEGER i64**，由服务端 `BeijingTimeId` 单调生成器按 `IdKind` 位编码产生（高 14 位为类型，低 48 位为时间戳）。
线上 JSON 仍用十进制字符串承载 id，在收发边界通过 `id_string()` / `parse_id()` 转换，避免 JS `Number` 精度丢失。
`users` 当前 5 列：`id / password / name / phone / email`（`password` 存 argon2 哈希，加密方式是内部实现）；`email` 可 NULL、可选、不查重、无唯一索引。账号创建时间由 id 的时间戳表达。**部门不再存 users 文本列**，改由 `departments(id,name,parent_id)` 自含层级 + `department_members(user_id,dept_id)` 成员关系表达（`IdKind::Department=0x0004`），随 Ready 的 `departments` 字段下发整棵树。根节点 `parent_id = 0x0004 << 48 = 1125899906842624`（高位 Department、低位 time=0），不用裸 `0`（裸 0 的 kind 是 User/PANGU）。

| 库 | 表 | 用途 |
| --- | --- | --- |
| 身份 | `users` | 工号、argon2 密码哈希、真实姓名（`IdKind::User`） |
| 身份 | `departments` | 部门树：id / name / parent_id（`IdKind::Department=0x0004`；根 = `0x0004<<48`） |
| 身份 | `department_members` | 用户 ↔ 部门成员关系（复合主键） |
| 身份 | `id_cards` | 身份证压缩值，经专用接口查阅（第二步移交人事库） |
| 身份 | `terminals` | 终端台账（设备认定状态机） |
| 身份 | `app_log` | 运行日志：盘古建库审计 + 服务端启动诊断/业务审计（`LogBoot`=0x0006 / `LogAudit`=0x0007 / `Log`=0x0005 兼容旧行）；id 低 48 位时间 + 高 14 位类型，无 ts 列 |
| 会话 | `groups` | 统一会话，含 2 人私聊与多人群聊（`IdKind::Group`） |
| 会话 | `relations` | 用户 ↔ 群成员关系：`id` = 用户，`parent` = 群 |
| 会话 | `messages` | 全量消息历史（`IdKind::Resource`） |
| 会话 | `offline_queue` | 离线用户的待投递消息 |

**开发初期不做历史迁移**：服务端启动时校验身份库表/列，发现旧结构直接报错退出；重建请用盘古工具。所有结构变更由盘古统一落地，细节见 `docs/身份库结构清单.md`。

## HTTP 接口与协议

HTTP 层基于 **Axum 0.8**（`axum-server 0.7` 提供进程内 rustls，`tower-http 0.6` 提供静态文件服务）。`crates/a11-server/src/server/http.rs` 只负责路由、CORS、安全响应头与会话 Cookie，业务命令仍由 `api*` 模块处理。

| 路由 | 说明 |
| --- | --- |
| `GET /`、`GET /css/*`、`GET /js/*` | `ServeDir` 托管 `frontend/` 静态网页，目录自动补 `index.html` |
| `POST /api/cmd` | 命令：请求体即一条 `ClientMsg`；响应 `{ok, responses[]}` 或 `{ok:false, error}` |
| `GET /api/events` | 事件轮询：返回该会话积压的 `ServerMsg` 数组（前端 150ms 轮询） |

启动方式：HTTP 用 `axum::serve`，HTTPS 用 `axum_server::bind_rustls`；两者都通过 `into_make_service_with_connect_info::<SocketAddr>()` 把 TCP 对端 IP 交给处理器，用于登录限流。
中间件分两层：API 路由挂 CORS（同源放行、白名单回显、OPTIONS 预检 204），全局挂安全响应头（nosniff / DENY / no-referrer / CSP / no-cache，HTTPS 下追加 HSTS）；请求体上限 32 MB。
会话 Cookie `a11_sid` 首次访问签发，HttpOnly + SameSite=Lax，对外 HTTPS 时追加 Secure。连接默认 keep-alive，150ms 轮询不再每请求重建 TCP 连接。

命令与事件的 JSON 形状沿用原协议：请求带 `cmd`，事件带 `evt`，定义于 `crates/a11-core/src/model/delta.rs`。
主要命令：`login` / `logout` / `resume` / `change_password` / `list_users` / `list_conversations` / `create_conversation` / `send_message` / `list_messages` / `pull_blocks` / `id_card_query` / `create_user`；
主要事件：`ready` / `ok` / `error` / `users` / `conversations` / `conversation_created` / `message` / `messages` / `blocks` / `offline_delivered`。

> 命令即时事件（随 `/api/cmd` 的 `responses` 返回）与服务端广播事件（进入 `/api/events` 队列）是两条通道，前端由 `invoke()` 统一分发。

**历史分页**：`list_messages { conv_id, before, limit }` 按消息 id 倒序取一页，`before` 为空表示从最新开始；响应 `messages` 携带按 id 升序的 `messages` 与 `has_more`，前端「加载更早」按钮用首条 id 作下一页游标。

**增量块同步**：领域 `Block[id,end)` 已接入在线协议。`pull_blocks { since, limit }` 把当前用户可见会话中 `(since, +∞)` 的消息打包成一个连续变更块（消息即资源，`RawChange.payload` = 序列化的 Message JSON）。线上视图 `WireBlock`/`WireChange`（`crates/a11-core/src/model/entities.rs`）把 id 转为十进制字符串、payload 转 base64，避开 JS 精度与二进制问题；前端 `atob` 解码还原消息，用 `block.end` 推进游标。旧 `message` 实时推送通道保留，二者按 id 去重。

## 领域内核

`crates/a11-core/src/model/` 按旧 bridge 内核的设计原则重建，与线上协议层解耦：

- **自有基元排它**：`Id<OFFSET_MS>` 为 i64 位编码（14 位 kind + 48 位时间），负数表示删除；`DateTime<OFFSET_MS>` 以 2000-03-01 本地零点为基准；`Rgba8` / `SignalStatus` / `Marked<T>` 提供颜色与信号状态。
- **时区泛型**：`BeijingId` / `BeijingDateTime` / `BeijingTimeRange` 等别名走 `Timezone::BEIJING` 常量；`Duration` 为精确毫秒，`Period` 为粗略年月。
- **时间库独立成 `const-time`**：纯时间类型（`DateTime` / `Duration` / `Period` / `TimeRange` / `Timezone` 及浮点、字符串扩展，79 项测试）已提取为零第三方依赖、全 `const` 的独立 crate，已发布至 crates.io（<https://crates.io/crates/const-time>，v0.1.0）；源码独立存放于 `E:\source\const-time`，本仓库通过 `const-time = "0.1.0"` 从 crates.io 引用（不再含本地 path 依赖）。`a11::time` / `a11::model::*` 一律重导出，内核引用零改动。`TimeId` 因依赖 serde 与 Id/IdKind 仍留在 `id` 模块。
- **主体与关系**：`User` / `Group` / `Terminal`，`Relation` + `RelationSet` 支持多父 DAG（祖先、后代、到根路径、防环）。
- **资源数据化**：`ResourceKind` 是数据记录而非 Rust enum，`Resource` 的 payload 为 `Vec<u8>`。
- **区间块同步**：`Block[id,end)` + `Changes(RawChange)`，无显式 ChangeOp，操作由资源 id 符号与块起点比较推断。

内核内部沿用 `crate::id` / `crate::time` / `crate::principal` / `crate::sync` 引用，`lib.rs` 将其再导出为根级别名，因此移植代码零改动即可编译。

## 企业通讯录资源模型（设计约定，后续迭代依据）

Excel 导入只在**盘古工具**执行；导入对象是**部门 + 用户**，二者共同构成**企业通讯录资源**——全局共享资源，**所有员工界面都会展示**，不是某个会话内的私有名单。

- **多级树，不是 2 级分组**：与 QQ 等「分组 → 好友」两级结构不同，部门可层层嵌套，不限层级。
- **部门表独立且自包含**（v3.1 定稿，v3.2 补根节点高位）：`departments(id,name,parent_id)` 用 `parent_id` 表达层级（根 = `0x0004<<48`，不是裸 0），`department_members(user_id,dept_id)` 表达用户归属，二者都不进 `relations`；`users` 表不再有 `dept` 文本列。部门 id 用独立 kind `Department=0x0004`。
- **群/项目仍用 `Group`**：`groups` + `relations` 只承担会话（2 人私聊 / 多人群聊）与资源归属，不再承载部门。
- **展示层限定层数**：存储允许多级，但**渲染时限定最大层数（如 8 层）**，从展示侧消除无限递归的可能。

> **当前状态**：`crates/a11-core/src/roster.rs`（仅 pangu `roster` feature）按花名册 B/C/D 列的 `" / "` 路径逐级建 `departments`（同名同父复用），末端部门写 `department_members`；服务端 Ready 下发 `departments` 整棵树，前端据此渲染通讯录。单人录入页不再有部门输入框。

**通讯录全员可读、无需权限控制**，是「断网可查看」的第一批数据：`nvwa` 内部页面在线时，`bridge_cmd` 转发 `login`/`resume` 响应，嗅探其中的 `ready` 事件，把 me/users/departments 整份写入 exe 同目录的独立副本库 `a11_contacts.db`（不碰服务端身份库）；断网时 `resume` 失败，前端回退调 `offline_ready` 读副本还原 ready，进入只读离线工作台照常查看通讯录。换服务器地址副本自动作废，需在线重新登录一次。副本逻辑在 `crates/nvwa/src/contacts_db.rs`（7 项单测），前端分流在 `core.js:takeOfflineReady` / `app.js:resumeSession`。消息历史不在本轮下发范围。

**人事增量同步（写侧，§0A/§0B 落地）**：女娲内部页面「人事」工具是编辑入口——每个编辑动作（增/改/删/标记）经 `hr_stage_action` 记一条增量记录（`op` + 资源 id + 整行快照 JSON，身份证原文出站裁剪、字段集与列序按建表固定）暂存在本机 `a11_hr_actions.db`；**只有点「保存并上传」**才触发 `hr_save`，把这段时间内的动作按资源 id 压缩成一个块（`Changes` 同 id 后者覆盖，最后一次动作定净操作）经桥上传。服务端 `api_sync` 以链表把整块原样存进中转库 `a11_resource.db`（不解读、不合并），`start=0` 的全量包把当前链转入历史表作新起点；读者用 `pull_hr_blocks` 逐项拉取、客户端拼接。领域压缩逻辑在 `crates/a11-core/src/hr_sync.rs`（9 项单测），本地队列在 `crates/nvwa/src/hr_actions.rs`，端到端见 `crates/a11-server/tests/e2e_hr_sync.py`（上传/拉取/全量归档/未登录拒绝）。当前落地的是「已登录 + 审计记录 device_id」写权；严格的「device_id → owner 且设备 confirmed」校验接口已在 `api_sync::check_write_auth` 标出，待设备映射链补齐后接入。完整 8 表专用编辑表单是下一步（当前为通用动作录入入口）。

**Markdown 文档（2026-12-03）**：渲染统一在 `a11-core/src/md.rs`（pulldown-cmark + ammonia 白名单清洗，前端不引 JS markdown 库，聊天 Markdown 化直接复用）。两条入口共用一套协议与渲染：① 女娲托盘「Markdown 编辑器…」开本地独立窗（`dist/md/`），打开/编辑/另存本机 .md，三视图（编辑/预览/分栏）；② 网页版/女娲内部页「文档」工具只操作服务端 `server_md/`（exe 同目录）下的 md，偏手机浏览——列表/打开/新建/保存/删除，编辑时经 `md_render` 服务端即时预览。协议变体 `md_list/md_read/md_render/md_write/md_delete`，服务端 `api_md` 要求登录、文件名白名单防路径穿越、写临时文件原子改名，端到端见 `crates/a11-server/tests/e2e_md.py`。

## 已知限制

- PANGU 的完整生命周期（创世移交、托管期占位、应急期写本地库 + 人工确认覆盖）已在设计文档中定义，本阶段仅落地「盘古建库时注入创世种子」。
- 实时性仍靠 150ms HTTP(S) 轮询（同一会话事件由服务端积压、前端定时取走）；Axum 已具备 `WebSocketUpgrade`，但协议尚未切换，当前仍是轮询。
- 会话 token 只存内存，服务端重启后浏览器需重新登录；匿名会话无过期回收。
- 消息发送为纯文本；群聊创建、单人录入、身份证查阅入口全员可用。
- 增量块目前只承载消息资源（删除标记 `RawChange::deleted` 已在领域层支持，在线协议暂未下发删除块）。
- PANGU 初始密码写在源码中（存哈希）；无强制改密流程，登录后请从工具列「改密」主动修改。
- 审计目前仍是落盘日志文件，入库留第二步；身份证 `id_cards` 暂留身份库，移交人事库留第二步。
- 离线能力依赖 Tauri 壳；纯网页版必须在线。

## HTTP 层技术说明（Axum）

HTTP 层已由手写实现迁移到 **Axum 0.8**，这是现行架构，不是规划项。迁移只替换传输与路由层：`ClientMsg` / `ServerMsg` 协议定义在 `crates/a11-core/src/model/delta.rs`，业务逻辑在 `api*` 模块，e2e 是 HTTP(S) 黑盒；路由 / JSON / Cookie 形状保持不变，现有 e2e 可原样复用。这也符合「HTTP API 是唯一通讯内核」的架构约束。

采用 Axum 后的收益：

- 路由与中间件由框架承担，HTTP 层只留路由表与安全策略，不再维护手写编解码；
- 连接默认 keep-alive，150ms 事件轮询复用连接，不再每请求新建 TCP 连接；
- 进程内 HTTPS 用 `axum-server` 的 rustls 绑定，与本项目自签证书生成逻辑对接；
- 后续若把轮询换成推送，可直接用 Axum 的 `WebSocketUpgrade`，无需再重写 HTTP 层。

当前仍需注意的边界：

- `AppState.db` 仍是 `Arc<Mutex<rusqlite::Connection>>`，async handler 中的同步查询会占用 tokio worker；Axum 不解决这个阻塞点，并发成为瓶颈时需引入 `spawn_blocking` 或连接池。
- Caddy 反代场景下后端看到的 TCP 对端是 `127.0.0.1`，按 IP 的登录限流计数的是代理地址；若要按真实客户端 IP 限制，需要额外处理转发头或 Proxy Protocol（当前未实现）。
