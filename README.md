# a11 — 综合通讯平台（Rust）

集登录认证、通讯录、聊天（群聊/私聊统一）、离线消息缓存于一体的 Web 应用。
服务端用 Rust + Tokio + SQLite，**内置 HTTP 服务，浏览器直接访问即用，无独立客户端**；
前端为纯静态 HTML/CSS/JS（无需 npm 构建），由服务端直接托管。

> 项目最终目标：Win10/11 上的 Rust EPC 综合管理平台（聊天 + 流程 + 计划 + 界面 + 登录权限）。
> 本版本先落地「登录权限 + 聊天」部分，作为平台的基座。

## 产品形态规划（双轨）

- **现阶段 — 纯网页**：当前已实现的全部功能（登录权限、聊天、离线补发、分页、块同步）一律网页化，浏览器直接访问，零安装。
- **后期 — Tauri 壳（普通人员）**：当出现不适合网页的高级功能时（如内嵌 CAD 能力、离线编辑等，目前开发不到），普通人员改用套 Tauri 壳的客户端承载这些更细微的应用；网页版同时保留。
- **网页长期定位 — 管理层**：网页留给管理层用于审查、流程、计划等管理动作。
- **架构约束**：服务端 HTTP API（`/api/cmd`、`/api/events`，协议见 `src/model/delta.rs`）是唯一通讯内核；未来 Tauri 壳复用同一套协议与领域内核，不另起后端。

## 功能

**认证与权限**
- 注册 / 登录，密码用 argon2 算法哈希存储（argon2 crate），永不落明文
- **四类登录标识**：姓名（汉字，重名可后带字母或数值）、**企业邮箱完整地址**（花名册 K 列，如 `wanglei2@edri.cn`，local 为小写拼音）、手机号（11 位全数字）、身份证号（18 位，末位可为 `X`）均可登录；真正标识用户的是领域 `id`（一律由 `TimeId` 生成），四类标识只是映射到 id 的键
- **电话保持字符串** `phone TEXT` 便于 `LIKE` 查找，不压缩；**身份证压缩成 i64** 独立成列 `id_card_i64`（沿用旧版 62 位位布局），**仅作登录标识、不用于用户 ID**；姓名可能重名，命中多条会提示改用唯一标识
- **Excel 导入只执行一次**（服务器启用时用花名册导入第一批用户，确认后入口永久关闭），因此**宁少勿错**：任何一行只要有一处不合规就整行不导入，并在界面「未导入人员」表中列出姓名 / 部门 / 手机号 / 原因，后续用**人员录入**（更严谨的常规录入方式）逐个补录
- 严格校验规则（逐行，按顺序）：姓名须含汉字或字母（排除 `/` 等占位）→ 手机号去空格/连接符后须 11 位纯数字 → 企业邮箱须为完整地址（`/` 占位、含大写、格式不合规一律拒绝）→ 身份证可为空，填了必须通过 GB11643 校验码 → 最后跨行查重（企业邮箱 / 手机号 / 身份证重复的每一行都不导入）
- 身份证为空不算错（可用手机号 / 企业邮箱登录，预览里记提示）；校验码不通过是明确录入错误，宁可少导入也不写可疑数据（错误身份证会作为登录标识串到别人身上）
- 服务端对确认导入的数据**二次复核**（防前端篡改）：同一套规则再跑一遍，另加「与库内已有用户重复」检查，未写入的行随 `import_done.skipped_rows` 返回
- 花名册导入时 ID 批量生成：首个 `TimeId::next_id` 读时钟，其余 `add1_id` 纯递增（同 1 毫秒附近，无需逐条校时）
- 权限全员一致：写权即改权，人人可建群、录入、查阅身份证（2026-11-29 起无角色概念）
- 创世种子 **PANGU**：主体 ID = `0`（`IdKind::User` + time 0，领域内核 `Id::PANGU`），首次启动自动写入用户库，初始密码硬编码为哈希（数据库可改）；创世期它是唯一拥有者，正轨期与普通用户平级（无角色字段）
- 用户名 `PANGU` 为系统保留名，注册时大小写不敏感地拒绝
- 会话用 HttpOnly Cookie（`a11_sid`）标识，登录后同源请求自动携带

**统一会话模型**
- 领域层用 `Group` 表达会话，成员关系用 `Relation`（多父 DAG）表达，线上仍以 `conversation` 命名保持前端兼容
- 成员恰好 2 人 = 私聊；≥3 人 = 群聊
- 同一对用户之间反复发起私聊会复用已有会话，不产生重复会话

**消息**
- 全量消息持久化到 SQLite
- 对方离线时消息进入离线队列，登录时自动补发
- 在线消息实时推送

## 目录结构

