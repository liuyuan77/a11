# a11（合一）— EPC集成平台（Rust）

集登录认证、企业通讯录、资源 / 流程、消息同步于一体的 Win10/11 EPC 协同平台。
服务端 Rust + Tokio + Axum + SQLite + HTTPS；前端纯静态 HTML/CSS/JS（无需 npm 构建）；桌面端 nvwa（Tauri 2 / WebView2）复用同一套前端与协议。

> **说明与代码隔离**：本 README 只做代码库的简单叙述（目录、编译、运行、测试）。
> 设计规则、架构定调、库结构、协议与演进记录统一在知识库文档树维护：
> `E:/知识库/01-项目/A11-EPC平台/文档/`，入口是《资源.md》（唯一根）→ 各《代码库编程规范.md》（面）→ 库结构文档（叶）。
> **权威口径以知识库为准，本文不复制设计说明。**

## 代码库清单（workspace 九个 crate）

| 目录 | 职责 |
|---|---|
| `crates/pangu` | 盘古：开天建库 / 花名册导入 / 移交，唯一建库入口 |
| `crates/nvwa` | A11 桌面客户端（对外名「A11 桌面」/ `a11.exe`，Tauri 2 + WebView2 + 托盘 + 离线副本；内部 crate 名沿用 nvwa） |
| `crates/collector` | 终端信息采集工具（egui GUI + CLI，原 `asset` / `pc_ledger`） |
| `crates/a11-server` | 服务端程序（业务口 42024 / 管理口 42025） |
| `crates/a11-core` | 领域模型、schema 真源、花名册解析、移交逻辑 |
| `crates/a11-terminal` | 设备采集共享库（指纹取值 / 锚点规范化 / hello 报文） |
| `crates/a11-plugin` | 插件契约库（插件号 = `resource_types.id`） |
| `crates/it_owner` | IT 资源拥有人插件（bin + GUI） |
| `crates/a11-semantic` | 语义检索底座（fastembed + ONNX，独立不挂 core） |

`frontend/` 为纯静态前端，由服务端托管、桌面壳直接复用；`deploy-secure/` 为 Caddy 安全部署样例。

## 编译与快速运行

前置：Rust（edition 2024，建议 1.85+）、Windows 10/11；A11 桌面客户端（`crates/nvwa`，产物 `a11.exe`）另需 WebView2 与 MSVC 工具链。

```bash
cargo build --release

# 第一步：盘古开天建库（GUI 选花名册预览后开天，或 CLI）
pangu.exe --init-slim a11_center.db      # 瘦身版（生产用这个）

# 第二步：启动服务端（只打开既有库，库不存在报错退出）
set A11_TLS=1
server.exe 0.0.0.0:42024                 # 进程内 HTTPS
```

浏览器打开 `https://127.0.0.1:42024`（自签证书首次访问：高级 → 继续前往），用 **PANGU（工号 11）** 登录。
正式运行目录 `D:\Program Files\a11`；源码改完后跑 `powershell -ExecutionPolicy Bypass -File scripts\sync-release.ps1` 同步发版。

## 配置与接口速查（真源在源码，不在此复制）

- 全部环境变量与优先级：`crates/a11-server/src/server/config.rs`
- HTTP 路由与中间件：`crates/a11-server/src/server/http.rs`
- 管理口：`crates/a11-server/src/server/manage.rs`（42025，须 PANGU 登录）
- 协议 `ClientMsg` / `ServerMsg`：`crates/a11-core/src/model/messages.rs`
- 数据库 schema 真源：`crates/a11-core/src/schema.rs`

## 测试

```bash
# 服务端启动后另开终端；脚本自建临时库，不污染生产数据
python3 crates/a11-server/tests/e2e.py
```

其余黑盒脚本见 `crates/a11-server/tests/`；各 crate 单测用 `cargo test --workspace --release`。

## 设计说明

一律见知识库文档树 `E:/知识库/01-项目/A11-EPC平台/文档/`，从《资源.md》进入。
