# a11 — 综合通讯平台（Rust）

集登录认证、企业通讯录、聊天（群聊/私聊统一）、消息持久化与离线补发于一体的协同平台。
服务端用 Rust + Tokio + Axum + SQLite，前端为纯静态 HTML/CSS/JS（无需 npm 构建），由服务端直接托管。
**对外一律 HTTPS**：进程内由 axum-server + rustls 终结（自签/正式证书，`A11_TLS=1`），或由 Caddy 反向代理终结 TLS。

桌面端 **nvwa（Tauri 2 壳）与网页同步开发**，加载同一份前端、复用同一套服务端协议；离线能力是 Tauri 壳的优势。

> 项目最终目标：Win10/11 上的 Rust EPC 综合管理平台（聊天 + 流程 + 计划 + 界面 + 登录权限）。
> 本版本先落地登录、通讯录与聊天基座。

## 总体架构：三源一中心一链（2026-12-14 定稿并落地）

- **一中心**：`a11_center.db` 资源调度中心，拥有者＝服务器（已移交），只维护一条权利链条——**主体**（谁）→ **授权**（机器给谁用、待确认设备）→ **客体**（资源本体，`resources.owner_id` 是归属唯一真源）→ **过程**（六步移交 / 流程持棒）→ **审计**。`users` / `departments` / `resources` / `resource_migrations` / `flows` / `flow_steps` / `device_users` / `terminal_requests` 等在此；显示器不在终端身份确认名单，中心不收录（须用 `pangu.exe --init-slim` 建库，不能用 `--init` 完整版）。
- **三源**：人事 `a11_hr.db`、IT 源（真源在 IT 拥有者本地，由 `collector.exe`（原 asset.exe）维护）、信息中心 `a11_info.db`（运行日志 `app_log` 真源）。人事 / IT 的 `owner_id` 仍为 0（盘古代持），信息中心已移交服务器。
- **一链**：`a11_chain.db`，`hr_chain` / `it_chain` / `info_chain` / `identity_chain` 四条增量链（各带 `_history` 与 `target_user`），保存从 0 id 至今的全量历史。
- **会话**：`a11_message.db`（`groups` / `relations` / `messages` / `msg_cursors`）独立，不进中心。

判权与数据血缘：

- **拥有者可写、读者只读**。服务器对源只读；源在拥有者本地保存，保存触发增量上传；服务器手里的增量链即备份，不另做备份实现。读者按资源—用户表授权，只读服务器增量链、不直连源库。
- **0 号（PANGU）只是 id 与归属锚点，不是特权账号**：不恢复 `username == 'PANGU'` 特殊公民判定与未登录救世通道，1 号仍是占位账号（无客户端登录权、不能作设备拥有者）。
- **服务器不落 IT 资源关系副本**：`it_assets` / `it_terminals` / `monitors` 已废除，资产信息随流程 0 包（全量）进 `it_chain`；仅保留 `terminal_macs` / `terminal_disks` 作为设备重装 / 克隆识别的实时锚点。设备准入：IT 未确认的新设备只进 `terminal_requests`（pending、只读），`resolve_flow` 确认后才进 `terminals` 并显式指定 owner。
- **服务器地址固定**：业务口 `https://10.17.0.55:42024`；管理口默认 `https://127.0.0.1:42025`（实际绑 `0.0.0.0`，局域网可用 `https://<本机IP>:42025`，须 PANGU 登录）。单一真源 `a11_core::DEFAULT_SERVER_URL`，客户端默认 / 示例统一取此值。

