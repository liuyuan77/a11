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
    box.innerHTML = '<div style="padding:24px;text-align:center;color:var(--muted);font-size:12px">暂无会话<br>到通讯录单击成员即可开始聊天</div>';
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

/* ---------- 消息正文 Markdown 渲染 ----------
   与输入框预览共用本地 md_render（Rust 原生 + ammonia 清洗，返回可安全
   innerHTML 的 html；免登录、无网络）。按消息 id 缓存，避免接收新消息整表
   重绘时反复渲染导致闪烁；seq 防异步乱序覆盖。 */
const mdMsgCache = new Map();   // message id -> 已清洗的 html
let mdMsgSeq = 0;

function renderMsgMarkdown(box) {
  const seq = ++mdMsgSeq;
  box.querySelectorAll('.bubble[data-md]').forEach(el => {
    const id = el.dataset.md;
    if (mdMsgCache.has(id)) { el.innerHTML = mdMsgCache.get(id); return; }
    const src = el.textContent;   // 占位即原文（已 esc，安全）
    const done = html => {
      if (seq !== mdMsgSeq) return;              // 期间重绘过，丢弃旧结果
      const safe = html || esc(src);
      mdMsgCache.set(id, safe);
      el.innerHTML = safe;
    };
    if (window.__TAURI__ && window.__TAURI__.core) {
      window.__TAURI__.core.invoke('md_render', { src })
        .then(r => done(r && r.html)).catch(() => {});
    } else {
      invoke('md_render', { text: src })
        .then(r => done(r && r.html)).catch(() => {});
    }
  });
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
    // A11服务 sender_name 存的是登录名（手机号），优先按 id 查通讯录真实姓名
    const u = userById(m.sender_id);
    const sender = u ? displayName(u) : (m.sender_name || '?');
    // state=2 表示已撤回：增量不可变，正文不再展示，只留作废痕迹
    const recalled = m.state === 2;
    // 正文占位先用 esc 纯文本（安全）；渲染成功后由 renderMsgMarkdown 注入 html。
    // data-md 携带消息 id 用于匹配与缓存；缓存命中时直接用渲染后的 html 占位。
    const bubble = recalled
      ? '<div class="bubble recalled">已撤回</div>'
      : `<div class="bubble md-msg" data-md="${esc(m.id)}">${mdMsgCache.has(m.id) ? mdMsgCache.get(m.id) : esc(m.content)}</div>`;
    // 只能撤自己的、且未撤回的；窗口判定在A11服务（三种结局都会回执）
    const btn = (mine && !recalled)
      ? `<button class="recall" data-mid="${m.id}" title="撤回（短时间窗口内）">撤回</button>` : '';
    // 部门公告：消息旁显示未读倒计数；名单内成员可签收，拥有者可提前终结。
    let noticeHtml = '';
    if (m.notice && !recalled) {
      const n = m.notice;
      const count = n.ack_done
        ? (Number(n.ack_pending || 0) > 0
            ? `<span class="ack-count done">已完成（${Number(n.ack_pending)} 人未回）</span>`
            : '<span class="ack-count done">全员已签收</span>')
        : `<span class="ack-count">${Number(n.ack_pending || 0)} 人未回</span>`;
      const ackBtn = !n.ack_done
        ? `<button class="ack-btn" data-mid="${esc(m.id)}">签收</button>` : '';
      const closeBtn = (!n.ack_done && mine)
        ? `<button class="close-notice" data-mid="${esc(m.id)}" title="结束公告并查看未签名单">结束</button>` : '';
      noticeHtml = `<div class="notice-bar">${count}${ackBtn}${closeBtn}</div>`;
    }
    const actions = btn ? `<div class="msg-actions">${btn}</div>` : '';
    return `<div class="msg ${mine ? 'mine' : ''}">
      <div class="avatar">${esc(initial(sender))}</div>
      <div class="msg-body">
        <div class="msg-meta"><span class="msg-name">${esc(sender)}</span><span class="msg-time">${esc((m.created_at || '').slice(11))}</span></div>
        ${bubble}
        ${noticeHtml}
        ${actions}
      </div>
    </div>`;
  }).join('');
  box.querySelectorAll('.recall').forEach(el => {
    el.onclick = () => recall(el.dataset.mid);
  });
  box.querySelectorAll('.ack-btn').forEach(el => {
    el.onclick = () => ackNotice(el.dataset.mid);
  });
  box.querySelectorAll('.close-notice').forEach(el => {
    el.onclick = () => closeNotice(el.dataset.mid);
  });
  renderMsgMarkdown(box);   // 填充/缓存消息正文的 Markdown
  box.scrollTop = box.scrollHeight;
}

