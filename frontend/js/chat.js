/* ============================================================
   会话模块 — 渲染（我 / 会话 / 通讯录 / 消息）与交互
   ============================================================ */

/* ---------- 渲染 ---------- */
function renderMe() {
  if (!S.me) return; // ready 尚未到达时不渲染
  $('me-name').textContent = displayName(S.me);
  const b = $('me-role');
  if (b) b.style.display = 'none';
}

function renderConvs() {
  const box = $('conv-list');
  if (!S.convs.length) {
    box.innerHTML = '<div style="padding:24px;text-align:center;color:var(--muted);font-size:12px">暂无会话，点击新建</div>';
    return;
  }
  box.innerHTML = S.convs.map(c => {
    const grp = c.members.length > 2;
    const un = S.unread[c.id];
    return `<div class="list-item ${S.active === c.id ? 'active' : ''}" data-cid="${c.id}">
      <div class="avatar ${grp ? 'grp' : ''}">${esc(initial(convName(c)))}</div>
      <div class="li-main"><div class="li-title">${esc(convName(c))}</div>
      <div class="li-sub">${grp ? c.members.length + ' 人 · 群聊' : '私聊'}</div></div>
      ${un ? `<span class="unread">${un}</span>` : ''}
    </div>`;
  }).join('');
  box.querySelectorAll('.list-item').forEach(el => el.onclick = () => openConv(el.dataset.cid));
}

function renderUsers() {
  // 通讯录（部门树 / 折叠 / 隐藏开关 / 资料卡 / 角色修改）统一由 workbench.js
  // 渲染；这里只保留入口，供 app.js 的 ready / users 事件调用。
  // 守卫不可省：ready 尚未到达时 S.me 为 null，渲染会抛 TypeError 并被
  // 轮询层误报成「无法连接服务器」（历史 bug）。
  if (!S.me || !window.Workbench) return;
  Workbench.renderContacts();
}

function openConv(cid) {
  S.active = cid;
  S.unread[cid] = 0;
  const c = S.convs.find(x => x.id === cid);
  if (!c) return;
  const grp = c.members.length > 2;
  $('chat-title').textContent = convName(c);
  $('chat-meta').textContent = grp ? `${c.members.length} 名成员 · 群聊` : '私聊会话';
  $('chat-avatar').textContent = initial(convName(c));
  $('chat-avatar').className = 'avatar ' + (grp ? 'grp' : '');
  $('btn-send').disabled = false;
  renderConvs();
  renderMsgs();
  // 首次打开会话时拉取最近一页历史；之后靠「加载更早」增量获取
  if (!S.history[cid] || !S.history[cid].loaded) {
    invoke('list_messages', { convId: cid, before: '', limit: 30 })
      .catch(e => toast(e, 'err'));
  }
  if (window.Workbench) Workbench.afterOpen();
}

/** 根据会话历史状态显示/隐藏「加载更早」按钮 */
function updateLoadMore() {
  const btn = $('btn-load-more');
  if (!btn) return;
  const h = S.history[S.active];
  btn.style.display = (h && h.hasMore) ? '' : 'none';
}

function renderMsgs() {
  const box = $('messages');
  const list = S.msgs[S.active] || [];
  if (!list.length) {
    box.innerHTML = '<div class="empty"><div><div class="big">◌</div>暂无消息，打个招呼吧</div></div>';
    return;
  }
  box.innerHTML = list.map(m => {
    const mine = m.sender_id === S.me.id;
    // 服务端 sender_name 存的是登录名（手机号），优先按 id 查通讯录真实姓名
    const u = userById(m.sender_id);
    const sender = u ? displayName(u) : (m.sender_name || '?');
    // state=2 表示已撤回：增量包不可变，正文不再展示，只留作废痕迹
    const recalled = m.state === 2;
    const bubble = recalled
      ? '<div class="bubble recalled">已撤回</div>'
      : `<div class="bubble">${esc(m.content)}</div>`;
    // 只能撤自己的、且未撤回的；窗口判定在服务端（三种结局都会回执）
    const btn = (mine && !recalled)
      ? `<button class="recall" data-mid="${m.id}" title="撤回（短时间窗口内）">撤回</button>` : '';
    return `<div class="msg ${mine ? 'mine' : ''}">
      <div class="avatar">${esc(initial(sender))}</div>
      <div class="msg-body"><div class="msg-name">${esc(sender)}</div>
      ${bubble}
      <div class="msg-time">${esc((m.created_at || '').slice(11))}${btn}</div></div>
    </div>`;
  }).join('');
  box.querySelectorAll('.recall').forEach(el => {
    el.onclick = () => recall(el.dataset.mid);
  });
  box.scrollTop = box.scrollHeight;
}

/** 撤回：第二轮流程（发起人 → 服务器持棒 → 判定 → 回起点）。
 *  结局由服务端给出（recalled / partial / rejected），界面统一在
 *  message_recalled 事件里处理，这里只负责发命令。 */
async function recall(mid) {
  if (!S.active || !mid) return;
  try {
    await invoke('recall_message', { convId: S.active, messageId: mid });
  } catch (e) { toast(e, 'err'); }
}

/* ---------- 交互 ----------
   工具列 / 面板列 / 对话列的切换由 workbench.js 统一管理，
   这里只保留聊天自身的发送、翻页、退出与新建会话交互。 */
async function send() {
  const text = $('input').value.trim();
  if (!text || !S.active) return;
  try {
    await invoke('send_message', { convId: S.active, content: text });
    $('input').value = '';
  } catch (e) { toast(e, 'err'); }
}
$('btn-send').onclick = send;
$('input').onkeydown = e => {
  if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); send(); }
};
$('btn-load-more').onclick = () => {
  const h = S.history[S.active] || {};
  invoke('list_messages', { convId: S.active, before: h.cursor || '', limit: 30 })
    .catch(e => toast(e, 'err'));
};

$('btn-logout').onclick = async () => {
  try { await invoke('logout'); } catch (e) {}
  location.reload();
};

/* ---------- 新建会话弹层 ---------- */
$('btn-new').onclick = () => {
  const others = S.users.filter(u => u.id !== S.me.id);
  $('picker').innerHTML = others.map(u => `<label><input type="checkbox" value="${u.id}">
    <span>${esc(displayName(u))}</span></label>`).join('') || '<div style="padding:16px;color:var(--muted)">暂无其他用户</div>';
  $('new-name').value = '';
  $('new-mask').style.display = 'flex';
};
$('new-cancel').onclick = () => { $('new-mask').style.display = 'none'; };
$('new-ok').onclick = async () => {
  const ids = [...$('picker').querySelectorAll('input:checked')].map(x => x.value);
  if (!ids.length) { toast('请至少选择一位成员', 'err'); return; }
  try {
    await invoke('create_conversation', { name: $('new-name').value.trim(), memberIds: ids });
    $('new-mask').style.display = 'none';
  } catch (e) { toast(e, 'err'); }
};