定调与落地细节见知识库 `E:/知识库/01-项目/A11-EPC平台/文档/` 下《源库归属重构方案-2026-12-14.md》与《盘古开天.md》。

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
- 创世种子 **PANGU**：工号 `11`，由**盘古工具建库时**写入，初始密码硬编码为哈希；它是**普通用户**（无角色字段，无特殊公民 / 救世通道），登录改密与普通账号一致；裸 `0` 是无资源哨兵
- 设备台账同样由盘古定义：建库时采集**当前运行的一台**机器写入 `terminals`（`status=confirmed`）；终端表只存真实设备，`Terminal:0` 是协议哨兵（缺 MachineGuid 时直接返回、拒绝离线），不落库；其他设备暂不补录，后续由桌面壳 `terminal_hello` 登记
- **设备采集核心独立为 `a11-terminal` 库**，盘古（开天时补录）、nvwa（启动时采集、`terminal_fingerprint` 命令）、`collector`（终端信息采集 egui 工具，原 `asset` / `pc_ledger`）共用同一份代码；设备采集由 `collector`（egui 工具，导出资产表 / 指纹，或以 1 号匿名用户发终端确认流程）承接，样本查看与台账面板已取消，盘古不再提供 `--device` 与设备面板；认定规则仍在 `a11::terminal`，采集端只负责取值与组报文；采集用的 PowerShell 子进程带 `CREATE_NO_WINDOW`，图形界面双击不闪控制台（手动命令行调用仍可见）
- **设备表时间统一**：`terminals.os_install_time` / `first_seen` / `last_hello` 存 `BeijingDateTime` 内部 i64 毫秒（旧 TEXT 行由盘古打开时换算，管理页读时兼容）；collector 台账、管理口终端表、collector 表头一律用英文字段名，时间列显示时换算回 `YYYY-MM-DD HH:MM:SS`
- 企业邮箱**可选**（花名册 K 列，可留空或 `/` 占位；填了须小写完整地址），不查重、不建唯一索引，只作联系方式；**身份证原文不进 a11**（归人事库），仅在盘古导入时用于 GB11643 校验与推导初始密码
- **建库与花名册导入都只在盘古工具**（`pangu.exe`）：服务端不新建库文件、不迁移结构、不注入创世账号，避免逻辑形成后门。Excel 解析/批量写库在 pangu 本地完成，逐行严格校验、宁少勿错，不合规行整行拒绝并列出原因；漏掉的人用网页「录入人员」逐个补录，网页没有 Excel 导入
- 业务层人人可建群、单人录入（无 admin/user/hr 角色）；**资源层的写权另按归属判**：拥有者可写、读者只读，身份证原文不在 a11 侧查阅

**统一会话模型**
- 领域层用 `Group` 表达会话，成员关系用 `Relation`（多父 DAG）表达，线上仍以 `conversation` 命名保持前端兼容
- 成员恰好 2 人 = 私聊；≥3 人 = 群聊
- 同一对用户之间反复发起私聊会复用已有会话，不产生重复会话

**消息**
- 全量消息持久化到 SQLite；送达的唯一真相是 `msg_cursors`（每个用户的会话游标），离线者登录时按**游标差集**补发未拉到的消息（旧 `offline_queue` 已删除，不记名单、不推完即删）
- 在线消息实时推送；历史分页与增量同步（`pull_blocks`）

**安全**
- HTTPS（进程内或 Caddy 终结）、HSTS / CSP 安全响应头、CORS 白名单（默认只允许同源）
- 登录三级限流（按工号 / PANGU 从严 / 按 IP 全局）、会话空闲过期、审计日志落盘
- 详见下方「HTTPS 与安全部署」

## 目录结构

```
a11/
├── Cargo.toml                # workspace：九个 crate，统一依赖版本（0.1.1）
├── crates/
│   ├── a11-core/             # 领域内核 + 唯一 schema 真源（db.rs / schema.rs，建库仅盘古调用）
│   │   │                     # + 花名册解析 + 资源类型播种（resource_types.rs）+ 移交（transfer.rs）
│   │   └── src/model/        # Id / DateTime / principal / relation / sync / delta / entities
│   ├── a11-semantic/         # 本地语义底座（fastembed + ONNX Runtime），独立不挂 core
│   ├── a11-plugin/           # 插件装载支撑
│   ├── a11-terminal/         # 设备采集共享库：本机指纹 / 规范化锚点 / terminals 补录 / terminal_hello 报文
│   ├── a11-server/           # 服务端 bin（默认运行）：Axum HTTP(S) + 按职责拆分的业务模块
│   │   ├── src/server/       # main（axum::serve / bind_rustls）/ config / tls / audit
│   │   │                     # http（路由与中间件）/ state / db / manage（回环管理口）
│   │   │                     # api / api_auth / api_chat / api_resource / api_sync / api_flow
│   │   │                     # api_device / api_terminal / api_migration / api_dispatch / util
│   │   └── tests/            # e2e.py、e2e_enroll.py、e2e_hr_sync.py、e2e_md.py、e2e_identity_view.py 等
│   ├── collector/            # 终端信息采集工具（egui GUI + CLI，原 asset / pc_ledger）：导出资产表 / 指纹，或以 1 号匿名用户发终端确认流程
│   ├── it_owner/              # 信息中心本地写入工具（bin + GUI）
│   ├── pangu/                # 盘古：本地建库工具（GUI 预览「开天」+ --init / --init-slim CLI；唯一建库/移交/写花名册入口）
│   │                         #  exe 内嵌 a11 图标（蓝圆+大写 A）、GUI 子系统不弹 cmd；
│   │                         #  GUI 不选花名册也能「开天」建空库，之后在网页逐人录入；
│   │                         #  开天时补录本机设备并绑 owner=0；移交调度库/信息中心给服务器
│   └── nvwa/                 # Tauri 2 桌面壳：WebView 直连服务器 + 托盘 + 设置 + 设备指纹 + 离线副本库
├── frontend/                 # 纯静态网页，由服务端托管，壳也直接复用
│   ├── index.html            # 页面骨架（登录、改密、三列工作台、录入）
│   ├── css/                  # theme / auth / app / enroll 分层样式
│   └── js/                   # core / auth / chat / enroll / workbench / app 分层脚本
├── deploy-secure/            # Caddy 配置样例、安全版启动脚本、部署说明
└── Cargo.lock
```