/** 撤回：第二轮流程（拥有人开单 → 服务器处理与判定 → 回起点）。
 *  结局由A11服务给出（recalled / partial / rejected），界面统一在
 *  message_recalled 事件里处理，这里只负责发命令。 */
async function recall(mid) {
  if (!S.active || !mid) return;
  try {
    await invoke('recall_message', { convId: S.active, messageId: mid });
  } catch (e) { toast(e, 'err'); }
}

/** 部门公告签收：服务器从 pending 删一个，未读倒计数随之递减。 */
async function ackNotice(mid) {
  if (!mid) return;
  try { await invoke('ack_notice', { messageId: mid }); }
  catch (e) { toast(e, 'err'); }
}

/** 拥有者提前终结公告：删单并写终局回程快照（拉取即见未签名单）。 */
async function closeNotice(mid) {
  if (!mid) return;
  try {
    await invoke('close_notice', { messageId: mid });
    await invoke('pull_returns');
  } catch (e) { toast(e, 'err'); }
}

/* ---------- 交互 ----------
   工具列 / 面板列 / 对话列的切换由 workbench.js 统一管理，
   这里只保留聊天自身的发送、翻页、退出与新建会话交互。 */
/* ---------- 输入框 Markdown 预览：固定 2窗口（上预览 + 下源码） ----------
   预览优先走A11桌面本地 md_render Tauri 命令（参数 src，Rust 原生渲染 + 清洗，
   免登录、无网络）；外链网页壳无 Tauri 环境时回退A11服务命令。前端不引 markdown 库。
   规范：有内容才显示预览窗；回车发送后清空预览与暂存序列。 */
const inputMd = {
  seq: 0,           // 丢弃过期渲染响应，防乱序
  timer: null,

  /** 有内容才显示预览窗并渲染 */
  sync() {
    const pv = $('input-preview');
    const hasText = !!$('input').value.trim();
    if (!hasText) {
      pv.style.display = 'none';
      pv.innerHTML = '';
      return;
    }
    pv.style.display = '';
    this.schedule();
  },

  schedule() {
    clearTimeout(this.timer);
    this.timer = setTimeout(() => this.render(), 180);
  },

  render() {
    const pv = $('input-preview');
    const seq = ++this.seq;
    const text = $('input').value;
    const done = html => { if (seq === this.seq) pv.innerHTML = html || ''; };
    const fail = e => { if (seq === this.seq) pv.textContent = '预览失败：' + e; };
    // 内部页：本地 Tauri 命令，参数名 src，返回 { html }，不依赖登录
    if (window.__TAURI__ && window.__TAURI__.core) {
      window.__TAURI__.core.invoke('md_render', { src: text })
        .then(r => done(r && r.html))
        .catch(fail);
    } else {
      invoke('md_render', { text }).then(r => done(r && r.html)).catch(fail);
    }
  },

  reset() {
    this.seq++;
    clearTimeout(this.timer);
    $('input-preview').innerHTML = '';
    $('input-preview').style.display = 'none';
  }
};

$('input').addEventListener('input', () => {
  $('btn-send').disabled = !$('input').value.trim() || !S.active;
  inputMd.sync();
});

async function send() {
  const text = $('input').value.trim();
  if (!text || !S.active) return;
  try {
    const dept = (S.departments || []).find(d => d.id === S.active && d.kind === 0);
    if (dept) await invoke('send_notice', { deptId: S.active, content: text });
    else await invoke('send_message', { convId: S.active, content: text });
    $('input').value = '';
    $('btn-send').disabled = true;
    inputMd.reset();   // 发送后回复单窗口（清空预览）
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

/* 会话不再手动新建：点通讯录成员即"我和他聊"。
   私聊载体（两人部门）由A11服务 create_conversation 自动复用/创建，
   前端只在 startChatWith 里按人调用，不提供勾选建群入口。 */
