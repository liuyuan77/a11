/* ============================================================
   应用入口 — A11服务事件分发与轮询
   新增业务模块（流程 / 计划 / 文档）时，在 handleEvent 中
   增加对应 case，并把渲染交给该模块自己的函数。
   ============================================================ */

/* 权限取公共部分（用户 2026-12-29 定调）：**服务器认设备权限，客户端仅展示/实现登录人权限**。
 *
 * 两份清单各管一段生命周期：
 *   ① **装载**（拉增量 / 落本地）= 按**设备**：`device.resource_ids`（锚点 i64）。
 *      本机副本以「这台机器给谁用」为准，不随登录人变化——副本就 1 份，不以人为中心。
 *   ② **展示 / 编辑入口**= `read_resources`（锚点 i64）：服务器登录时按
 *      「设备可读 ∩ 登录人可读」下发，客户端照单执行，不再本地另算交集。
 *
 * 未认证设备一律回落 Terminal:0 保底身份（Pending）：device.resource_ids 与
 * read_resources 均为空，仅可查看基础通讯录与提交 IT 设备确认，无锚点读写权。
 * 盘古 / 匿名通道无设备上下文，服务器不设限。
 */
function deviceAllows(resourceId) {
  if (!S.device) return true;
  return (S.device.resource_ids || []).indexOf(resourceId) >= 0;
}

/** 展示这一环：登录人自己的可读范围（锚点 i64）。离线看本地副本，清单不可得时按副本显示。 */
function scopeAllowed(resourceId) {
  const mine = S.readResources || [];
  if (!mine.length) return !!S.offline;
  return mine.indexOf(resourceId) >= 0;
}

/** 写这一环的本地粗筛：**你是不是这台机器的登记主人**（`device.role`）。
 *  非拥有者登录本身就没有修改权（被授权=只读、未确认=只读），所以这里不是
 *  权限判定，只是不给入口；最终以服务器为准，服务器拒绝则改动留本机。 */
function canWrite() {
  if (!S.device) return true;
  return S.device.role === 'owner';
}