## 编译与运行

前置条件：Rust（edition 2024，建议 1.85+）、Windows 10/11、现代浏览器；Tauri 壳另需 WebView2 与 MSVC 工具链。

```bash
cd a11
cargo build --release

# 第一步：用盘古工具「开天」建库（GUI 选花名册预览后开天，或 CLI）
pangu.exe --init-slim a11_center.db          # 瘦身版：中心 terminals 11 列、显示器不收录，生产用这个
# 或 pangu.exe --init a11_center.db --roster 花名册.xlsx   # 完整版，会带回 monitors，一般不用

# 开天一次建齐五库：中心 a11_center.db + 人事 a11_hr.db + 信息中心 a11_info.db
#                  + 增量链 a11_chain.db + 会话 a11_message.db；并播种创世账号 PANGU(0) 与资源类型

# IT 台账维护：collector.exe（原 asset.exe；采集 / 本地源库维护 / 上传增量，走流程发 0 包）
# 命令行：collector.exe --json | --hello | --out <文件> | --xlsx <文件> | --push

# 第二步：启动服务端（只打开既有库，库不存在会报错退出）
set A11_TLS=1
server.exe 0.0.0.0:42024                     # 进程内 HTTPS
```

浏览器打开 `https://127.0.0.1:42024`（自签证书首次访问：高级 → 继续前往）。
用 **PANGU（工号 0）** 和初始密码登录，从工作台「录入人员」建档后即可用新工号登录体验私聊、群聊与离线补发。
同一浏览器多个标签页共享会话；不同浏览器可同时登录不同账号。

正式部署推荐 `deploy-secure/start-secure.bat` + Caddy（见 `deploy-secure/安全部署说明.txt` 与 `Caddyfile-局域网.conf` / `Caddyfile-广域网.conf`），后端只监听 `127.0.0.1`，由 Caddy 对外提供 HTTPS。

**当前正式运行目录：`D:\Program Files\a11`**。该目录自包含 exe / frontend / tls / 数据库 / 审计日志；`_launch_hidden.py` 把 `A11_DB` 固定为本目录的 `a11_center.db`，人事 / 信息中心 / 增量链 / 会话库按同目录推导，审计与证书路径也固定在本目录。旧库归档在 `_old_db_20261214/`（未删除，可回滚）。**注意**：目录里的 `start.bat` 仍写着旧库名 `a11_identity.db`，实际由 `_launch_hidden.py` 拉起时纠正，勿手动用 start.bat 的旧变量判断现行库名。Deployment 后需确认该 bat 与脚本口径一致。

源码改完后执行：

```powershell
powershell -ExecutionPolicy Bypass -File scripts\sync-release.ps1
```

程序图标统一规范（由 `scripts/gen_icons.py` 生成，免 PIL）：蓝色圆底 + 白色字母——
`pangu` 用大写 **A**（建库主入口），`nvwa / collector / server` 统一用小写 **a**。
每个 crate 的 `icons/icon.png`（窗口/托盘图标）与 `icons/icon.ico`（exe 文件图标，经 `icon.rc` 嵌入）都由脚本产出；重做图标只需改脚本再跑一次，然后重新 `sync-release.ps1`。

脚本在源码 `target/release` 编译 `server / pangu / collector / nvwa` 四个二进制，然后：
- 四个 exe 同步到 `D:\Program Files\a11`，旧 exe 自动加时间戳备份；
- **三个客户端下载包** `pangu.exe / nvwa.exe / collector.exe` 同步到 `frontend/dl/`，供启动页下载——所以发版后从启动页下载的永远是同一批源码编出来的客户端，不会新版服务端配旧客户端；
- `frontend/` 整目录同步到运行目录。

**不会触碰数据库文件**。首次在新目录建库用 `pangu.exe --init-slim a11_center.db`。`frontend/dl/*.exe` 不入库（由脚本从构建产物生成），只提交源码。