```
a11/
├── Cargo.toml            # 依赖与唯一二进制目标（server）
├── src/
│   ├── lib.rs            # 共享库入口（导出 model，保留 protocol 兼容别名）
│   ├── model/            # 领域内核（移植自 bridge/src，const OFFSET_MS 泛型）
│   │   ├── mod.rs        # 统一再导出
│   │   ├── primitives.rs # include! color.rs / signal.rs（Rgba8 / SignalStatus / Marked）
│   │   ├── id/           # IdKind + i64 位编码 Id<OFFSET> + TimeId 生成器
│   │   ├── time/         # DateTime / Duration / Period / TimeRange / Timezone
│   │   ├── principal/    # User / Group / Device / Relation / RelationSet + device.rs
│   │   ├── resource.rs   # ResourceId / Resource / ResourceKind（资源类型是数据）
│   │   ├── sync/         # Block[id,end) / Changes / RawChange（区间块增量同步）
│   │   ├── delta.rs      # 线上通讯包 ClientMsg / ServerMsg / UserView（含分页/块命令）
│   │   └── entities.rs   # Message + WireBlock/WireChange 线上视图 + id_string / parse_id 边界转换
│   └── server/           # 服务端（bin 入口 src/server/main.rs，按职责拆分为 11 个文件）
│       ├── main.rs       # ① 启动：参数、建库、绑端口、accept 循环
│       ├── state.rs      # ② 会话（cookie token → 用户）+ 全局状态 + 事件投递
│       ├── db.rs         # ③ 表结构 / 旧库迁移 / 创世种子 / 四类登录标识查找
│       ├── query.rs      # ④ 用户、会话快照 + 建会话
│       ├── api.rs        # ⑤ 命令分发（ClientMsg → 各业务模块）
│       ├── api_auth.rs   # ⑥ 注册 / 登录 / 登出
│       ├── api_chat.rs   # ⑦ 通讯录、会话、消息分页、增量块
│       ├── api_admin.rs  # ⑧ 身份证查阅、单人录入（严格校验 / 库内查重）
│       ├── http.rs       # ⑨ 手写 HTTP/1.1 编解码与路由（静态文件 + 3 个 API）
│       └── import.rs     # ⑩ Excel「花名册」解析 + 严格校验：→ 可导入 + 未导入双清单
├── frontend/             # 纯静态网页（由服务端直接托管）
│   ├── index.html        # 页面骨架（登录、会话、聊天、用户导入）
│   ├── css/              # theme / auth / app / import 分层样式
│   └── js/               # core（HTTP 桥接）/ auth / chat / app / import 分层脚本
├── db_backup/            # 旧 TEXT 库升级前的备份
└── tests/
    ├── e2e.py            # 主流程端到端测试（HTTP 版，11 项）
    ├── e2e_import.py     # Excel 导入流程端到端测试（独立实例，含严格校验与篡改复核）
    └── fixtures/roster.xlsx  # 花名册测试样本（标准 sharedStrings 格式）
```

## 编译与运行

前置条件：Rust（edition 2024，建议 1.85+）、Windows 10/11 与任意现代浏览器。

```bash
cd a11
cargo run                # default-run 为 server；默认监听 127.0.0.1:42024
# 或：cargo run --bin server -- 0.0.0.0:42024
```

浏览器打开 `http://127.0.0.1:42024` 即见登录页；
用 `PANGU` 和另一个注册用户（可在登录页旁注册）分别登录，即可体验私聊、群聊与离线补发。
同一浏览器的多个标签页共享会话；不同浏览器可同时登录不同账号。

## 端到端测试

服务端运行后，另开终端执行（覆盖注册/登录/权限/私聊复用/群聊/离线补发）：

```bash
python3 crates/a11-server/tests/e2e.py
```

单人录入另有独立临时库测试：`python3 crates/a11-server/tests/e2e_enroll.py`。

## 数据存储

第一步分库（2026-11-29）后，服务端工作目录生成**两个** SQLite 库：

- `a11_identity.db`（身份库，可用 `A11_DB` 环境变量覆盖路径）：
  `users` / `groups` / `relations` / `id_cards` / `terminals`
- `a11_resource.db`（资源库，自动在身份库同目录推导，**不设独立环境变量**）：
  `messages` / `offline_queue`

一个 SQLite 连接同时打开两库（`ATTACH ... AS res`），业务 SQL 未限定表名自动路由，无需改查询代码。
旧版单库 `a11_server.db` 会在首次启动时原样把 `messages` / `offline_queue` 搬入资源库并删除主库同名表（`id_cards` 暂留身份库，第二步再移出人事库）。

