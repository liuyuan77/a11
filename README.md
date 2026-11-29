# a11 — 综合通讯平台（Rust）

集登录认证、企业通讯录、聊天（群聊/私聊统一）、消息持久化与离线补发于一体的协同平台。
服务端用 Rust + Tokio + SQLite，前端为纯静态 HTML/CSS/JS（无需 npm 构建），由服务端直接托管。
**对外一律 HTTPS**：进程内 rustls 自签/正式证书（`A11_TLS=1`），或由 Caddy 反向代理终结 TLS。

桌面端 **nvwa（Tauri 2 壳）与网页同步开发**，加载同一份前端、复用同一套服务端协议；离线能力是 Tauri 壳的优势。

> 项目最终目标：Win10/11 上的 Rust EPC 综合管理平台（聊天 + 流程 + 计划 + 界面 + 登录权限）。
> 本版本先落地登录、通讯录与聊天基座。

## 产品形态：网页与 Tauri 壳并行（双轨同步）

- **功能同源**：网页版与 Tauri 壳加载的是同一份前端（登录、改密、通讯录、录入、聊天等），共用 `/api/cmd` 与 `/api/events` 协议。不存在"网页版是功能子集"或"壳专用业务功能"。
- **分工不同**：
  - **网页版**：零安装、浏览器直达，适合联网场景，以及管理层审查、流程、计划等管理动作。
  - **Tauri 壳（nvwa）**：WebView2 直连服务器，业务前端 100% 复用；提供托盘、服务器地址设置、自签证书信任、设备暗线握手（`device_hello`）等桌面能力。**离线能力是 Tauri 壳的优势**——网页版依赖在线连接。
- **架构约束**：服务端 HTTP(S) API 是唯一通讯内核；壳不另起后端、不打包业务前端，只负责承载与设备侧能力。

## 功能

**认证与账号**
- 登录标识**只有工号**（用户 id 的十进制字符串）；姓名 / 企业邮箱 / 手机号 / 身份证四类旧标识已全部关闭，无登录名字段
- 密码用 argon2 哈希存储，永不落明文；服务端会话用 HttpOnly Cookie（`a11_sid`），HTTPS 下带 `Secure`
- 修改密码由用户从工具列「改密」主动发起（校验旧密码）；**无强制首登改密机制**
- 创世种子 **PANGU**：工号 `0`，由**盘古工具建库时**写入，初始密码硬编码为哈希；权限与普通用户完全一致（无角色字段）
- 企业邮箱为完整地址（花名册 K 列，如 `wanglei2@edri.cn`），建部分唯一索引；身份证压缩值独立存 `id_cards` 表，经专用接口查阅，不进全员快照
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
├── Cargo.toml                # workspace：四个 crate，统一依赖版本
├── crates/
│   ├── a11-core/             # 鸿蒙：领域内核 + 库结构（建库仅盘古调用）+ 花名册解析（roster）
│   │   └── src/model/        # Id / DateTime / principal / relation / sync / delta / entities
│   ├── a11-server/           # 服务端 bin（默认运行）：server/ 下按职责拆分
│   │   ├── src/server/       # main / config / tls / audit / http / state / db / query
│   │   │                     # api / api_auth / api_chat / api_admin / api_device / util
│   │   └── tests/            # e2e.py（11 项）、e2e_enroll.py
│   ├── pangu/                # 本地数据库初始化工具（GUI 预览确认建库 + --init CLI；唯一能建身份库/写花名册的入口）
│   └── nvwa/                 # Tauri 2 桌面壳：WebView 直连服务器 + 托盘 + 设置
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
pangu.exe --init a11_identity.db             # 可选 --roster 花名册.xlsx

# 第二步：启动服务端（只打开既有库，库不存在会报错退出）
set A11_TLS=1
server.exe 0.0.0.0:42024                     # 进程内 HTTPS
```

浏览器打开 `https://127.0.0.1:42024`（自签证书首次访问：高级 → 继续前往）。
用 **PANGU（工号 0）** 和初始密码登录，从工作台「录入人员」建档后即可用新工号登录体验私聊、群聊与离线补发。
同一浏览器多个标签页共享会话；不同浏览器可同时登录不同账号。

正式部署推荐 `deploy-secure/start-secure.bat` + Caddy（见 `deploy-secure/安全部署说明.txt` 与 `Caddyfile-局域网.conf` / `Caddyfile-广域网.conf`），后端只监听 `127.0.0.1`，由 Caddy 对外提供 HTTPS。

## HTTPS 与安全部署

两种 HTTPS 方式，按部署场景二选一：