客户端更新流程：改完源码 → 跑一次 `sync-release.ps1`（服务端 + 三客户端 + 下载包一起刷新）→ 管理口点「优雅重启」让服务端加载新 exe；用户下次从启动页下载即得到新客户端，本机已有 exe 需自行覆盖。

## 管理口（配置 / 关停 / 重启 / 资源调度中心阅读）

管理动作不混在业务口里：服务端另开一个管理口，默认 `https://127.0.0.1:42025`（本机地址；实际绑 `0.0.0.0:42025`，局域网可用 `https://<本机IP>:42025` 访问）。端口可在管理页或 `server.json` 改（`A11_MANAGE_PORT` 优先级更高），业务口地址由 `addr` 决定，两口不能同端口。**2026-12-18 用户定调：局域网可访问，保护靠 PANGU（工号 11）+ 业务密码登录**，cookie 与业务口隔离，HTTPS 时带 Secure。

管理页分两个页签：

- **运行与配置**：监听地址 / HTTPS / 运行时长 / 用户与在线数；阈值、白名单、审计路径与两口端口写入 `server.json`（下次重启生效，环境变量覆盖项会明确提示）。服务控制有两个按钮：
  - **优雅重启**：`POST /api/restart`，经 watch 通道发 `Restart`，等业务口与管理口都在途收尾退出、端口释放后，由旧进程用相同命令行参数与环境变量拉起新进程重新接管（`CREATE_NEW_CONSOLE` 独立控制台）；管理 token 只在内存，重启即失效需重新登录。审计事件 `mgmt_restart`。
  - **优雅关停**：`POST /api/shutdown`，同样收尾流程但不再拉起新进程，审计事件 `mgmt_shutdown`。两者都避免在途 SQLite 写入被强杀。
- **资源调度中心阅读**：为检查权利链条与分库落实情况提供的**只读**视图，不提供任何写操作。
  - 总览展示服务端**实际打开**的中心 / 会话 / 人事源 / 信息中心 / 增量链库路径与存在性、审计日志位置、PANGU 创世种子与兜底终端 `Terminal:0` 是否已注入；
  - 结构核对按开库校验的同一套清单逐表列出必需列、实际列、缺失列与废弃列（如 `users` 不应再有 `id_card_i64` / `role` / `created_at`；中心 `terminals` 应为 11 列）；
  - 表内容按权利链条顺序分组展示：主体（`users` / `departments` / `department_members` / `terminals`）→ 授权（`device_users` / `terminal_requests` / `resources` 读者名单）→ 客体（`resources`，`owner_id` 为归属真源）→ 过程（`resource_migrations` / `flows` / `flow_steps`）→ 审计（`app_log`）。列全部显式白名单，**任何视图都不含 `password` 哈希**；id 一律按十进制文本输出，避免浏览器精度丢失；会话表在独立的 `a11_message.db`，不进本页；
  - 审计日志尾部可直接查看，验证「每次阅读都写审计」本身已落实。

对应只读接口（均需管理口登录）：`GET /api/identity/overview`、`GET /api/identity/table?name=<白名单表名>`、`GET /api/identity/audit?lines=<1..500>`。每次阅读写一条 `mgmt_identity_read` 审计记录；表名白名单外一律 400。

## HTTPS 与安全部署

两种 HTTPS 方式，按部署场景二选一：

| 方式 | 配置 | Cookie Secure / HSTS | 适用 |
| --- | --- | --- | --- |
| 进程内 HTTPS | `A11_TLS=1`（axum-server + rustls，自动生成自签证书） | 自动开启 | 单机 / 局域网直连 |
| Caddy 反代 | `A11_PUBLIC_SCHEME=https`，后端只监听 `127.0.0.1` | 由该变量显式开启 | 局域网 / 广域网正式部署 |

主要环境变量（完整表见 `crates/a11-server/src/server/config.rs`）：

命令行位置参数 > `A11_ADDR` / `A11_MANAGE_PORT` > `server.json` > 内置默认。