所有主键均为 **INTEGER i64**，由服务端 `BeijingTimeId` 单调生成器按 `IdKind` 位编码产生（高 14 位为类型，低 48 位为时间戳）。
线上 JSON 仍用十进制字符串承载 id，在收发边界通过 `id_string()` / `parse_id()` 转换，避免 JS `Number` 精度丢失。

| 库 | 表 | 用途 |
| --- | --- | --- |
| 身份 | `users` | 账号、argon2 密码哈希、真实姓名（`IdKind::User`） |
| 身份 | `groups` | 统一会话，含 2 人私聊与多人群聊（`IdKind::Group`） |
| 身份 | `relations` | 用户 ↔ 群成员关系：`id` = 用户，`parent` = 群 |
| 身份 | `id_cards` | 身份证压缩值，经专用接口查阅（第二步移交人事库） |
| 身份 | `terminals` | 终端台账（设备认定状态机） |
| 资源 | `messages` | 全量消息历史（`IdKind::Resource`） |
| 资源 | `offline_queue` | 离线用户的待投递消息 |

启动时若检测到旧版 TEXT 主键库，会自动重映射为 i64 并把旧库备份到 `db_backup/`。

## HTTP 接口与协议

服务端手写最小 HTTP 实现（无 Web 框架依赖）：

| 路由 | 说明 |
| --- | --- |
| `GET /`、`GET /css/*`、`GET /js/*` | 静态网页（frontend/ 目录） |
| `POST /api/cmd` | 命令：请求体即一条 `ClientMsg`；响应 `{ok, responses[]}` 或 `{ok:false, error}` |
| `GET /api/events` | 事件轮询：返回该会话积压的 `ServerMsg` 数组（前端 150ms 轮询） |

命令与事件的 JSON 形状沿用原协议：请求带 `cmd`，事件带 `evt`，定义于 `src/model/delta.rs`。
主要命令：`login` / `logout` / `resume` / `change_password` / `list_users` / `list_conversations` / `create_conversation` / `send_message` / `list_messages` / `pull_blocks` / `id_card_query` / `create_user`；
主要事件：`ready` / `ok` / `error` / `users` / `conversations` / `conversation_created` / `message` / `messages` / `blocks` / `offline_delivered`。

**历史分页**：`list_messages { conv_id, before, limit }` 按消息 id 倒序取一页，`before` 为空表示从最新开始；响应 `messages` 携带按 id 升序的 `messages` 与 `has_more`，前端「加载更早」按钮用首条 id 作下一页游标。

**增量块同步**：领域 `Block[id,end)` 已接入在线协议。`pull_blocks { since, limit }` 把当前用户可见会话中 `(since, +∞)` 的消息打包成一个连续变更块（消息即资源，`RawChange.payload` = 序列化的 Message JSON）。线上视图 `WireBlock`/`WireChange`（`src/model/entities.rs`）把 id 转为十进制字符串、payload 转 base64，避开 JS 精度与二进制问题；前端 `atob` 解码还原消息，用 `block.end` 推进游标。旧 `message` 实时推送通道保留，二者按 id 去重。

## 领域内核

`src/model/` 按旧 bridge 内核的设计原则重建，与线上协议层解耦：

- **自有基元排它**：`Id<OFFSET_MS>` 为 i64 位编码（14 位 kind + 48 位时间），负数表示删除；`DateTime<OFFSET_MS>` 以 2000-03-01 本地零点为基准；`Rgba8` / `SignalStatus` / `Marked<T>` 提供颜色与信号状态。
- **时区泛型**：`BeijingId` / `BeijingDateTime` / `BeijingTimeRange` 等别名走 `Timezone::BEIJING` 常量；`Duration` 为精确毫秒，`Period` 为粗略年月。
- **主体与关系**：`User` / `Group` / `Device(Terminal)`，`Relation` + `RelationSet` 支持多父 DAG（祖先、后代、到根路径、防环）。
- **资源数据化**：`ResourceKind` 是数据记录而非 Rust enum，`Resource` 的 payload 为 `Vec<u8>`。
- **区间块同步**：`Block[id,end)` + `Changes(RawChange)`，无显式 ChangeOp，操作由资源 id 符号与块起点比较推断。

内核内部沿用 `crate::id` / `crate::time` / `crate::principal` / `crate::sync` 引用，`lib.rs` 将其再导出为根级别名，因此移植代码零改动即可编译。

## 企业通讯录资源模型（设计约定，后续迭代依据）

Excel 导入的对象是**部门 + 用户**，二者共同构成**企业通讯录资源**——全局共享资源，**所有员工界面都会展示**，不是某个会话内的私有名单。

