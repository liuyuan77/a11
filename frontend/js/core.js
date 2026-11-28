/* ============================================================
   a11 核心层 — 全局状态、HTTP 桥接、通用工具
   所有业务模块（会话 / 流程 / 计划 / 文档）都依赖本文件，
   请先于其他 js 加载。
   ============================================================ */

/* ---------- 服务器地址（登录页可折叠的高级设置） ----------
   留空 = 与登录页同源（浏览器直连的默认方式）；
   填写完整地址（如 http://127.0.0.1:42024）= 所有 API 请求改走该实例。
   值持久化在 localStorage，刷新后仍有效；未来 Tauri 壳可复用同一入口。
   重要：服务端目前未实装 CORS，跨源地址带 credentials 的请求会被浏览器拦截，
   因此 getApiBase() 会忽略一切与本页面不同源的历史值，强制回到同源直连。
   待服务端支持 CORS 后，去掉同源校验即可恢复跨实例能力。 */
const SERVER_KEY = 'a11_server_base';

function getApiBase() {
  const b = (localStorage.getItem(SERVER_KEY) || '').trim().replace(/\/+$/, '');
  if (!b) return '';
  try {
    const u = new URL(b, location.href);
    // 一律规范化为 origin：既挡掉跨源地址，也避免「127.0.0.1:42024」这类
    // 无 scheme / 带路径的值被当成相对路径而拼出 404 地址。
    return u.origin === location.origin ? u.origin : '';
  } catch (e) {
    return '';
  }
}

function setApiBase(v) {
  const b = (v || '').trim().replace(/\/+$/, '');
  if (b) localStorage.setItem(SERVER_KEY, b);
  else localStorage.removeItem(SERVER_KEY);
  return b;
}

/** 生成 API 地址：base 为空时返回同源相对路径 */
function apiUrl(path) {
  return getApiBase() + path;
}

/** 当前实际连接目标，用于错误提示 */
function apiTarget() {
  return getApiBase() || location.origin;
}

/**
 * 统一的 API 请求：把网络层失败翻译成可读的中文提示。
 * 之前 fetch 失败会抛出 "TypeError: Failed to fetch"，用户只看到「找不到服务器」
 * 却不知道是「服务器设置」里保存的地址失效了；这里直接点明目标与修复方式。
 */
async function apiFetch(path, opts = {}) {
  let r;
  try {
    r = await fetch(apiUrl(path), opts);
  } catch (e) {
    throw `无法连接服务器（${apiTarget()}）。请展开下方「服务器设置」检查地址，留空即直连当前服务器。`;
  }
  if (!r.ok) throw `服务器返回 HTTP ${r.status}（${apiTarget()}）`;
  return r;
}

/**
 * 探测指定 base 是否可连：必须用与真实业务请求相同的方式（带 credentials 的
 * 普通 fetch）。早期用 no-cors 探测，跨源时 no-cors 请求能成功但带 Cookie 的
 * 真实请求会被 CORS 拦截，导致误判「可达」而不回退，登录仍报无法连接服务器。
 */
async function probeServer(base) {
  const ctl = new AbortController();
  const timer = setTimeout(() => ctl.abort(), 1500);
  try {
    const r = await fetch(base + '/api/events', {
      credentials: 'include', signal: ctl.signal
    });
    return r.ok;
  } catch (e) {
    return false;
  } finally {
    clearTimeout(timer);
  }
}

/**
 * 调用服务端命令：POST /api/cmd，请求体即一条 ClientMsg。
 * 前端沿用 camelCase 参数名（userId / convId / memberIds），
 * 这里统一转为协议要求的 snake_case（user_id / conv_id / member_ids）。
 * 成功返回最后一条响应（可能为 null）；失败抛出错误消息字符串。
 */
async function invoke(cmd, args = {}) {
  const body = { cmd };
  for (const [k, v] of Object.entries(args)) {
    body[k.replace(/[A-Z]/g, c => '_' + c.toLowerCase())] = v;
  }
  const r = await apiFetch('/api/cmd', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    credentials: 'include',
    body: JSON.stringify(body)
  });
  const data = await r.json();
  if (!data.ok) throw data.error || '请求失败';
  // 命令响应里的事件（ready / messages / blocks / ok 等）不进入 /api/events
  // 轮询队列，必须在这里统一分发给 handleEvent，否则登录态、历史消息、
  // 增量块都到不了界面。广播类事件（新消息 / 会话创建）由服务端 send_to
  // 单独投递到轮询队列，不在 responses 里，因此不会重复处理。
  const list = Array.isArray(data.responses) ? data.responses : [];
  for (const e of list) {
    if (typeof handleEvent === 'function') handleEvent(e);
  }
  return list.length ? list[list.length - 1] : null;
}

/** 语义别名：invoke() 现已统一分发响应事件，登录沿用这个入口即可。 */
async function invokeEvents(cmd, args = {}) {
  return invoke(cmd, args);
}

/** 轮询服务端事件：GET /api/events，返回 ServerMsg 数组 */
async function takeEvents() {
  const r = await apiFetch('/api/events', { credentials: 'include' });
  const data = await r.json();
  return data.ok ? data.events : [];
}

/** 全局状态：后续模块的状态可挂在这里，或各自维护 */
const S = {
  me: null,
  users: [],
  convs: [],
  msgs: {},
  // 每个会话的历史分页状态：{ cursor, hasMore, loaded }
  history: {},
  // 增量块同步游标（domain Block.end 的十进制字符串）
  blockCursor: '',
  active: null,
  tool: 'chat',
  unread: {},
  // 来自 Ready 的登录引导状态：mustChangePwd 未清前不得进入主界面
  needsEnroll: false,
  mustChangePwd: false
};

/** base64(payload) -> Message 对象（payload 为 UTF-8 JSON 字节） */
function decodePayload(b64) {
  const bin = atob(b64);
  const bytes = Uint8Array.from(bin, c => c.charCodeAt(0));
  return JSON.parse(new TextDecoder().decode(bytes));
}

const $ = id => document.getElementById(id);

/** HTML 转义，渲染用户内容时必须使用 */
const esc = s => String(s ?? '').replace(/[&<>"]/g, c => ({
  '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;'
}[c]));

const userById = id => S.users.find(u => u.id === id);

/** 企业通讯录展示名：优先真实姓名，旧数据 / 注册用户回退登录名。
    username 是手机号等登录名，不应直接显示在界面上。 */
const displayName = u => (u && (u.name || u.username)) || '?';

const convName = c => {
  if (c.name) return c.name;
  const other = c.members.find(m => m !== S.me?.id);
  const u = userById(other);
  return u ? displayName(u) : '会话';
};

const initial = n => (n || '?').trim().charAt(0).toUpperCase();

/** 轻提示：kind 可为 'ok' / 'err' / 空 */
function toast(msg, kind = '') {
  const el = document.createElement('div');
  el.className = 'toast-item ' + kind;
  el.textContent = msg;
  $('toast').appendChild(el);
  setTimeout(() => el.remove(), 2600);
}