| 变量 | 默认 | 含义 |
| --- | --- | --- |
| `A11_ADDR` | `0.0.0.0:42024` | 业务口监听地址（host:port），也可由命令行第一个参数指定 |
| `A11_TLS` | 关 | 进程内 HTTPS（rustls） |
| `A11_TLS_CERT` / `A11_TLS_KEY` | `tls/a11_cert.pem` / `tls/a11_key.pem` | 证书与私钥，可换 CA 签发证书 |
| `A11_PUBLIC_SCHEME` | `http` | 对外协议；`https` 时启用 Secure Cookie + HSTS（反代场景） |
| `A11_ALLOWED_ORIGINS` | 空 | 跨源 Origin 白名单（逗号分隔）；空 = 只允许同源 |
| `A11_SESSION_HOURS` | 24 | 会话空闲过期（小时） |
| `A11_LOGIN_MAX_FAIL` | 5 | 按工号登录失败阈值 |
| `A11_PANGU_LOGIN_MAX_FAIL` | 3 | 0 号（PANGU）从严阈值 |
| `A11_IP_LOGIN_MAX_FAIL` | 20 | 按 IP 全局失败阈值（防换号扫号） |
| `A11_LOGIN_LOCK_MINUTES` | 15 | 限流锁定时长（分钟） |
| `A11_AUDIT_LOG` | `a11_audit.log` | 审计日志文件 |
| `A11_MANAGE_PORT` | 42025 | 管理口端口（绑 0.0.0.0，局域网可访问，须 PANGU 登录） |

## 端到端测试

服务端运行后另开终端（登录、录入、私聊复用、建群、消息收发、离线补发、分页、增量同步、身份证查阅等）。临时库必须先由盘古 CLI 建好：

```bash
pangu.exe --init-slim <临时目录>/a11_center.db
set A11_DB=<临时目录>/a11_center.db
server.exe 127.0.0.1:42024
python3 crates/a11-server/tests/e2e.py
```

其他黑盒测试各自建临时库：`e2e_enroll.py`（单人录入，脚本内部调盘古）、`e2e_hr_sync.py`（人事增量上传/拉取/归档）、`e2e_md.py`（Markdown 文档）、`e2e_identity_view.py` / `e2e_manage.py` / `e2e_restart.py`（回环管理口只读视图 / 配置 / 重启）。全部在临时库上跑，避免污染生产数据；`A11_DB` 指向的中心库必须已由盘古建好。

## 数据存储

由**盘古工具开天时一次建好五个** SQLite 库，服务端只打开既有库、不建库、不迁移、不注入创世账号（建库权即安全底线，避免服务端逻辑形成后门）：

- `a11_center.db`（资源调度中心，可用 `A11_DB` 环境变量覆盖路径，拥有者＝服务器）：主体 / 授权 / 客体 / 过程 / 审计五段权利链条，含 `users` / `departments` / `department_members` / `terminals`（11 列）/ `terminal_macs` / `terminal_disks` / `app_log`（运行副本）/ `server_info` / `resource_types` / `resources` / `resource_migrations` / `flows` / `flow_steps` / `terminal_requests` / `device_users`。**显示器不收录**，中心不放会话数据、不留 IT 资产关系副本。
- `a11_hr.db`（人事源，同目录推导）：`users` / `departments` / `department_members` / `hr_staff` / `hr_leave` / `hr_contract` / `hr_position` / `hr_change` / `hr_certificate`；owner 仍 0（盘古代持）。
- `a11_info.db`（信息中心源，同目录推导；旧 `a11_log.db` 已改名，别名 log→info）：`app_log` 是运行日志**真源**（启动诊断 + 业务审计）；已移交服务器。
- `a11_chain.db`（增量链库，同目录推导）：`hr_chain` / `it_chain` / `info_chain` / `identity_chain` 四条链 + 各自 `_history` + `target_user`；服务器 IT 资源的唯一副本就是 `it_chain`（流程返回 0 包＝全量，含全部资产字段）。
- `a11_message.db`（会话库，同目录推导，**不设独立环境变量**）：`groups` / `relations` / `messages` / `msg_cursors`。

一个 SQLite 连接 ATTACH 五库：`main` = 中心，`AS hr` / `AS info` / `AS chain` / `AS msg`；业务 SQL 未限定表名自动路由。运行日志真源在 `info.app_log`，中心 `main.app_log` 只是运行副本。

所有主键均为 **INTEGER i64**，由 `BeijingTimeId` 单调生成器按 `IdKind` 位编码产生（高 14 位为类型，低 48 位为时间戳）。
线上 JSON 仍用十进制字符串承载 id，在收发边界通过 `id_string()` / `parse_id()` 转换，避免 JS `Number` 精度丢失。
`users` 当前 5 列：`id / password / name / phone / email`（`password` 存 argon2 哈希）；`email` 可 NULL、可选、不查重、无唯一索引。账号创建时间由 id 的时间戳表达。**部门不存 users 文本列**，改由 `departments(id,name,parent_id)` 自含层级 + `department_members(user_id,dept_id)` 成员关系表达（`IdKind::Department=0x0004`），随 Ready 的 `departments` 字段下发整棵树。根节点 `parent_id = 0x0004 << 48 = 1125899906842624`（高位 Department、低位 time=0），不用裸 `0`（裸 0 的 kind 是 User/PANGU）。

