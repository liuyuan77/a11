/* ============================================================
   应用入口 — 服务端事件分发与轮询
   新增业务模块（流程 / 计划 / 文档）时，在 handleEvent 中
   增加对应 case，并把渲染交给该模块自己的函数。
   ============================================================ */

/* 权限分工（用户 2026-12-07 定调，当日修正）：**服务器判设备，客户端只执行登录人权限**。
 *
 * 客户端**不算交集**：`ready.read_scopes` 是登录人自己的可读范围，客户端照它
 * 拉取、展示、推送，不再与 `device.scopes` 相比。设备这一维由服务器在入口判
 * （确认入库、归属谁、是否被授权、是不是修改终端），**服务器判无权限就停止**——
 * 客户端收到拒绝就记下并放弃该 scope，不重试、不绕路。
 * 无设备身份（盘古 / 匿名通道）时服务器不设限，同样只看本人权限。
 */
function scopeAllowed(scope) {
  return (S.readScopes || []).indexOf(scope) >= 0;
}

/** 写这一环的本地粗筛：**你是不是这台机器的登记主人**（`device.role`）。
 *  这不是权限判定，只是少走一次注定被拒的往返；最终以服务器为准，
 *  服务器拒绝即停止、改动留在本机。 */
function canWrite() {
  if (!S.device) return true;
  return S.device.role === 'owner';
}

/** 「被拒不重试」记在**设备**名下，不记在人名下（用户 2026-12-07 定调）。
 *
 *  服务器判的是设备这一维，所以同一台机器换人登录，结论不变——换人不清。
 *  只有设备这一维真的变了才作废：换主人、终端重登记、可读 scope 变了。
 *  键取这四项，任一变化即视为「另一台设备的授权状态」。
 */
function deviceDenyKey() {
  const d = S.device;
  if (!d) return 'no-device';
  return [
    d.device_id || '',
    d.terminal_id || '',
    d.owner_id || '',
    (d.scopes || []).join(',')
  ].join('|');
}

function handleEvent(e) {
  switch (e.evt) {
    case 'ready':
      S.offline = false;
      S.me = e.me;
      S.users = e.users;
      S.departments = e.departments || [];
      S.convs = e.conversations;
      S.device = e.device || null;
      S.readScopes = e.read_scopes || [];
      // 拒绝记录按设备维度保存：同一台机器换人不重判，设备变了才重判。
      const dk = deviceDenyKey();
      if (S.deniedKey !== dk) {
        S.deniedScopes = {};
        S.deniedKey = dk;
      }
      hideBoot();
      $('auth').style.display = 'none';
      enterWorkbench();
      // 设备经 IT 确认后，登录时要求把「还没指定修改终端的资源」绑定到本机。
      if (typeof maybePromptFlows === 'function') {
        setTimeout(maybePromptFlows, 200);
      }
      if (typeof maybePromptResourceBinding === 'function') {
        setTimeout(maybePromptResourceBinding, 400);
      }
      // 内容落地：只在内部页（离线版）执行，拉盘古定向内容 + 回执办结。
      if (typeof syncContent === 'function') {
        setTimeout(syncContent, 900);
      }
      // 非拥有人：把「为什么只能看」说清楚，避免以为系统坏了。
      if (S.device && S.device.read_only) {
        const tip = S.device.role === 'pending'
          ? '这台设备尚未经 IT 确认：当前只能查看与提交确认，不能修改业务数据'
          : '你在这台设备上只有读取权（拥有人授权使用，写权唯一属拥有人）';
        setTimeout(() => toast(tip, 'err'), 700);
      }
      break;
    case 'ok': toast(e.message, 'ok'); break;
    case 'error': toast(e.message, 'err'); break;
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
      toast('会话已创建', 'ok');
      break;
    case 'message': {
      const m = e.message;
      (S.msgs[m.conv_id] = S.msgs[m.conv_id] || []).push(m);
      if (S.active === m.conv_id) renderMsgs();
      else S.unread[m.conv_id] = (S.unread[m.conv_id] || 0) + 1;
      renderConvs();
      if (window.Workbench) Workbench.onMessage(m);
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
    case 'blocks': {
      for (const b of e.blocks) {
        for (const ch of b.changes) {
          // op：1 增 / 2 改 / 3 删 / 4 修改标记；消息场景只有增（1），删与标记暂不出现
          if (ch.op !== undefined && ch.op !== 1) continue;
          let m;
          try { m = decodePayload(ch.payload); } catch (_) { continue; }
          const key = m.conv_id;
          const cur = S.msgs[key] || (S.msgs[key] = []);
          const i = cur.findIndex(x => x.id === m.id);
          if (i < 0) cur.push(m);
          else if (m.state) cur[i].state = m.state; // 撤回后的作废事实随块下发
        }
        S.blockCursor = b.end;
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
      toast('与服务端断开连接', 'err');
      break;
  }
}

/** 认证完成后进入主界面 */
function enterWorkbench() {
  // 必须显式设成 block：CSS 里 #app 默认 display:none，
  // 若只清空内联样式会回落到 CSS 的 none，主界面将一片空白。
  $('app').style.display = 'block';
  renderMe();
  renderConvs();
  renderUsers();
  if (window.Workbench) Workbench.reset();
  if (typeof HrPanel !== 'undefined') HrPanel.init();
  if (typeof WebMd !== 'undefined') WebMd.init();
  if (S.offline) {
    toast('离线模式：正在查看本地通讯录，联网后将自动同步', 'err');
    return;
  }
  toast('登录成功，欢迎 ' + displayName(S.me), 'ok');
  // 通过领域 Block 增量通道补齐可见消息（与离线推送按 id 去重）
  invoke('pull_blocks', { since: S.blockCursor, limit: 200 }).catch(() => {});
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

/* ---------- 页面刷新后的会话恢复 ----------
   服务端会话仍在 Cookie 中有效，但 ready 事件只在登录那一刻产生一次；
   刷新后前端状态清零，若不自举就会停在登录页。启动时调用 resume，
   由服务端凭会话判定：已登录 → 重发 ready（自动进入 handleEvent 恢复工作台）；
   未登录 → 显示登录页。启动遮罩盖住整个过程，避免登录页一闪而过的痕迹。 */
(async function resumeSession() {
  // 超时兜底：即使 resume 请求异常卡住，也不能让用户永远停在遮罩上。
  const fallback = setTimeout(() => {
    hideBoot();
    const auth = $('auth');
    if (auth && !S.me) auth.style.display = 'flex';
  }, 8000);
  try {
    await invoke('resume');
    // 成功：ready 事件已在 handleEvent 里 hideBoot + 进入工作台。
  } catch (_) {
    // 内部页面 resume 失败（多为断网）：回退读本地通讯录副本，
    // 让约定时间内的 APP 端断网也能查看上次同步过的通讯录（只读）。
    const offlineEvents = await takeOfflineReady();
    const localReady = offlineEvents.find(e => e.evt === 'ready');
    if (localReady) {
      // 不走 handleEvent 的在线 ready 分支（那会清掉离线标记、触发在线专属动作），
      // 只填通讯录状态，交给 enterWorkbench 按离线态渲染。
      S.offline = true;
      S.me = localReady.me;
      S.users = localReady.users;
      S.departments = localReady.departments || [];
      S.convs = localReady.conversations || [];
      enterWorkbench();
      return;
    }
    // 未登录 / 会话已过期 / 无本地副本：显示登录页（CSS 默认隐藏，需显式打开）。
    const auth = $('auth');
    if (auth && !S.me) auth.style.display = 'flex';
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
