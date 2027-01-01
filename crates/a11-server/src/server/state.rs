//! 运行期状态：浏览器会话、在线索引、事件投递。
//!
//! 群=部门、好友=员工（2026-12-18 定调）：会话即 `departments` 一行，
//! 成员走 `department_members(dept_id, user_id)`，好友池就是 `users`。
//! 不设独立组表；2 人部门为私聊（同对用户复用），≥3 人为群聊。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{anyhow, Result};
use rand::rngs::OsRng;
use rand::RngCore;
use rusqlite::Connection;

use a11::clock::{ClockBaseline, ClockHealth};
use a11::model::{Id, SystemTimeId, IdKind, ServerMsg};

use crate::audit::AuditLog;
use crate::config::SecurityConfig;
use crate::query::users_snapshot;
use crate::util::to_wire;

/// 登录设备与本机的关系（用户 2026-12-07 定调）。
///
/// - `Owner`：设备拥有人，完整权限（唯一的写权）；
/// - `Granted`：经拥有人授权使用本机，**只读**（写权不随授权转移）；
/// - `Pending`：设备尚未经 IT 确认，只能登录 + 提交设备确认，其余只读。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DeviceRole {
    Owner,
    Granted,
    Pending,
}

impl DeviceRole {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            DeviceRole::Owner => "owner",
            DeviceRole::Granted => "granted",
            DeviceRole::Pending => "pending",
        }
    }
}

/// 一次登录绑定的设备上下文。
#[derive(Clone, Debug)]
pub(crate) struct DeviceCtx {
    /// 机器 MachineGuid（设备线稳定身份，I128 位模式）
    pub guid: a11::I128,
    /// 台账终端 id；未确认时为暂存表预分配的 id
    pub terminal_id: i64,
    /// 设备归属（拥有人 raw id）；未确认时为提交人自荐值，可能为 0
    pub owner: i64,
    pub role: DeviceRole,
}

/// 一个浏览器会话。uid 为 None 表示尚未登录（匿名）。
pub(crate) struct Session {
    uid: Mutex<Option<String>>,
    /// 本次登录绑定的设备；1 号匿名通道（asset）没有设备
    device: Mutex<Option<DeviceCtx>>,
    /// 未被轮询走的A11服务事件
    events: Mutex<Vec<ServerMsg>>,
    /// 最近一次活跃时间（用于空闲过期清理）
    last_active: Mutex<Instant>,
}

impl Default for Session {
    fn default() -> Self {
        Session {
            uid: Mutex::new(None),
            device: Mutex::new(None),
            events: Mutex::new(Vec::new()),
            last_active: Mutex::new(Instant::now()),
        }
    }
}

impl Session {
    pub(crate) fn push(&self, msg: ServerMsg) {
        self.events.lock().unwrap().push(msg);
    }
    /// 刷新活跃时间；会话被访问时调用。
    pub(crate) fn touch(&self) {
        *self.last_active.lock().unwrap() = Instant::now();
    }
    /// 空闲时长。
    pub(crate) fn idle_duration(&self) -> std::time::Duration {
        self.last_active.lock().unwrap().elapsed()
    }
    pub(crate) fn drain(&self) -> Vec<ServerMsg> {
        std::mem::take(&mut self.events.lock().unwrap())
    }
    /// 当前登录用户（线上 id）；未登录返回错误。
    pub(crate) fn current_uid(&self) -> Result<String> {
        self.uid
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| anyhow!("尚未登录"))
    }
    pub(crate) fn is_logged_in(&self) -> bool {
        self.uid.lock().unwrap().is_some()
    }
    /// 绑定本次登录的设备上下文（登录成功时调用）。
    pub(crate) fn bind_device(&self, ctx: DeviceCtx) {
        *self.device.lock().unwrap() = Some(ctx);
    }
    /// 清空设备上下文（重新登录 / 登出；防止沿用上一次会话的设备身份）。
    pub(crate) fn clear_device(&self) {
        *self.device.lock().unwrap() = None;
    }
    /// 当前设备上下文（未登录 / 1 号匿名通道为 None）。
    pub(crate) fn current_device(&self) -> Option<DeviceCtx> {
        self.device.lock().unwrap().clone()
    }
    /// 写命令的统一闸门：只读会话一律拒绝。
    ///
    /// 说明：无设备上下文（1 号 collector 匿名通道）不在此拦——它本来只能走
    /// `submit_flow`，资源写仍由 `check_write_auth`（要求设备归属）兜住。
    pub(crate) fn require_writable(&self) -> Result<()> {
        // 权限分工（用户 2026-12-07 定调）：**服务器只判设备，人由客户端判**。
        // 未确认（pending）设备还没入台账，属于设备边界，服务器必须拦；
        // 被授权使用（granted）是「人的权限」问题——客户端按登录用户权限在
        // 推送前自检，服务器不再替人拦成只读。
        if let Some(d) = self.device.lock().unwrap().as_ref() {
            if d.role == DeviceRole::Pending {
                return Err(anyhow!(
                    "这台设备尚未经 IT 确认入库，只能提交设备确认与查看，不能修改业务数据"
                ));
            }
        }
        Ok(())
    }
}