function handleEvent(e) {
  switch (e.evt) {
    case 'ready':
      if (typeof A11Clock !== 'undefined') A11Clock.sync(e.server_now_ms);
      if (typeof SessionGuard !== 'undefined') SessionGuard.hideAll();
      S.offline = false;
      S.me = e.me;
      S.users = e.users;
      S.departments = e.departments || [];
      S.convs = e.conversations;
      S.device = e.device || null;
      // 可读清单就是比对依据（离线时比的是本地副本）：不记「被拒」，不另做缓存。
      // 去 scope 后是锚点 i64 数组（resource_id），不再是可读大类字符串。
      S.readResources = e.read_resources || [];
      hideBoot();
      $('auth').style.display = 'none';
      enterWorkbench();
      // 设备经 IT 确认后，登录时要求把「还没指定修改终端的资源」绑定到本机。
      if (typeof maybePromptFlows === 'function') {
        setTimeout(maybePromptFlows, 200);
      }
      // 持续监听新到的终端确认流程：collector 发流程时A11桌面往往早已登录，
      // 只在登录那一刻拉一次会漏掉后来新发的单。带去重，不反复弹。
      if (typeof startFlowWatcher === 'function') {
        startFlowWatcher();
      }
      if (typeof maybePromptResourceBinding === 'function') {
        setTimeout(maybePromptResourceBinding, 400);
      }
      // 内容落地：只在内部页（离线版）执行，拉盘古定向内容 + 回执办结。
      if (typeof syncContent === 'function') {
        setTimeout(syncContent, 900);
      }
      // 部门公告：补发在途公告（离线成员上线后也能看到并签收）。
      invoke('pull_notices').catch(() => {});
      // 部门公告回程：发起人上线拉一份当前结果快照（flow_returns）。
      invoke('pull_returns').catch(() => {});
      // 非拥有人：把「为什么只能看」说清楚，避免以为系统坏了。
      if (S.device && S.device.read_only) {
        const tip = S.device.role === 'pending'
          ? '当前为 Terminal:0 保底设备（未认证）：仅可查看与提交设备确认，不能修改业务数据'
          : '你在这台设备上只有读取权（拥有人授权使用，写权唯一属拥有人）';
        setTimeout(() => toast(tip, 'err'), 700);
      }
      break;
    case 'ok': toast(e.message, 'ok'); break;
    case 'error': toast(e.message, 'err'); break;
    case 'other_device_login':
      if (typeof SessionGuard !== 'undefined') SessionGuard.onOtherDeviceLogin(e);
      break;
    case 'login_waiting':
      if (typeof SessionGuard !== 'undefined') SessionGuard.onLoginWaiting(e);
      break;
    case 'login_refused':
      if (typeof SessionGuard !== 'undefined') SessionGuard.onLoginRefused(e);
      break;
    case 'session_ended':
      if (typeof SessionGuard !== 'undefined') SessionGuard.onSessionEnded(e);
      break;
    case 'takeover_cancelled':
      if (typeof SessionGuard !== 'undefined') SessionGuard.onTakeoverCancelled(e);
      break;
    case 'users':
      S.users = e.users;
      renderUsers();
      renderConvs();
      break;
    case 'conversations':
      S.convs = e.conversations;
      renderConvs();
      break;
    case 'conversation_created':
      if (!S.convs.some(c => c.id === e.conversation.id)) S.convs.unshift(e.conversation);
      renderConvs();
      openConv(e.conversation.id);
      // 点通讯录成员即"我和他聊"，会话载体自动复用/创建，不提示"已创建"。
      break;
    case 'message': {
      const m = e.message;
      (S.msgs[m.conv_id] = S.msgs[m.conv_id] || []).push(m);
      // 组织部门公告：服务器下发即建临时会话条目（不预先把所有部门塞进会话列表）
      if (m.notice && !(S.convs || []).some(c => c.id === m.conv_id)) {
        const d = (S.departments || []).find(x => x.id === m.conv_id);
        if (d) S.convs.unshift({ id: d.id, name: d.name, members: [], created_at: m.created_at });
      }
      if (S.active === m.conv_id) renderMsgs();
      else S.unread[m.conv_id] = (S.unread[m.conv_id] || 0) + 1;
      renderConvs();
      if (window.Workbench) Workbench.onMessage(m);
      break;
    }
    case 'notice_ack': {
      for (const arr of Object.values(S.msgs)) {
        const hit = arr.find(m => m.id === e.message_id);
        if (hit) {
          hit.notice = {
            ack_total: (hit.notice && hit.notice.ack_total) || e.ack_pending,
            ack_pending: e.ack_pending,
            ack_done: e.ack_done
          };
        }
      }
      if (S.active) renderMsgs();
      break;
    }
    case 'returns': {
      // 回程快照（flow_returns，参考 Delta 0 全量包）：发起人上线拉一份当前结果；
      // 每个流程一条，payload 为整包 JSON（业务类型自己解释）。
      for (const it of (e.items || [])) {
        let snap = null;
        try { snap = JSON.parse(it.payload || '{}'); } catch (_) { snap = null; }
        if (!snap || !snap.message_id) continue;
        const n = Number(snap.ack_pending || 0);
        if (snap.ack_done) {
          toast(snap.closed_by_owner
            ? `公告已结束：${n} 人未回`
            : `公告已完成：${n} 人未回`, 'ok');
        }
        for (const arr of Object.values(S.msgs)) {
          const hit = arr.find(m => m.id === snap.message_id);
          if (hit) {
            hit.notice = {
              ack_total: (hit.notice && hit.notice.ack_total) || Number(snap.ack_total || n),
              ack_pending: n,
              ack_done: !!snap.ack_done
            };
          }
        }
      }
      if (S.active) renderMsgs();
      break;
    }
    case 'message_ack':
      // 上行流程闭环 = 安全发出。前端不需要额外动作（气泡已由 send 前的
      // 逻辑或随后的 message 事件渲染），这里只吞掉事件。
      break;
    case 'message_recalled': {
      // 撤回结局：rejected 不改内容；recalled / partial 一律置作废
      if (e.state === 'rejected') {
        toast(e.detail || '撤回失败', 'err');
        break;
      }
      const key = e.conv_id;
      const hit = (S.msgs[key] || []).find(x => x.id === e.message_id);
      if (hit) hit.state = 2;
      if (S.active === key) renderMsgs();
      toast(e.state === 'partial' ? '已撤回（部分人已读）' : '已撤回', 'ok');
      break;
    }
    case 'messages': {
      const key = e.conv_id;
      const cur = S.msgs[key] || (S.msgs[key] = []);
      const seen = new Set(cur.map(m => m.id));
      const fresh = e.messages.filter(m => !seen.has(m.id));
      S.msgs[key] = fresh.concat(cur);
      S.history[key] = S.history[key] || {};
      S.history[key].loaded = true;
      S.history[key].hasMore = e.has_more;
      S.history[key].cursor = e.messages.length ? e.messages[0].id : (S.history[key].cursor || '');
      updateLoadMore();
      if (S.active === key) renderMsgs();
      break;
    }
    case 'deltas': {
      for (const b of e.deltas) {
        // payload 是消息 JSON 数组文本：发方直塞 Vec<Message>，收方直接解
        let msgs = [];
        try { msgs = JSON.parse(b.payload) || []; } catch (_) { continue; }
        for (const m of msgs) {
          const key = m.conv_id;
          const cur = S.msgs[key] || (S.msgs[key] = []);
          const i = cur.findIndex(x => x.id === m.id);
          if (i < 0) cur.push(m);
          else if (m.state) cur[i].state = m.state; // 撤回后的作废事实随增量下发
        }
        // 按会话资源分别记游标：一条增量只装一个群的消息，绝不跨资源混用
        if (b.resource_id) S.blockCursors[b.resource_id] = b.next_id;
      }
      if (S.active) renderMsgs();
      break;
    }
    case 'md_files':
      if (window.WebMd) WebMd.onFiles(e);
      break;
    case 'md_doc':
      if (window.WebMd) WebMd.onDoc(e);
      break;
    case 'offline_delivered':
      if (e.count > 0) toast(`已接收 ${e.count} 条离线消息`, 'ok');
      break;
    case 'disconnected':
      toast('与A11服务断开连接', 'err');
      break;
  }
}