- **多级树，不是 2 级分组**：与 QQ 等「分组 → 好友」两级结构不同，部门可层层嵌套，不限层级。
- **层级用关系表实现**：不在 `Group` 里内嵌 `parent_id` 递归字段，统一走 `Relation` / `RelationSet`（多父 DAG）：
  - `id.kind() == Group` → `Hierarchy`，子组属于父组（部门树）
  - `id.kind() == User` → `Membership`，用户属于组
  - 内核已提供递归祖先 / 后代、防环、所有到根路径（`src/model/principal/relation_set.rs`）
- **展示层限定层数**：存储允许多级，但**渲染时限定最大层数（如 8 层）**，从展示侧消除无限递归的可能。
- **部门与群共用 `Group`**：二者属性相似，部门、群（及项目）统一用同一个 `Group` 结构体表达（`group.rs` 注释已写「组：部门 / 项目」），语义由所处 `Relation` 上下文区分，**不另建 `Department` 类型**。这与现有「统一会话模型」是同一条原则。

> **当前状态**：`src/import.rs` 现阶段只产出扁平用户清单，`dept` 仅是文本展示字段，尚未创建部门 `Group`、也未写入 `relations`。上述模型是后续实现通讯录树与全员界面时的依据。

## 已知限制

- PANGU 的完整生命周期（创世移交、托管期占位、应急期写本地库+人工确认覆盖、用户数<1 特殊公民引导导入）已在设计文档中定义，本阶段仅落地「创世种子存在 + 保留名」，其余待后续迭代。
- 实时性靠 150ms HTTP 轮询（同一会话事件由服务端积压、前端定时取走），局域网调试足够；后续可升级 WebSocket 长连接。
- 会话 token 只存内存，服务端重启后浏览器需重新登录；匿名会话无过期回收。
- 消息发送为纯文本；群聊创建、单人录入、身份证查阅入口全员可用。
- 权限全员一致（写权即改权）；EPC 平台的细粒度权限待资源库阶段迭代。
- 增量块目前只承载消息资源（删除标记 `RawChange::deleted` 已在领域层支持，在线协议暂未下发删除块）。
- PANGU 的初始密码写在源码中（存哈希），便于本地体验；无强制改密流程，登录后请从工具列「改密」主动修改。

## 技术决策记录：HTTP 层是否引入 Axum（2026-11-26）

**结论：现阶段不引入 Axum**，继续保留手写的最小 HTTP/1.1 实现。这是量化比较后的决定，而非「不知道 Axum 好」：

| 维度 | 手写 HTTP（当前） | Axum 0.8.9 + tower-http 0.7.1 |
| --- | --- | --- |
| HTTP 层规模 | `src/server/http.rs` 275 行 / 3 个路由 | 约 150 行 handler |
| 依赖 | 79 个包 | 最小工程 61 包，重叠 26 → **净增 35 包**（hyper / tower / matchit / tracing / futures-\*） |
| 首次全量编译 | 已偏慢（calamine + rusqlite bundled） | 明显变长；日常增量影响有限 |
| keep-alive | `Connection: close`，150ms 轮询每客户端约 6.7 次新连接/秒 | hyper 默认支持 |
| CORS | 需自加 OPTIONS 预检 + 响应头（约 30 行） | `CorsLayer` 几行 |
| WebSocket | 手写 Upgrade + 帧解析不划算 | `WebSocketUpgrade` 内置 |
| 中间件 / 限流 / 压缩 / TLS / tracing | 全部自己写 | 生态现成 |
| 上游稳定性 | 无依赖，永不 break | 0.x，0.7→0.8 已有破坏性变更 |

**为什么不现在迁**

1. 当前瓶颈在**业务层**不在传输层：部门树通讯录、Group 统一、8 层展示上限、CORS、WebSocket 都还没做，换框架不会多出任何功能。
2. 本项目是「改 `src/server/*.rs` → 重编译 → 跑 e2e」的高频循环，再加 35 个 crate 会放大首次编译成本。
3. 手写层的近期短板可**零新增依赖**补齐：keep-alive 约 20 行、CORS 约 30 行。

**切换触发条件（满足任一即迁）**：① 上 WebSocket 替代 150ms 轮询；② 需要正式跨域 / 多实例；③ 接口超过 10 个，或进入生产、多人协作。

**迁移成本可控**：`handle_msg`（约 450 行业务逻辑）与传输层解耦，协议在 `src/model/delta.rs`，e2e 是 HTTP 黑盒（`urllib` + CookieJar）。届时只需重写 295 行 HTTP 层，领域内核与业务逻辑零改动；只要保持路由 / JSON / Cookie 形状不变，19 项 e2e 可原样复用。这也符合「HTTP API 是唯一通讯内核」的架构约束。

**迁移时必须一并处理**：`AppState.db` 是 `Arc<Mutex<rusqlite::Connection>>`，在 async handler 中同步查询会阻塞 tokio worker；Axum 不会自动解决，需配 `spawn_blocking` 或连接池。