/// 登录失败计数：记录连续失败次数与首次失败时间。
#[derive(Clone, Copy)]
struct LoginFail {
    count: usize,
    first_at: Instant,
}

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) db: Arc<Mutex<Connection>>,
    /// token → 会话
    pub(crate) sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
    /// 线上 id 字符串 → token（在线用户索引）
    pub(crate) online: Arc<Mutex<HashMap<String, String>>>,
    /// 同工号第二台登录的待协商队列：uid → 协商单（20 秒倒计时，服务端裁定）。
    pub(crate) pending_logins: Arc<Mutex<HashMap<String, crate::api_session::PendingLogin>>>,
    /// 全局时间 id 生成器（单调，读时钟）
    pub(crate) ids: Arc<Mutex<SystemTimeId>>,
    /// 安全配置（环境变量）
    pub(crate) config: SecurityConfig,
    /// 登录失败计数：key = "ip|工号"（另有 num: / ip: 全局键）
    login_fails: Arc<Mutex<HashMap<String, LoginFail>>>,
    /// 服务器自身的 principal id（`Server:id`，懒加载并缓存）。
    ///
    /// 服务器在流程里可能同时是上行终点、会话资源 owner、撤回执行者；
    /// 它没有设备，判权时跳过设备比对这一环（写的是自己的库）。
    pub(crate) server_id: Arc<Mutex<Option<i64>>>,
    /// 聊天侧表结构就绪标记（messages.state 列 + msg_cursors 表只建一次）。
    pub(crate) chat_ready: Arc<Mutex<bool>>,
    /// 三类 scope 资源本体已播种标记（只建不覆盖，成功后本进程不再进库）。
    ///
    /// `is_reader` 每读一条增量都会走这条路径；不加标记就是「每次读都重查三遍
    /// 资源表 + 类型表」的纯白工。标记只表达「本进程已播种过」，**不缓存 owner**
    /// ——owner 每次仍从 `resources.owner_id` 现读，移交后立即生效。
    pub(crate) scope_ready: Arc<Mutex<bool>>,
    /// 审计日志（打开失败时为 None，不影响主流程）
    audit: Option<AuditLog>,
    /// 开天固化的校时基准（`server_info::clock_baseline`），全服务取时真源。
    clock: Arc<Mutex<ClockBaseline>>,
    /// 最近一次健康时的校准 Unix 毫秒，用于检测回拨 / 前跳。
    last_clock_ok: Arc<Mutex<i64>>,
    /// 时钟异常标记：异常期间只做单调 +1 发号、拒绝触发定时任务。
    clock_healthy: Arc<AtomicBool>,
}

impl AppState {
    /// 组装全局状态：数据库连接 + 空会话表 + 时间 id 生成器 + 安全配置 + 审计。
    pub(crate) fn new(
        conn: Connection,
        ids: SystemTimeId,
        config: SecurityConfig,
        audit: Option<AuditLog>,
    ) -> Self {
        let clock = ClockBaseline::load(&conn)
            .ok()
            .flatten()
            .unwrap_or_else(ClockBaseline::local_only);
        let last_ok = clock.unix_now_ms();
        AppState {
            db: Arc::new(Mutex::new(conn)),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            online: Arc::new(Mutex::new(HashMap::new())),
            pending_logins: Arc::new(Mutex::new(HashMap::new())),
            ids: Arc::new(Mutex::new(ids)),
            config,
            login_fails: Arc::new(Mutex::new(HashMap::new())),
            server_id: Arc::new(Mutex::new(None)),
            chat_ready: Arc::new(Mutex::new(false)),
            scope_ready: Arc::new(Mutex::new(false)),
            audit,
            last_clock_ok: Arc::new(Mutex::new(last_ok)),
            clock_healthy: Arc::new(AtomicBool::new(true)),
            clock: Arc::new(Mutex::new(clock)),
        }
    }