/** 认证完成后进入主界面 */
function enterWorkbench() {
  // 必须显式设成 block：CSS 里 #app 默认 display:none，
  // 若只清空内联样式会回落到 CSS 的 none，主界面将一片空白。
  $('app').style.display = 'block';
  // 登录成功、工作台显示后：舞台渐变与上下装饰条动画褪去，工作台铺满整窗。
  const stageEl = $('stage');
  if (stageEl) stageEl.classList.add('workbench');
  renderMe();
  renderConvs();
  renderUsers();
  if (window.Workbench) Workbench.reset();
  if (typeof loadPluginIcons === 'function') loadPluginIcons();
  if (typeof HrPanel !== 'undefined') HrPanel.init();
  if (typeof WebMd !== 'undefined') WebMd.init();
  if (S.offline) {
    toast('离线模式：正在查看本地通讯录，联网后将自动同步', 'err');
    return;
  }
  toast('登录成功，欢迎 ' + displayName(S.me), 'ok');
  // 通过领域变更汇总增量通道补齐可见消息（与离线推送按 id 去重）
  invoke('pull_deltas', { cursors: S.blockCursors, limit: 200 }).catch(() => {});
}

let netLost = false;
let pollingBusy = false;

async function poll() {
  // 重入保护：setInterval 是固定节拍，若单次请求慢于 150ms（尤其内部页面
  // 走 Tauri 同步桥时），上一轮还没回来就又发一轮，请求会不断堆积、界面假死。
  // 上一轮未结束就跳过本轮，保证同一时刻只有一个事件轮询在途。
  if (pollingBusy) return;
  // 离线查看态：不轮询服务器事件（断网只会超时刷错误提示），
  // 在线 ready 到达时会清掉 S.offline，轮询自动恢复。
  if (S.offline) return;
  pollingBusy = true;
  try {
    // 网络请求与事件处理分开捕获：只有请求失败才可能是「无法连接服务器」；
    // 界面渲染抛出的 JS 异常要显示真实原因，否则会掩盖真正的 bug（曾把
    // 渲染异常误报成网络故障，排查方向被带偏）。
    let events;
    try {
      events = await takeEvents();
      netLost = false;
    } catch (e) {
      if (!netLost) {
        netLost = true;
        toast(typeof e === 'string' ? e : '无法连接服务器', 'err');
      }
      return;
    }
    for (const e of events) {
      try {
        handleEvent(e);
      } catch (err) {
        console.error('事件处理失败', e, err);
        toast('界面更新出错：' + (err && err.message ? err.message : String(err)), 'err');
      }
    }
  } finally {
    pollingBusy = false;
  }
}
setInterval(poll, 150);