| 方式 | 配置 | Cookie Secure / HSTS | 适用 |
| --- | --- | --- | --- |
| 进程内 HTTPS | `A11_TLS=1`（rustls，自动生成自签证书） | 自动开启 | 单机 / 局域网直连 |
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

第一步分库（2026-11-29）后，**盘古工具先建好两个** SQLite 库，服务端只打开/写入数据：

- `a11_identity.db`（身份库，可用 `A11_DB` 环境变量覆盖路径）：
  `users` / `groups` / `relations` / `id_cards` / `terminals`
  - `a11_resource.db`（资源库，自动在身份库同目录推导，**不设独立环境变量**）：
  `messages` / `offline_queue`；库不存在时由服务端创建空表（只有消息结构，无身份数据）

一个 SQLite 连接同时打开两库（`ATTACH ... AS res`），业务 SQL 未限定表名自动路由，无需改查询代码。
**后续方向**：资源按来源/修改权拆成多个文件（用户 2026-11-29 初步考虑），当前仍是单资源库。

所有主键均为 **INTEGER i64**，由服务端 `BeijingTimeId` 单调生成器按 `IdKind` 位编码产生（高 14 位为类型，低 48 位为时间戳）。
线上 JSON 仍用十进制字符串承载 id，在收发边界通过 `id_string()` / `parse_id()` 转换，避免 JS `Number` 精度丢失。
`users` 当前 6 列：`id / password_hash / name / dept / phone / email`；账号创建时间由 id 的时间戳表达。

| 库 | 表 | 用途 |
| --- | --- | --- |
| 身份 | `users` | 工号、argon2 密码哈希、真实姓名（`IdKind::User`） |
| 身份 | `groups` | 统一会话，含 2 人私聊与多人群聊（`IdKind::Group`） |
| 身份 | `relations` | 用户 ↔ 群成员关系：`id` = 用户，`parent` = 群 |
| 身份 | `id_cards` | 身份证压缩值，经专用接口查阅（第二步移交人事库） |
| 身份 | `terminals` | 终端台账（设备认定状态机） |
| 资源 | `messages` | 全量消息历史（`IdKind::Resource`） |
| 资源 | `offline_queue` | 离线用户的待投递消息 |

**开发初期不做历史迁移**：服务端启动时校验身份库表/列，发现旧结构直接报错退出；重建请用盘古工具。所有结构变更由盘古统一落地，细节见 `docs/身份库结构清单.md`。

## HTTP 接口与协议

服务端手写最小 HTTP/1.1 实现（无 Web 框架依赖），外层由 rustls 或 Caddy 提供 HTTPS：

| 路由 | 说明 |
| --- | --- |
| `GET /`、`GET /css/*`、`GET /js/*` | 静态网页（frontend/ 目录） |
| `POST /api/cmd` | 命令：请求体即一条 `ClientMsg`；响应 `{ok, responses[]}` 或 `{ok:false, error}` |
| `GET /api/events` | 事件轮询：返回该会话积压的 `ServerMsg` 数组（前端 150ms 轮询） |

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
- **主体与关系**：`User` / `Group` / `Device(Terminal)`，`Relation` + `RelationSet` 支持多父 DAG（祖先、后代、到根路径、防环）。
- **资源数据化**：`ResourceKind` 是数据记录而非 Rust enum，`Resource` 的 payload 为 `Vec<u8>`。
- **区间块同步**：`Block[id,end)` + `Changes(RawChange)`，无显式 ChangeOp，操作由资源 id 符号与块起点比较推断。

内核内部沿用 `crate::id` / `crate::time` / `crate::principal` / `crate::sync` 引用，`lib.rs` 将其再导出为根级别名，因此移植代码零改动即可编译。

## 企业通讯录资源模型（设计约定，后续迭代依据）

Excel 导入只在**盘古工具**执行；导入对象是**部门 + 用户**，二者共同构成**企业通讯录资源**——全局共享资源，**所有员工界面都会展示**，不是某个会话内的私有名单。

- **多级树，不是 2 级分组**：与 QQ 等「分组 → 好友」两级结构不同，部门可层层嵌套，不限层级。
- **层级用关系表实现**：不在 `Group` 里内嵌 `parent_id` 递归字段，统一走 `Relation` / `RelationSet`（多父 DAG）：
  - `id.kind() == Group` → `Hierarchy`，子组属于父组（部门树）
  - `id.kind() == User` → `Membership`，用户属于组
  - 内核已提供递归祖先 / 后代、防环、所有到根路径（`crates/a11-core/src/model/principal/relation_set.rs`）
