/* ============================================================
   应用入口 — 服务端事件分发与轮询
   新增业务模块（流程 / 计划 / 文档）时，在 handleEvent 中
   增加对应 case，并把渲染交给该模块自己的函数。
   ============================================================ */

function handleEvent(e) {
  switch (e.evt) {
    case 'ready':
      S.me = e.me;
      S.users = e.users;
      S.convs = e.conversations;
      hideBoot();
      $('auth').style.display = 'none';
      S.needsEnroll = !!e.needs_enroll;
      S.mustChangePwd = !!e.must_change_password;
      if (S.mustChangePwd) {
        // 创世账号初始密码公开：先强制改密，改完由 auth.js 的提交按钮调用 enterWorkbench 继续
        showChangePwd();
        break;
      }
      enterWorkbench();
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
          if (ch.resource.startsWith('-')) continue; // 删除标记：消息场景暂不出现
          let m;
          try { m = decodePayload(ch.payload); } catch (_) { continue; }
          const key = m.conv_id;
          const cur = S.msgs[key] || (S.msgs[key] = []);
          if (!cur.some(x => x.id === m.id)) cur.push(m);
        }
        S.blockCursor = b.end;
      }
      if (S.active) renderMsgs();
      break;
    }
    case 'offline_delivered':
      if (e.count > 0) toast(`已接收 ${e.count} 条离线消息`, 'ok');
      break;
    case 'disconnected':
      toast('与服务端断开连接', 'err');
      break;
  }
}

/** 认证完成（含强制改密）后进入主界面，或创世期进入单人信息录入引导 */
function enterWorkbench() {
  if (S.needsEnroll) {
    // PANGU 创世期：库中仅自己，进入单人信息录入界面（网页端没有 Excel 导入）
    $('app').style.display = 'none';
    showEnrollView();
    toast('创世引导：请逐个录入第一批成员', 'ok');
    return;
  }
  // 必须显式设成 block：CSS 里 #app 默认 display:none，
  // 若只清空内联样式会回落到 CSS 的 none，主界面将一片空白。
  $('app').style.display = 'block';
  renderMe();
  renderConvs();
  renderUsers();
  if (window.Workbench) Workbench.reset();
  toast('登录成功，欢迎 ' + displayName(S.me), 'ok');
  // 通过领域 Block 增量通道补齐可见消息（与离线推送按 id 去重）
  invoke('pull_blocks', { since: S.blockCursor, limit: 200 }).catch(() => {});
}

let netLost = false;

async function poll() {
  // 网络请求与事件处理分开捕获：只有请求失败才可能是「无法连接服务器」；
  // 界面渲染抛出的 JS 异常要显示真实原因，否则会掩盖真正的 bug（曾把
  // renderUsers 读 S.me.role 的 TypeError 误报成网络故障，排查方向被带偏）。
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
    // 未登录 / 会话已过期：显示登录页（CSS 默认隐藏，需显式打开）。
    const auth = $('auth');
    if (auth && !S.me) auth.style.display = 'flex';
  } finally {
    clearTimeout(fallback);
    hideBoot();
  }
})();
