/* ============================================================
   a11 核心层 — 全局状态、HTTP 桥接、通用工具
   所有业务模块（会话 / 流程 / 计划 / 文档）都依赖本文件，
   请先于其他 js 加载。
   ============================================================ */

/* ---------- A11 客户端内部页面：代码端通讯通道 ----------
   桌面端登录通道 3 改 2：不再有外链网页壳，启动即加载本地打包的页面并注入
   window.__A11_INTERNAL__=true。此时 invoke / takeEvents 不再走浏览器 fetch
   （本地页面 origin 与服务器不同、拿不到 HttpOnly 会话 cookie），而是经
   Tauri command → Rust 桥 → 服务器，cookie 由 Rust cookie jar 维护，
   登录设备身份也只由后端决定。纯浏览器网页版该标记为 false，走 fetch。 */
const INTERNAL = typeof window !== 'undefined' && window.__A11_INTERNAL__ === true;

/* ---------- A11 离线版：隐藏背景舞台的「配套工具」下载区 ----------
   外链网页版里这两个 chip 是浏览器用户获取客户端/采集器的有效入口，保留；
   但 A11 离线版（内部页）用户已经在客户端内，「下载 A11桌面 / 终端信息采集」
   是摆设（点开只是本地副本下载），因此在内部页直接移除整块。 */
if (INTERNAL && typeof document !== 'undefined') {
  const stageTools = document.querySelector('.stage-tools');
  if (stageTools) stageTools.remove();
}

/* ---------- 系统时区（前端唯一来源）----------
   与 Rust 侧 `a11::system::SYSTEM_TZ_OFFSET_MS` 一个口径：北京时间 UTC+8。
   规则：**凡是对本机时间做格式化（toLocale*），必须显式带 timeZone**。
   不传 timeZone 就按浏览器所在时区显示——同一份数据换台机器就变成另一个时间，
   这是最难排查的错。A11服务下发的时间本身已是按系统时区格式化好的字符串，
   前端直接显示即可，不要再用 Date 二次换算。 */
const SYSTEM_TZ = 'Asia/Shanghai';
const SYSTEM_TZ_LABEL = '北京时间（UTC+8）';

/* ---------- 服务器地址（登录页可折叠的高级设置） ----------
   留空 = 与登录页同源（浏览器直连的默认方式）；
   填写完整地址（如 http://127.0.0.1:42024）= 所有 API 请求改走该实例。
   值持久化在 localStorage，刷新后仍有效；未来 Tauri 壳可复用同一入口。
   重要：A11服务目前未实装 CORS，跨源地址带 credentials 的请求会被浏览器拦截，
   因此 getApiBase() 会忽略一切与本页面不同源的历史值，强制回到同源直连。
   待A11服务支持 CORS 后，去掉同源校验即可恢复跨实例能力。 */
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
 * 却不知道是「设置」里保存的地址失效了；这里直接点明目标与修复方式。
 */