- **展示层限定层数**：存储允许多级，但**渲染时限定最大层数（如 8 层）**，从展示侧消除无限递归的可能。
- **部门与群共用 `Group`**：二者属性相似，部门、群（及项目）统一用同一个 `Group` 结构体表达，语义由所处 `Relation` 上下文区分，**不另建 `Department` 类型**。这与现有「统一会话模型」是同一条原则。

> **当前状态**：`crates/a11-core/src/roster.rs` 只在 pangu（`roster` feature）下编译，现阶段只产出扁平用户清单，`dept` 仅是文本展示字段，尚未创建部门 `Group`、也未写入 `relations`。上述模型是后续实现通讯录树与全员界面时的依据。

## 已知限制

- PANGU 的完整生命周期（创世移交、托管期占位、应急期写本地库 + 人工确认覆盖）已在设计文档中定义，本阶段仅落地「盘古建库时注入创世种子」。
- 实时性靠 150ms HTTP(S) 轮询（同一会话事件由服务端积压、前端定时取走）；局域网调试足够，后续可升级 WebSocket 长连接。
- 会话 token 只存内存，服务端重启后浏览器需重新登录；匿名会话无过期回收。
- 消息发送为纯文本；群聊创建、单人录入、身份证查阅入口全员可用。
- 增量块目前只承载消息资源（删除标记 `RawChange::deleted` 已在领域层支持，在线协议暂未下发删除块）。
- PANGU 初始密码写在源码中（存哈希）；无强制改密流程，登录后请从工具列「改密」主动修改。
- 审计目前仍是落盘日志文件，入库留第二步；身份证 `id_cards` 暂留身份库，移交人事库留第二步。
- 离线能力依赖 Tauri 壳；纯网页版必须在线。

## 技术决策记录：HTTP 层是否引入 Axum（2026-11-26）

> 本节是当时的决策留痕。此后已落地 HTTPS（进程内 rustls / Caddy 反代）、安全响应头、CORS 白名单、登录限流与审计（见「HTTPS 与安全部署」）；下表中的 TLS / CORS 一栏描述的是评估时点状态。

**结论：现阶段不引入 Axum**，继续保留手写的最小 HTTP/1.1 实现。这是量化比较后的决定，而非「不知道 Axum 好」：

| 维度 | 手写 HTTP（当前） | Axum 0.8.9 + tower-http 0.7.1 |
| --- | --- | --- |
| HTTP 层规模 | `crates/a11-server/src/server/http.rs` 手写编解码与路由 | 约 150 行 handler |
| 依赖 | 无 Web 框架依赖 | 净增约 35 个 crate（hyper / tower / matchit / tracing / futures-*） |
| 首次全量编译 | 已偏慢（calamine + rusqlite bundled） | 明显变长；日常增量影响有限 |
| keep-alive | `Connection: close`，150ms 轮询每客户端约 6.7 次新连接/秒 | hyper 默认支持 |
| CORS / TLS | 已自行补齐白名单与 HTTPS（见上节） | 生态现成 |
| WebSocket | 手写 Upgrade + 帧解析不划算 | `WebSocketUpgrade` 内置 |
| 上游稳定性 | 无依赖，永不 break | 0.x，0.7→0.8 已有破坏性变更 |

**为什么不现在迁**

1. 当前瓶颈在**业务层**不在传输层：部门树通讯录、Group 统一、8 层展示上限都还没做，换框架不会多出任何功能。
2. 本项目是「改 `crates/a11-server/src/server/*.rs` → 重编译 → 跑 e2e」的高频循环，再加约 35 个 crate 会放大首次编译成本。
3. 手写层的近期短板已用零新增依赖的方式补齐（HTTPS、CORS、限流、审计）。

**切换触发条件（满足任一即迁）**：① 上 WebSocket 替代 150ms 轮询；② 需要正式跨域 / 多实例；③ 接口超过 10 个或进入多人协作运维阶段。

**迁移成本可控**：`handle_msg` 与传输层解耦，协议在 `crates/a11-core/src/model/delta.rs`，e2e 是 HTTP(S) 黑盒（`urllib` + CookieJar）。届时只需重写 HTTP 层，领域内核与业务逻辑零改动；只要保持路由 / JSON / Cookie 形状不变，现有 e2e 可原样复用。这也符合「HTTP API 是唯一通讯内核」的架构约束。

**迁移时必须一并处理**：`AppState.db` 是 `Arc<Mutex<rusqlite::Connection>>`，在 async handler 中同步查询会阻塞 tokio worker；Axum 不会自动解决，需配 `spawn_blocking` 或连接池。