    /// 服务器权威内部时间（北京毫秒，开天校准基准 + 本机时钟）。
    pub(crate) fn now_ms(&self) -> i64 {
        self.clock.lock().unwrap().now_internal_ms()
    }

    pub(crate) fn clock_baseline(&self) -> ClockBaseline {
        self.clock.lock().unwrap().clone()
    }

    pub(crate) fn clock_healthy(&self) -> bool {
        self.clock_healthy.load(Ordering::Relaxed)
    }

    /// 借每次请求检测时钟回拨 / 前跳；异常只记一次审计，恢复正常同样记一次。
    pub(crate) fn check_clock(&self) {
        let baseline = self.clock.lock().unwrap().clone();
        let mut last = self.last_clock_ok.lock().unwrap();
        let now = baseline.unix_now_ms();
        match baseline.health(*last, a11::clock::CLOCK_DRIFT_ALERT_MS) {
            ClockHealth::Ok => {
                *last = now;
                if !self.clock_healthy.load(Ordering::Relaxed) {
                    self.clock_healthy.store(true, Ordering::Relaxed);
                    self.audit("clock_recovered", "server", "服务器时钟已恢复正常");
                }
            }
            ClockHealth::Backward(ms) => {
                if self.clock_healthy.swap(false, Ordering::Relaxed) {
                    self.audit(
                        "clock_backward",
                        "server",
                        &format!("服务器时钟回拨 {ms}ms，已暂停时间签发与定时任务，请校时"),
                    );
                }
            }
            ClockHealth::ForwardJump(ms) => {
                if self.clock_healthy.swap(false, Ordering::Relaxed) {
                    self.audit(
                        "clock_forward_jump",
                        "server",
                        &format!("服务器时钟前跳 {ms}ms，请重新校时或重开天"),
                    );
                }
            }
        }
    }

    /// 追加一条审计记录（无审计日志时静默跳过）。
    pub(crate) fn audit(&self, event: &str, subject: &str, detail: &str) {
        if let Some(a) = &self.audit {
            a.record(event, subject, detail);
        }
    }

    /// 生成下一个领域 id，返回线上字符串形式。
    pub(crate) fn new_id(&self, kind: IdKind) -> String {
        let mut generator = self.ids.lock().unwrap();
        let id = if self.clock_healthy() {
            // 用开天校准时钟推进发号器；不读未校准的本机时钟。
            let calibrated = self.now_ms();
            if calibrated > generator.as_i64() {
                *generator = SystemTimeId::from_id(Id::from_raw(calibrated));
            }
            generator.add1_id(kind)
        } else {
            // 时钟异常：只做单调 +1 发号，不签发依赖时钟的时间戳。
            generator.add1_id(kind)
        };
        to_wire(id.as_i64())
    }