async function apiFetch(path, opts = {}) {
  let r;
  try {
    r = await fetch(apiUrl(path), opts);
  } catch (e) {
    throw `无法连接服务器（${apiTarget()}）。请展开下方「设置」检查地址，留空即直连当前服务器。`;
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
  if (INTERNAL) return true; // 内部页面连通性由 Rust 桥保证，无需浏览器探测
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
 * 调用A11服务命令：POST /api/cmd，请求体即一条 ClientMsg。
 * 前端沿用 camelCase 参数名（userId / convId / memberIds），
 * 这里统一转为协议要求的 snake_case（user_id / conv_id / member_ids）。
 * 成功返回最后一条响应（可能为 null）；失败抛出错误消息字符串。
 */
/** 把 /api/cmd 的响应统一分发：命令内事件（ready/messages/blocks/ok）不在
 *  /api/events 轮询队列里，必须在这里交给 handleEvent，否则登录态、历史消息、
 *  增量都到不了界面。广播类事件由A11服务 send_to 单独投递，不在 responses 里。 */
function dispatchResponses(data) {
  if (typeof A11Clock !== 'undefined') A11Clock.sync(data.server_now_ms);
  if (!data.ok) throw data.error || '请求失败';
  const list = Array.isArray(data.responses) ? data.responses : [];
  for (const e of list) {
    if (e && e.evt === 'ready') sessionLostPrompted = false;
    if (typeof handleEvent === 'function') handleEvent(e);
  }
  return list.length ? list[list.length - 1] : null;
}

/* 运行时会话失效兜底：A11服务按工号单会话互斥，同一工号在别处再登录会让
   本端 Cookie 失效；本地副本仍缓存 S.me，主界面看似在线，但聊天等命令一律报
   「尚未登录」。此时必须显式退回登录页并说明原因，不能让用户困在主界面里。 */
let sessionLostPrompted = false;
function handleSessionLost() {
  if (sessionLostPrompted) return;
  sessionLostPrompted = true;
  if (typeof S !== 'undefined') S.me = null;
  const auth = typeof $ === 'function' ? $('auth') : null;
  if (auth) {
    const stageEl = typeof $ === 'function' ? $('stage') : null;
    if (stageEl) stageEl.classList.remove('workbench');
    auth.style.display = 'flex';
  }
  if (typeof toast === 'function') toast('登录态已失效（同工号可能在别处登录），请重新登录', 'err');
}

async function invoke(cmd, args = {}) {
  const body = { cmd };
  for (const [k, v] of Object.entries(args)) {
    body[k.replace(/[A-Z]/g, c => '_' + c.toLowerCase())] = v;
  }
  try {
    // 内部页面：Tauri command → Rust 桥转发，返回与 /api/cmd 相同的 JSON 串。
    if (INTERNAL) {
      const raw = await window.__TAURI__.core.invoke('bridge_cmd', { body: JSON.stringify(body) });
      return dispatchResponses(typeof raw === 'string' ? JSON.parse(raw) : raw);
    }
    const r = await apiFetch('/api/cmd', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      credentials: 'include',
      body: JSON.stringify(body)
    });
    return dispatchResponses(await r.json());
  } catch (e) {
    const msg = String((e && e.message) || e || '');
    // 协商等待期间的「尚未登录」属正常态（候选会话尚未绑定），交给协商弹层处理
    const negotiating = typeof SessionGuard !== 'undefined' && SessionGuard.isBusy();
    if (!negotiating && cmd !== 'login' && cmd !== 'resume' && typeof S !== 'undefined' && S.me && /尚未登录/.test(msg)) {
      handleSessionLost();
    }
    throw e;
  }
}

/** 语义别名：invoke() 现已统一分发响应事件，登录沿用这个入口即可。 */
async function invokeEvents(cmd, args = {}) {
  return invoke(cmd, args);
}

/** 轮询A11服务事件：内部页面走桥，外链壳走 GET /api/events，返回 ServerMsg 数组 */
async function takeEvents() {
  if (INTERNAL) {
    const raw = await window.__TAURI__.core.invoke('bridge_events');
    const data = typeof raw === 'string' ? JSON.parse(raw) : raw;
    if (typeof A11Clock !== 'undefined') A11Clock.sync(data.server_now_ms);
    return data.ok ? data.events : [];
  }
  const r = await apiFetch('/api/events', { credentials: 'include' });
  const data = await r.json();
  if (typeof A11Clock !== 'undefined') A11Clock.sync(data.server_now_ms);
  return data.ok ? data.events : [];
}

/** 断网回退与登录页「离线登录」：仅 A11 桌面终端可用（Tauri 壳）。
 *  从本地通讯录副本库读回 ready 事件数组，让断网时也能查看上次在线同步过的
 *  通讯录；纯浏览器网页版无本机命令，返回空数组。无副本 / 换服务器 / 库损坏
 *  同样返回空数组。 */
async function takeOfflineReady() {
  if (!window.__TAURI__) return [];
  try {
    const raw = await window.__TAURI__.core.invoke('offline_ready');
    const data = typeof raw === 'string' ? JSON.parse(raw) : raw;
    return data.ok && Array.isArray(data.responses) ? data.responses : [];
  } catch (e) {
    return [];
  }
}

/** 插件图标：从 a11.exe 同级的「资源 ID 十进制」目录读 icon.svg，
 *  有就显示（注入 SVG），没有就不显示（留空）。仅内部页有本机命令可用；
 *  外链网页壳读不到客户端目录，保持无图标——这正是"没有就不显示"。
 *  HR id=3 → 562949953421315；IT id=4 → 562949953421316；
 *  设备大模型聊天（local_llm）id=6 → 562949953421318。 */
async function loadPluginIcons() {
  if (!INTERNAL || !window.__TAURI__) return;
  document.querySelectorAll('[data-plugin-icon-id]').forEach(async el => {
    const id = el.getAttribute('data-plugin-icon-id');
    try {
      const svg = await window.__TAURI__.core.invoke('plugin_icon', { resourceId: Number(id) });
      if (svg) el.innerHTML = svg;
    } catch (e) { /* 无图标：保持空，由文字标签承担可识别性 */ }
  });
}

/* ---------- 人事增量：编辑动作暂存 / 点保存压缩上传（仅内部页面） ----------
   每个编辑动作经 hrStageAction 落本地待上传队列；点保存时 hrSave 把这段时间
   的动作压缩成一条增量上传服务器，成功后清空队列。外链网页壳无写权，调用会被拒。 */
async function hrStageAction(op, resource, fields) {
  if (!INTERNAL || !window.__TAURI__) throw '人事编辑仅在 A11 客户端内部页面可用';
  return window.__TAURI__.core.invoke('hr_stage_action', {
    op: Number(op), resource: String(resource), fields: String(fields)
  });
}

async function hrPendingCount() {
  if (!INTERNAL || !window.__TAURI__) return 0;
  try { return await window.__TAURI__.core.invoke('hr_pending_count'); }
  catch (e) { return 0; }
}

async function hrSave() {
  if (!INTERNAL || !window.__TAURI__) throw '人事保存仅在 A11 客户端内部页面可用';
  return window.__TAURI__.core.invoke('hr_save');
}

/* ---------- IT 终端确认流程：上传 Delta（仅内部页面，本地命令） ----------
   这是 A11 本地 Tauri 命令（ResolveFlow），
   不是A11服务 /api/cmd 命令——必须直连 window.__TAURI__.core.invoke，
   若走通用 invoke() 会被转发到A11服务当成未知 cmd 报「协议格式错误」。 */
async function itFlowUpload(flowId, owner) {
  if (!INTERNAL || !window.__TAURI__) throw 'IT 流程上传仅在 A11 客户端内部页面可用';
  return window.__TAURI__.core.invoke('it_flow_upload', { flowId, owner });
}

/* ---------- IT 网页版编辑：草稿载入 / 保存（仅内部页面，本地命令） ----------
   编辑在第三列表单完成，底层复用 a11::it_flow（独立 GUI 已弃用移除）。 */
async function itDraftLoad(flow) {
  if (!INTERNAL || !window.__TAURI__) throw 'IT 编辑仅在 A11 客户端内部页面可用';
  return window.__TAURI__.core.invoke('it_draft_load', { flow });
}

async function itDraftSave(flow, fields) {
  if (!INTERNAL || !window.__TAURI__) throw 'IT 保存仅在 A11 客户端内部页面可用';
  return window.__TAURI__.core.invoke('it_draft_save', { flow, fields });
}

/** 品牌预判：原始「品牌及型号」串 → 预选品牌 + 型号 + 背景色档位（只读，本地判例库）。 */
async function itBrandPreview(raw) {
  if (!INTERNAL || !window.__TAURI__) throw '品牌预判仅在 A11 客户端内部页面可用';
  return window.__TAURI__.core.invoke('it_brand_preview', { raw });
}

/** CPU 型号简化预判：采集长串 → 简化建议 + 背景色档位（只读，本地判例库）。 */
async function itCpuPreview(raw) {
  if (!INTERNAL || !window.__TAURI__) throw 'CPU 简化预判仅在 A11 客户端内部页面可用';
  return window.__TAURI__.core.invoke('it_cpu_preview', { raw });
}

/** GPU 型号简化预判：采集原始串 → 简化建议 + 背景色档位（只读，本地判例库，采集层不碰）。 */
async function itGpuPreview(raw) {
  if (!INTERNAL || !window.__TAURI__) throw 'GPU 简化预判仅在 A11 客户端内部页面可用';
  return window.__TAURI__.core.invoke('it_gpu_preview', { raw });
}

/** 操作系统预判：采集原文 → Win10/Win11 二选一建议 + 背景色档位（只读，旧代码判定）。 */
async function itOsPreview(raw) {
  if (!INTERNAL || !window.__TAURI__) throw '操作系统预判仅在 A11 客户端内部页面可用';
  return window.__TAURI__.core.invoke('it_os_preview', { raw });
}

/* ---------- IT 本地库：显示全部设备 / 导出信息设备（仅内部页面，本地命令） ---------- */
async function itListDevices() {
  if (!INTERNAL || !window.__TAURI__) throw 'IT 本地库仅在 A11 客户端内部页面可用';
  return window.__TAURI__.core.invoke('it_list_devices');
}

async function itExportDevicesXlsx() {
  if (!INTERNAL || !window.__TAURI__) throw '导出信息设备仅在 A11 客户端内部页面可用';
  return window.__TAURI__.core.invoke('it_export_devices_xlsx');
}

/** 部门树根节点 id：Department kind(0x0004) 高位 + time 0，十进制串。 */
const DEPT_ROOT_ID = '1125899906842624';

/** 全局状态：后续模块的状态可挂在这里，或各自维护 */
const S = {
  me: null,
  // true = 断网查看本地通讯录副本（只读态）；在线 ready 到达时清回 false。
  offline: false,
  users: [],
  departments: [],
  convs: [],
  msgs: {},
  // 每个会话的历史分页状态：{ cursor, hasMore, loaded }
  history: {},
  // 增量变更汇总同步游标：一个群一份会话资源，按 resource_id 分别记 next_id
  // 形如 { [resourceIdWire]: nextIdWire }，不同资源的区间不混用
  blockCursors: {},
  active: null,
  tool: 'contacts',   // 聊天与通讯录合一后的唯一入口
  unread: {}
};

const $ = id => document.getElementById(id);

/** HTML 转义，渲染用户内容时必须使用 */
const esc = s => String(s ?? '').replace(/[&<>"]/g, c => ({
  '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;'
}[c]));

const userById = id => S.users.find(u => u.id === id);

/** 企业通讯录展示名：真实姓名（登录只用工号，不再有登录名字段） */
const displayName = u => (u && u.name) || '?';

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
