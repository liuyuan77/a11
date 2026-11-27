//! 运行期状态：浏览器会话、在线索引、事件投递。
//!
//! 会话即 `Group`（`IdKind::Group`），成员关系即 `Relation { id, parent }`：
//! `relations.id` 是用户，`relations.parent` 是组。2 人组为私聊，≥3 人为群聊。
//! 私聊在同一对用户间复用，不会重复创建。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use rand::rngs::OsRng;
use rand::RngCore;
use rusqlite::Connection;

use a11::model::{BeijingTimeId, IdKind, ServerMsg};

use crate::query::users_snapshot;
use crate::util::to_wire;

/// 一个浏览器会话。uid 为 None 表示尚未登录（匿名）。
#[derive(Default)]
pub(crate) struct Session {
    uid: Mutex<Option<String>>,
    /// 未被轮询走的服务端事件
    events: Mutex<Vec<ServerMsg>>,
}

impl Session {
    pub(crate) fn push(&self, msg: ServerMsg) {
        self.events.lock().unwrap().push(msg);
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
}

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) db: Arc<Mutex<Connection>>,
    /// token → 会话
    pub(crate) sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
    /// 线上 id 字符串 → token（在线用户索引）
    pub(crate) online: Arc<Mutex<HashMap<String, String>>>,
    /// 全局时间 id 生成器（单调，读时钟）
    pub(crate) ids: Arc<Mutex<BeijingTimeId>>,
}

impl AppState {
    /// 组装全局状态：数据库连接 + 空会话表 + 时间 id 生成器。
    pub(crate) fn new(conn: Connection, ids: BeijingTimeId) -> Self {
        AppState {
            db: Arc::new(Mutex::new(conn)),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            online: Arc::new(Mutex::new(HashMap::new())),
            ids: Arc::new(Mutex::new(ids)),
        }
    }

    /// 生成下一个领域 id，返回线上字符串形式。
    pub(crate) fn new_id(&self, kind: IdKind) -> String {
        let mut generator = self.ids.lock().unwrap();
        let id = generator.next_id(kind);
        to_wire(id.as_i64())
    }

    /// 批量生成 id：首个读时钟 `next_id`，其余 `add1_id`。
    ///
    /// 花名册导入集中发生在 1 毫秒附近，逐条读时钟没有必要；
    /// 一次加锁 + 首个校时 + 后续纯递增即可，且保证严格单调。
    pub(crate) fn new_ids(&self, kind: IdKind, n: usize) -> Vec<String> {
        let mut generator = self.ids.lock().unwrap();
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let id = if i == 0 {
                generator.next_id(kind)
            } else {
                generator.add1_id(kind)
            };
            out.push(to_wire(id.as_i64()));
        }
        out
    }

    /// 生成 64 位十六进制随机 token。
    fn new_token() -> String {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// 取 cookie 中的 token；无有效会话则新建匿名会话。
    /// 返回 (token, 会话, 是否为新建会话)。
    pub(crate) fn session_for(&self, token: Option<&str>) -> (String, Arc<Session>, bool) {
        if let Some(t) = token {
            let sessions = self.sessions.lock().unwrap();
            if let Some(s) = sessions.get(t) {
                return (t.to_string(), s.clone(), false);
            }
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

    /// 解除 token 会话与用户的绑定。
    pub(crate) fn unbind_session(&self, token: &str, session: &Arc<Session>) {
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
            eprintln!("[警告] 生成用户列表失败: {e}");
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