/** 移除启动遮罩（幂等）。ready 分支与 resume 失败分支都会调用。 */
function hideBoot() {
  const boot = $('boot');
  if (boot) boot.remove();
}

/** 用本地通讯录副本进入离线只读态：断网自动回退与登录页「离线登录」共用一条路径。
 *  没有副本 / 与当前服务器不匹配时留在登录页并给出明确提示。 */
async function enterOfflineFromLocal() {
  const events = await takeOfflineReady();
  const localReady = events.find(e => e.evt === 'ready');
  if (!localReady) {
    toast('本地无可用通讯录副本：请先联网在线登录一次', 'err');
    return false;
  }
  // 不走 handleEvent 的在线 ready 分支（那会清掉离线标记、触发在线专属动作），
  // 只填通讯录状态，交给 enterWorkbench 按离线态渲染。
  S.offline = true;
  S.me = localReady.me;
  S.users = localReady.users;
  S.departments = localReady.departments || [];
  S.convs = localReady.conversations || [];
  hideBoot();
  $('auth').style.display = 'none';
  enterWorkbench();
  return true;
}

/* ---------- 页面刷新后的会话恢复 ----------
   A11服务会话仍在 Cookie 中有效，但 ready 事件只在登录那一刻产生一次；
   刷新后前端状态清零，若不自举就会停在登录页。启动时调用 resume，
   由A11服务凭会话判定：已登录 → 重发 ready（自动进入 handleEvent 恢复工作台）；
   未登录 → 显示登录页。启动遮罩盖住整个过程，避免登录页一闪而过的痕迹。 */
(async function resumeSession() {
  // 超时兜底：即使 resume 请求异常卡住，也不能让用户永远停在遮罩上。
  const fallback = setTimeout(() => {
    hideBoot();
    const auth = $('auth');
    if (auth && !S.me) {
      const stageEl = $('stage');
      if (stageEl) stageEl.classList.remove('workbench');
      auth.style.display = 'flex';
    }
  }, 8000);
  try {
    await invoke('resume');
    // 成功：ready 事件已在 handleEvent 里 hideBoot + 进入工作台。
  } catch (err) {
    // resume 失败有两种，必须分开处理（2026-12-19 修正）：
    //   ① 真断网（连不上服务器）→ 回退本地副本，进离线只读态；
    //   ② 服务器可达但没登录（新进程无会话 / 会话过期，错误为"尚未登录"）
    //      → 显示登录页。否则用户会卡在"看得见通讯录却发不出消息"的离线态：
    //      S.me/通讯录来自本地副本看似已登录，但建会话/发消息全部报"尚未登录"，
    //      发送按钮一直灰，且没有任何提示——历史多次被误报为"按钮坏了"。
    const msg = String((err && err.message) || err || '');
    const networkDown = /无法连接|连接服务器|网络|ECONN|timeout|Failed to fetch|fetch failed/i.test(msg);
    if (networkDown && await enterOfflineFromLocal()) {
      return;
    }
    // 服务器可达但未登录 / 会话过期 / 断网且无本地副本：显示登录页。
    const auth = $('auth');
    if (auth) {
      const stageEl = $('stage');
      if (stageEl) stageEl.classList.remove('workbench');
      auth.style.display = 'flex';
      S.me = null;
    }
  } finally {
    clearTimeout(fallback);
    hideBoot();
  }
})();


/* 设备面板入口：查看本机归属、拥有人授权他人只读使用、被授权人退出。 */
const deviceBtn = $('btn-device');
if (deviceBtn) {
  deviceBtn.onclick = () => {
    if (!S.me) { toast('请先登录', 'err'); return; }
    if (typeof openDevicePanel === 'function') openDevicePanel();
  };
}