| 库（别名） | 表 | 用途 |
| --- | --- | --- |
| 中心 main | `users` | 工号、argon2 密码哈希、真实姓名（`IdKind::User`） |
| 中心 main | `departments` / `department_members` | 部门树与用户归属（`IdKind::Department=0x0004`；根 = `0x0004<<48`） |
| 中心 main | `terminals` / `terminal_macs` / `terminal_disks` | 终端台账（11 列）与设备重装 / 克隆识别锚点 |
| 中心 main | `resource_types` / `resources` | 资源类型（1=hr / 2=it / 3=identity / 4=info）与资源实例，`resources.owner_id` 是归属唯一真源 |
| 中心 main | `resource_migrations` / `flows` / `flow_steps` | 六步移交单与流程持棒 |
| 中心 main | `terminal_requests` / `device_users` | 待 IT 确认设备与设备使用授权（`state=2` 为撤销保留行） |
| 中心 main | `app_log` / `server_info` | 运行日志副本与服务器身份固化信息 |
| 人事 hr | `users` / `departments` / `hr_*`（9 张） | 人事源真源，花名册导入写这里，投影到中心副本 |
| 信息中心 info | `app_log` | 运行日志真源（中心同名表为副本） |
| 增量链 chain | `hr_chain` / `it_chain` / `info_chain` / `identity_chain`（+ `_history` / `target_user`） | 四链全量历史，服务器唯一备份与读者拉取来源 |
| 会话 msg | `groups` / `relations` | 统一会话（2 人私聊 / 多人）与成员关系 |
| 会话 msg | `messages` / `msg_cursors` | 全量消息历史与增量游标 |

**不做历史迁移**：服务端启动时校验中心库表 / 列，发现旧结构（如 25 列 terminals、含 monitors）直接报错退出；重建请用 `pangu.exe --init-slim`。所有结构变更由盘古统一落地，schema 唯一真源在 `crates/a11-core/src/schema.rs`。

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

命令与事件的 JSON 形状沿用协议：请求带 `cmd`，事件带 `evt`，`ClientMsg` / `ServerMsg` 定义于 `crates/a11-core/src/model/messages.rs`，增量 `Delta` 定义于 `crates/a11-core/src/model/sync/delta.rs`。
主要命令：`login` / `logout` / `resume` / `change_password` / `list_users` / `list_conversations` / `create_conversation` / `send_message` / `list_messages` / `pull_blocks` / `id_card_query` / `create_user`；
主要事件：`ready` / `ok` / `error` / `users` / `conversations` / `conversation_created` / `message` / `messages` / `blocks` / `offline_delivered`。

> 命令即时事件（随 `/api/cmd` 的 `responses` 返回）与服务端广播事件（进入 `/api/events` 队列）是两条通道，前端由 `invoke()` 统一分发。

**历史分页**：`list_messages { conv_id, before, limit }` 按消息 id 倒序取一页，`before` 为空表示从最新开始；响应 `messages` 携带按 id 升序的 `messages` 与 `has_more`，前端「加载更早」按钮用首条 id 作下一页游标。

**增量同步**：领域 `Delta[id,next_id)` 已接入在线协议。`pull_blocks { cursors, limit }` 的 `cursors` 是 `HashMap<会话资源id, 下一条增量起点>`（wire 串，空 map = 所有可见会话从头拉），**一个群一份会话资源、游标按资源分开记**；返回 `blocks: Vec<Delta>`（`Delta` 定义于 `crates/a11-core/src/model/sync/delta.rs`，三个 id 走 base64 句柄避开 JS 精度问题、payload 为 UTF-8 文本），前端按增量 `next_id` 推进各自游标。旧 `message` 实时推送通道保留，二者按 id 去重。人事 / IT 另有 `pull_hr_blocks` / `pull_it_blocks` 从 `a11_chain.db` 对应链拉取。

## 领域内核

`crates/a11-core/src/model/` 按旧 bridge 内核的设计原则重建，与线上协议层解耦：