    /// 生成 64 位十六进制随机 token。
    fn new_token() -> String {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// 取 cookie 中的 token；无有效会话则新建匿名会话。
    /// 命中会话时刷新活跃时间，并顺手清理空闲过期的会话。
    /// 返回 (token, 会话, 是否为新建会话)。
    pub(crate) fn session_for(&self, token: Option<&str>) -> (String, Arc<Session>, bool) {
        // 借每次请求守护校时基准（检测回拨 / 前跳）；
        // 同时推进待协商登录的 20 秒倒计时（无协商单时仅一次空 map 判断）。
        self.check_clock();
        crate::api_session::tick(self);
        if let Some(t) = token {
            let sessions = self.sessions.lock().unwrap();
            if let Some(s) = sessions.get(t) {
                s.touch();
                return (t.to_string(), s.clone(), false);
            }
        }
        // 惰性清理：仅在新会话创建时扫描，避免每次请求都加锁遍历。
        let ttl = self.config.session_ttl;
        let expired_uids: Vec<String> = {
            let mut sessions = self.sessions.lock().unwrap();
            let mut expired = Vec::new();
            sessions.retain(|_, s| {
                if s.idle_duration() < ttl {
                    true
                } else {
                    // 会话空闲过期：记录其登录用户，稍后从在线索引摘除
                    if let Some(uid) = s.uid.lock().unwrap().take() {
                        expired.push(uid);
                    }
                    false
                }
            });
            expired
        };
        if !expired_uids.is_empty() {
            {
                let sessions = self.sessions.lock().unwrap();
                let mut online = self.online.lock().unwrap();
                // 仅摘除在线索引仍指向已过期会话的 uid：
                // 若用户已在别处重新登录（token 是新会话），保留其在线状态
                online.retain(|uid, tok| !expired_uids.contains(uid) || sessions.contains_key(tok));
            }
            // 广播最新用户列表，让其他人看到他下线
            broadcast_users(self);
        }
        let token = Self::new_token();
        let session = Arc::new(Session::default());
        self.sessions
            .lock()
            .unwrap()
            .insert(token.clone(), session.clone());
        (token, session, true)
    }

    /// 把 uid 绑定到 token 会话；若该用户已在别处登录，旧会话失效。
    pub(crate) fn bind_session(&self, token: &str, session: &Arc<Session>, uid: String) {
        {
            let mut online = self.online.lock().unwrap();
            if let Some(old_token) = online.get(&uid).cloned() {
                if old_token != token {
                    self.sessions.lock().unwrap().remove(&old_token);
                }
            }
            online.insert(uid.clone(), token.to_string());
        }
        *session.uid.lock().unwrap() = Some(uid);
    }

    /// 登录限流检查：连续失败达到阈值后锁定一段时间。
    /// 返回 Ok 表示允许尝试，Err 携带中文提示。
    /// 阈值由调用方给定（号码直登双层限流：0 号从严 3 次、普通号 5 次、
    /// IP 层全局阈值防扫号，见 `api_auth::login`）。
    pub(crate) fn check_login_allowed_max(&self, key: &str, max: usize) -> Result<()> {
        let fails = self.login_fails.lock().unwrap();
        if let Some(rec) = fails.get(key) {
            if rec.count >= max {
                let remain = self.config.login_lock.saturating_sub(rec.first_at.elapsed());
                if !remain.is_zero() {
                    return Err(anyhow!(
                        "登录失败次数过多，请 {} 秒后再试",
                        remain.as_secs() + 1
                    ));
                }
            }
        }
        Ok(())
    }

    /// 记录一次登录失败；超过窗口期自动重新计数。
    pub(crate) fn note_login_failure(&self, key: &str) {
        let mut fails = self.login_fails.lock().unwrap();
        let now = Instant::now();
        let rec = fails
            .entry(key.to_string())
            .or_insert(LoginFail { count: 0, first_at: now });
        // 距首次失败超过锁定时长则重置窗口
        if now.duration_since(rec.first_at) >= self.config.login_lock {
            *rec = LoginFail { count: 0, first_at: now };
        }
        rec.count += 1;
    }

    /// 登录成功后清除该 key 的失败计数。
    pub(crate) fn clear_login_failure(&self, key: &str) {
        self.login_fails.lock().unwrap().remove(key);
    }

    /// 解除 token 会话与用户的绑定。
    pub(crate) fn unbind_session(&self, token: &str, session: &Arc<Session>) {
        session.device.lock().unwrap().take();
        if let Some(uid) = session.uid.lock().unwrap().take() {
            let mut online = self.online.lock().unwrap();
            if online.get(&uid).map(String::as_str) == Some(token) {
                online.remove(&uid);
            }
        }
    }
}

/// 把事件投递给某个在线用户的事件队列。
pub(crate) fn send_to(state: &AppState, uid: &str, msg: ServerMsg) {
    let token = {
        let online = state.online.lock().unwrap();
        online.get(uid).cloned()
    };
    if let Some(token) = token {
        let session = {
            let sessions = state.sessions.lock().unwrap();
            sessions.get(&token).cloned()
        };
        if let Some(s) = session {
            s.push(msg);
        }
    }
}

/// 向所有已登录会话广播最新用户列表（通讯录变化、上线状态变化）。
pub(crate) fn broadcast_users(state: &AppState) {
    let users = match users_snapshot(state) {
        Ok(u) => u,
        Err(e) => {
            crate::bootlog::log_line(&format!("[警告] 生成用户列表失败: {e}"));
            return;
        }
    };
    let sessions = state.sessions.lock().unwrap();
    for s in sessions.values() {
        if s.is_logged_in() {
            s.push(ServerMsg::Users {
                users: users.clone(),
            });
        }
    }
}