- **自有基元排它**：`Id<OFFSET_MS>` 为 i64 位编码（14 位 kind + 48 位时间），负数表示删除；`DateTime<OFFSET_MS>` 以 2000-03-01 本地零点为基准；`Rgba8` / `SignalStatus` / `Marked<T>` 提供颜色与信号状态。
- **时区泛型**：`BeijingId` / `BeijingDateTime` / `BeijingTimeRange` 等别名走 `Timezone::BEIJING` 常量；`Duration` 为精确毫秒，`Period` 为粗略年月。
- **时间库独立成 `const-time`**：纯时间类型（`DateTime` / `Duration` / `Period` / `TimeRange` / `Timezone` 及浮点、字符串扩展）已提取为零第三方依赖、全 `const` 的独立 crate，发布在 crates.io（<https://crates.io/crates/const-time>），源码在 `E:\source\const-time`；本仓库通过 `const-time = "1.2.2"`（`features = ["win32", "tz-beijing"]`）引用，不再含本地 path 依赖。`a11::time` / `a11::model::*` 一律重导出，内核引用零改动；默认时区别名 `DefaultDateTime` / `DefaultDateTimeRange` 直接重导出 `const_time::Default*`，随 `tz-*` feature 切换。`TimeId` 因依赖 serde 与 Id/IdKind 仍留在 `id` 模块。
- **主体与关系**：`User` / `Group` / `Terminal`，`Relation` + `RelationSet` 支持多父 DAG（祖先、后代、到根路径、防环）。
- **资源数据化**：`ResourceKind` 是数据记录而非 Rust enum，`Resource` 的 payload 为 `Vec<u8>`。
- **区间增量同步**：`Block[id,end)` + `Changes(RawChange)`，无显式 ChangeOp，操作由资源 id 符号与增量起点比较推断。

内核内部沿用 `crate::id` / `crate::time` / `crate::principal` / `crate::sync` 引用，`lib.rs` 将其再导出为根级别名，因此移植代码零改动即可编译。

## 企业通讯录资源模型（设计约定，后续迭代依据）

Excel 导入只在**盘古工具**执行；导入对象是**部门 + 用户**，二者共同构成**企业通讯录资源**——全局共享资源，**所有员工界面都会展示**，不是某个会话内的私有名单。

- **多级树，不是 2 级分组**：与 QQ 等「分组 → 好友」两级结构不同，部门可层层嵌套，不限层级。
- **部门表独立且自包含**（v3.1 定稿，v3.2 补根节点高位）：`departments(id,name,parent_id)` 用 `parent_id` 表达层级（根 = `0x0004<<48`，不是裸 0），`department_members(user_id,dept_id)` 表达用户归属，二者都不进 `relations`；`users` 表不再有 `dept` 文本列。部门 id 用独立 kind `Department=0x0004`。
- **群/项目仍用 `Group`**：`groups` + `relations` 只承担会话（2 人私聊 / 多人群聊）与资源归属，不再承载部门。
- **展示层限定层数**：存储允许多级，但**渲染时限定最大层数（如 8 层）**，从展示侧消除无限递归的可能。

> **当前状态**：`crates/a11-core/src/roster.rs`（仅 pangu `roster` feature）按花名册 B/C/D 列的 `" / "` 路径逐级建 `departments`（同名同父复用），末端部门写 `department_members`；服务端 Ready 下发 `departments` 整棵树，前端据此渲染通讯录。单人录入页不再有部门输入框。

**通讯录全员可读、无需权限控制**，是「断网可查看」的第一批数据：`nvwa` 内部页面在线时，`bridge_cmd` 转发 `login`/`resume` 响应，嗅探其中的 `ready` 事件，把 me/users/departments 整份写入 exe 同目录的独立副本库 `a11_contacts.db`（不碰服务端中心库）；断网时 `resume` 失败，前端回退调 `offline_ready` 读副本还原 ready，进入只读离线工作台照常查看通讯录。换服务器地址副本自动作废，需在线重新登录一次。副本逻辑在 `crates/nvwa/src/contacts_db.rs`（7 项单测），前端分流在 `core.js:takeOfflineReady` / `app.js:resumeSession`。消息历史不在本轮下发范围。

**人事增量同步（写侧，§0A/§0B 落地）**：女娲内部页面「人事」工具是编辑入口——每个编辑动作（增/改/删/标记）经 `hr_stage_action` 记一条增量记录（`op` + 资源 id + 整行快照 JSON，身份证原文出站裁剪、字段集与列序按建表固定）暂存在本机 `a11_hr_actions.db`；**只有点「保存并上传」**才触发 `hr_save`，把这段时间内的动作按资源 id 压缩成一条增量（`Changes` 同 id 后者覆盖，最后一次动作定净操作）经桥上传。服务端 `api_sync` 以链表把整增量原样存进增量链库 `a11_chain.db` 的 `hr_chain`（不解读、不合并），`start=0` 的全量包把当前链转入历史表作新起点；读者用 `pull_hr_blocks` 逐项拉取、客户端拼接。领域压缩逻辑在 `crates/a11-core/src/hr_sync.rs`（9 项单测），本地队列在 `crates/nvwa/src/hr_actions.rs`，端到端见 `crates/a11-server/tests/e2e_hr_sync.py`（上传/拉取/全量归档/未登录拒绝）。当前落地的是「已登录 + 审计记录 device_id」写权；严格的「device_id → owner 且设备 confirmed」校验接口已在 `api_sync::check_write_auth` 标出，待设备映射链补齐后接入。完整 8 表专用编辑表单是下一步（当前为通用动作录入入口）。

**Markdown 文档（2026-12-03）**：渲染统一在 `a11-core/src/md.rs`（pulldown-cmark + ammonia 白名单清洗，前端不引 JS markdown 库，聊天 Markdown 化直接复用）。两条入口共用一套协议与渲染：① 女娲托盘「Markdown 编辑器…」开本地独立窗（`dist/md/`），打开/编辑/另存本机 .md，三视图（编辑/预览/分栏）；② 网页版/女娲内部页「文档」工具只操作服务端 `server_md/`（exe 同目录）下的 md，偏手机浏览——列表/打开/新建/保存/删除，编辑时经 `md_render` 服务端即时预览。协议变体 `md_list/md_read/md_render/md_write/md_delete`，服务端 `api_md` 要求登录、文件名白名单防路径穿越、写临时文件原子改名，端到端见 `crates/a11-server/tests/e2e_md.py`。

## 已知限制

- PANGU 生命周期（见《盘古开天.md》《源库归属重构方案-2026-12-14.md》）：创世建库 + 注入创世种子已落地；调度库与信息中心已移交服务器；人事 / IT 仍由盘古代持（`owner=0`，未移交）。应急期「拥有者本地写 → 增量 → 上传链 → 合并 → 人工确认覆盖」只落地设备准入一环，完整闭环待做。**特殊公民 / 未登录救世通道已作废，不得复活。**
- 实时性仍靠 150ms HTTP(S) 轮询（同一会话事件由服务端积压、前端定时取走）；Axum 已具备 `WebSocketUpgrade`，但协议尚未切换，当前仍是轮询。
- 会话 token 只存内存，服务端重启后浏览器需重新登录；匿名会话无过期回收。
- 消息发送为纯文本；群聊创建、单人录入、身份证查阅入口全员可用。
- 增量目前只承载消息资源（删除标记 `RawChange::deleted` 已在领域层支持，在线协议暂未下发删除增量）。
- PANGU 初始密码写在源码中（存哈希）；无强制改密流程，登录后请从工具列「改密」主动修改。
- 审计目前仍是落盘日志文件（真源在 `info.app_log`），中心 `main.app_log` 为运行副本；身份证原文归人事库，a11 侧只留压缩 `id_card_i64` 用于展示与校验。
- 离线能力依赖 Tauri 壳；纯网页版必须在线。

## HTTP 层技术说明（Axum）

HTTP 层已由手写实现迁移到 **Axum 0.8**，这是现行架构，不是规划项。迁移只替换传输与路由层：`ClientMsg` / `ServerMsg` 协议定义在 `crates/a11-core/src/model/messages.rs`，业务逻辑在 `api*` 模块，e2e 是 HTTP(S) 黑盒；路由 / JSON / Cookie 形状保持不变，现有 e2e 可原样复用。这也符合「HTTP API 是唯一通讯内核」的架构约束。

采用 Axum 后的收益：

- 路由与中间件由框架承担，HTTP 层只留路由表与安全策略，不再维护手写编解码；
- 连接默认 keep-alive，150ms 事件轮询复用连接，不再每请求新建 TCP 连接；
- 进程内 HTTPS 用 `axum-server` 的 rustls 绑定，与本项目自签证书生成逻辑对接；
- 后续若把轮询换成推送，可直接用 Axum 的 `WebSocketUpgrade`，无需再重写 HTTP 层。

当前仍需注意的边界：

- `AppState.db` 仍是 `Arc<Mutex<rusqlite::Connection>>`，async handler 中的同步查询会占用 tokio worker；Axum 不解决这个阻塞点，并发成为瓶颈时需引入 `spawn_blocking` 或连接池。
- Caddy 反代场景下后端看到的 TCP 对端是 `127.0.0.1`，按 IP 的登录限流计数的是代理地址；若要按真实客户端 IP 限制，需要额外处理转发头或 Proxy Protocol（当前未实现）。
