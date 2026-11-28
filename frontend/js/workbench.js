/* ============================================================
   工作台布局 — 类微信三列（工具列 / 面板列 / 对话列）
   职责：工具切换、聊天图标未读红点与新消息指引、企业通讯录
         （部门树 / 折叠 / 隐藏开关 / 资料卡 / 角色修改）、
         流程 / 计划占位视图的接线。
   聊天本身的渲染与交互仍由 chat.js 负责，本文件不重复实现。
   ============================================================ */

const Workbench = {
  tool: 'chat',
  pending: false,   // 在别的工具页收到新消息，等用户点「聊天」时指引过去
  lastConv: null,   // 最近一条新消息所属会话
  lastContact: null,
  collapsed: new Set(),  // 折叠的部门路径；空集合 = 部门树默认全部展开
  hidden: false,         // 通讯录整体隐藏；false = 默认显示

  PANELS: { chat: 'panel-chat', contacts: 'panel-contacts', flow: 'panel-flow', plan: 'panel-plan' },
  VIEWS:  { chat: 'view-chat',  contacts: 'view-contacts',  flow: 'view-flow',  plan: 'view-plan' },
  UNGROUPED: '__ungrouped__',

  init() {
    document.querySelectorAll('.rail-btn[data-tool]').forEach(btn => {
      btn.onclick = () => this.switchTool(btn.dataset.tool);
    });

    // 通讯录列表用事件委托：部门标题折叠、成员条目打开资料卡。
    // 列表会被重绘，委托比逐项绑定更可靠。
    const ul = $('user-list');
    if (ul) {
      ul.addEventListener('click', e => {
        const label = e.target.closest('[data-toggle]');
        if (label) { this.toggleDir(label.dataset.toggle); return; }
        if (e.target.closest('button')) return;
        const item = e.target.closest('.list-item[data-uid]');
        if (item) this.showContact(item.dataset.uid);
      });
    }
    const toggle = $('btn-toggle-contacts');
    if (toggle) toggle.onclick = () => this.toggleHidden();
    const idcBtn = $('btn-idcards');
    if (idcBtn) idcBtn.onclick = () => this.showIdCards();
    const enrollBtn = $('btn-enroll');
    if (enrollBtn) enrollBtn.onclick = () => {
      if (typeof showEnrollView === 'function') showEnrollView();
    };
    this.switchTool('chat');
  },

  /** 每次登录（ready）后重置到默认工具、默认展开、默认显示 */
  reset() {
    this.tool = 'chat';
    this.pending = false;
    this.lastConv = null;
    this.lastContact = null;
    this.collapsed = new Set();
    this.hidden = false;
    this.renderContacts();
    this.switchTool('chat');
  },

  /** 切换工具：面板列与公用对话列一起换，聊天能力保持原样 */
  switchTool(tool) {
    if (!this.PANELS[tool]) tool = 'chat';
    this.tool = tool;
    S.tool = tool;

    document.querySelectorAll('.rail-btn[data-tool]').forEach(b => {
      b.classList.toggle('active', b.dataset.tool === tool);
    });
    for (const [k, id] of Object.entries(this.PANELS)) {
      const el = $(id);
      if (el) el.style.display = k === tool ? 'flex' : 'none';
    }
    for (const [k, id] of Object.entries(this.VIEWS)) {
      const el = $(id);
      if (el) el.style.display = k === tool ? 'flex' : 'none';
    }

    // 用户主动点「聊天」时才跳到最近来消息的会话，不打断正在看的流程/计划
    if (tool === 'chat' && this.pending && this.lastConv) {
      const cid = this.lastConv;
      this.pending = false;
      this.lastConv = null;
      openConv(cid);
    }
    if (tool === 'contacts') {
      this.updateContactsCount();
      this.renderContacts();
    }
    this.updateBadge();
  },

  /** 服务端推来新消息：只在非聊天工具页点亮红点并记录跳转目标 */
  onMessage(m) {
    if (this.tool === 'chat') return;   // 已在聊天页，仅靠会话列表未读数提示
    this.pending = true;
    this.lastConv = m.conv_id;
    this.updateBadge();
  },

  /** 用户主动打开某会话后清掉「指引」状态 */
  afterOpen() {
    if (this.pending || this.lastConv) {
      this.pending = false;
      this.lastConv = null;
      this.updateBadge();
    }
  },

  /** 主动切到聊天并定位会话（通讯录「发消息」用） */
  focusChat(cid) {
    this.pending = false;
    this.lastConv = null;
    this.switchTool('chat');
    if (cid) openConv(cid);
  },

  updateBadge() {
    const el = $('rail-unread');
    if (!el) return;
    const n = Object.values(S.unread || {}).reduce((a, b) => a + (b || 0), 0);
    let text = n > 0 ? (n > 99 ? '99+' : String(n)) : (this.pending ? '•' : '');
    if (this.tool === 'chat' && !this.pending && n === 0) text = '';
    el.textContent = text;
    el.style.display = text ? 'block' : 'none';
  },

  updateContactsCount() {
    const el = $('contacts-count');
    if (el) el.textContent = (S.users && S.users.length) ? `共 ${S.users.length} 人` : '';
  },

  /* ---------- 企业通讯录：部门树 ---------- */

  /** 按 dept（" / " 分隔多级）构建嵌套树；无部门用户留在 root.members */
  buildDeptTree(users) {
    const root = { dirs: new Map(), members: [] };
    for (const u of users || []) {
      const parts = String(u.dept || '')
        .split(/\s*\/\s*/)
        .map(s => s.trim())
        .filter(Boolean);
      let node = root;
      for (const p of parts) {
        if (!node.dirs.has(p)) node.dirs.set(p, { dirs: new Map(), members: [] });
        node = node.dirs.get(p);
      }
      node.members.push(u);
    }
    return root;
  },

  /** 部门总人数（含所有子部门） */
  countNode(node) {
    let n = node.members.length;
    for (const child of node.dirs.values()) n += this.countNode(child);
    return n;
  },

  /** 渲染整个通讯录（隐藏开关与树共用此入口） */
  renderContacts() {
    const box = $('user-list');
    if (!box || !S.me) return;
    this.updateContactsCount();
    const btn = $('btn-toggle-contacts');
    if (btn) btn.textContent = this.hidden ? '显示通讯录' : '隐藏通讯录';
    // 身份证查阅入口：仅 admin / hr 可见（服务端二次校验 + 审计）
    const idc = $('btn-idcards');
    if (idc) idc.style.display = (S.me.role === 'admin' || S.me.role === 'hr') ? '' : 'none';
    // 单人录入入口：仅 admin 可见（花名册批量导入只属于 pangu 工具）
    const enrollBtn = $('btn-enroll');
    if (enrollBtn) enrollBtn.style.display = S.me.role === 'admin' ? '' : 'none';

    if (this.hidden) {
      box.innerHTML = `<div class="contacts-hidden">
          <div class="ch-ico">◌</div>
          <p>通讯录已隐藏</p>
          <button class="btn-link" id="btn-show-contacts" type="button">取消隐藏，显示通讯录</button>
        </div>`;
      const s = $('btn-show-contacts');
      if (s) s.onclick = () => this.toggleHidden();
      return;
    }

    const tree = this.buildDeptTree(S.users);
    let html = '';
    if (tree.members.length) {
      html += this.dirHtml('未分组', tree.members.length,
        this.renderMembers(tree.members), this.UNGROUPED);
    }
    for (const [name, child] of tree.dirs) {
      html += this.renderDirNode(name, child, '');
    }
    box.innerHTML = html ||
      '<div style="padding:24px;text-align:center;color:var(--muted);font-size:12px">暂无成员</div>';
  },

  /** 递归渲染一个部门节点 */
  renderDirNode(name, node, parentPath) {
    const path = parentPath ? parentPath + ' / ' + name : name;
    const body = this.renderMembers(node.members) +
      [...node.dirs].map(([n, c]) => this.renderDirNode(n, c, path)).join('');
    return this.dirHtml(name, this.countNode(node), body, path);
  },

  dirHtml(name, count, body, path) {
    const collapsed = this.collapsed.has(path);
    return `<div class="tree-node ${collapsed ? 'collapsed' : ''}" data-path="${esc(path)}">
      <div class="tree-label" data-toggle="${esc(path)}" title="点击${collapsed ? '展开' : '折叠'}该部门">
        <span class="tree-caret">▾</span>
        <span class="tree-name">${esc(name)}</span>
        <span class="tree-count">${count}</span>
      </div>
      <div class="tree-children">${body}</div>
    </div>`;
  },

  renderMembers(list) {
    return list.map(u => this.renderMember(u)).join('');
  },

  /** 成员条目：显示真实姓名，不再放「设为管理员」按钮（已移到资料卡） */
  renderMember(u) {
    const me = u.id === S.me.id;
    return `<div class="list-item tree-member" data-uid="${esc(u.id)}" title="点击查看资料并发起会话">
      <div class="avatar">${esc(initial(displayName(u)))}</div>
      <div class="li-main">
        <div class="li-title">${esc(displayName(u))}${me ? '（我）' : ''}</div>
        <div class="li-sub">${u.role === 'admin' ? '管理员' : u.role === 'hr' ? '人事' : '普通用户'} · ${u.online ? '在线' : '离线'}</div>
      </div>
      <span class="dot ${u.online ? 'on' : ''}" title="${u.online ? '在线' : '离线'}"></span>
    </div>`;
  },

  /** 折叠 / 展开部门（状态保存在 collapsed，重绘不丢） */
  toggleDir(path) {
    if (!path) return;
    if (this.collapsed.has(path)) this.collapsed.delete(path);
    else this.collapsed.add(path);
    this.renderContacts();
  },

  /** 隐藏 / 取消隐藏整棵通讯录（默认显示，刷新后复位） */
  toggleHidden() {
    this.hidden = !this.hidden;
    this.renderContacts();
    toast(this.hidden ? '通讯录已隐藏' : '通讯录已显示', 'ok');
  },

  /* ---------- 号码显示：4 位一组（与登录页同一套分段记忆规则） ---------- */
  groupNumber(id) {
    const d = String(id).replace(/\D/g, '');
    return d.length <= 4 ? d : d.replace(/(\d{4})(?=\d)/g, '$1 ');
  },

  /** 复制工号（纯数字，供粘贴登录） */
  async copyNumber(id) {
    try {
      await navigator.clipboard.writeText(String(id));
      toast(`工号 ${this.groupNumber(id)} 已复制`, 'ok');
    } catch (e) { toast('复制失败，请手动选择复制', 'err'); }
  },

  /* ---------- 个人属性窗口（资料卡） ---------- */
  showContact(uid) {
    if (!S.me) return;
    const u = S.users.find(x => x.id === uid);
    if (!u) return;
    this.lastContact = uid;
    const roleLabel = r => r === 'admin' ? '管理员' : r === 'hr' ? '人事' : '普通用户';
    // 角色阶梯：普通用户 → 管理员 → 人事 → 普通用户（仅管理员可改）
    const ROLE_NEXT = { user: ['admin', '设为管理员'], admin: ['hr', '设为人事'], hr: ['user', '降为用户'] };
    const canRole = S.me.role === 'admin' && u.id !== S.me.id;
    const dept = String(u.dept || '').replace(/\s*\/\s*/g, ' › ') || '未分配部门';
    const numStr = this.groupNumber(u.id);
    $('view-contacts').innerHTML = `
      <div class="contact-card">
        <div class="avatar">${esc(initial(displayName(u)))}</div>
        <h2>${esc(displayName(u))}${u.id === S.me.id ? '（我）' : ''}</h2>
        <div class="cc-sub">企业通讯录成员 · ${u.online ? '在线' : '离线'}</div>
        <div class="cc-attrs">
          <div><span>姓名</span><b>${esc(u.name || '—')}</b></div>
          <div><span>部门</span><b>${esc(dept)}</b></div>
          <div class="cc-number" id="cc-number" title="点击复制工号（纯数字）"><span>工号</span><b>${esc(numStr)}</b></div>
          <div><span>手机号</span><b>${esc(u.phone || '—')}</b></div>
          <div><span>企业邮箱</span><b>${esc(u.email || '—')}</b></div>
          <div><span>角色</span><b>${roleLabel(u.role)}</b></div>
        </div>
        <div class="cc-actions">
          ${canRole ? `<button class="btn btn-ghost" id="contact-role" type="button">${ROLE_NEXT[u.role] ? ROLE_NEXT[u.role][1] : ''}</button>` : ''}
          ${u.id === S.me.id ? '' : '<button class="btn btn-primary" id="contact-send" type="button">发消息</button>'}
        </div>
      </div>`;
    const numRow = $('cc-number');
    if (numRow) numRow.onclick = () => this.copyNumber(u.id);
    const send = $('contact-send');
    if (send) send.onclick = () => this.startChatWith(uid);
    const roleBtn = $('contact-role');
    if (roleBtn) roleBtn.onclick = async () => {
      const [next] = ROLE_NEXT[u.role] || [''];
      const DONE = { admin: '已设为管理员', hr: '已设为人事', user: '已降为普通用户' };
      try {
        await invoke('set_role', { userId: uid, role: next });
        u.role = next;   // 立即刷新资料卡；服务端 broadcast_users 随后覆盖 S.users
        this.showContact(uid);
        this.renderContacts();
        toast(DONE[next] || '角色已更新', 'ok');
      } catch (e) { toast(e, 'err'); }
    };
  },

  /* ---------- 身份证查阅（仅 admin / hr；独立敏感资源，查阅写审计） ---------- */
  async showIdCards() {
    const view = $('view-contacts');
    view.innerHTML = '<div class="contact-card"><h2>身份证查询</h2><div id="idcard-body">加载中…</div></div>';
    try {
      const rs = await invoke('id_card_query', {});
      const ev = rs.find(r => r.items);
      const items = ev ? ev.items : [];
      $('idcard-body').innerHTML = items.length
        ? `<table class="idcard-table"><thead><tr><th>姓名</th><th>工号</th><th>身份证号</th></tr></thead><tbody>
           ${items.map(it => `<tr><td>${esc(it.name || '—')}</td><td>${esc(this.groupNumber(it.id))}</td><td>${esc(it.card)}</td></tr>`).join('')}
           </tbody></table>
           <p class="cc-note">共 ${items.length} 条 · 仅限管理员 / 人事查阅，每次查阅均写入审计日志</p>`
        : '<p class="cc-note">库中暂无身份证记录（由 pangu 导入花名册或管理员单人录入时写入）</p>';
    } catch (e) {
      $('idcard-body').innerHTML = `<p class="cc-note">${esc(String(e))}</p>`;
    }
  },

  /** 找已有私聊 → 打开；没有则复用服务端「单人私聊自动复用」能力新建 */
  async startChatWith(uid) {
    const mine = S.me && S.me.id;
    const exists = S.convs.find(c => c.members && c.members.length === 2
      && c.members.includes(uid) && c.members.includes(mine));
    if (exists) { this.focusChat(exists.id); return; }
    try {
      // create_conversation 由服务端 send_to 广播 conversation_created，
      // app.js 的 handleEvent 会自动 openConv；这里只需先把对话列切回聊天。
      this.pending = false;
      this.lastConv = null;
      this.switchTool('chat');
      await invoke('create_conversation', { memberIds: [uid], name: '' });
    } catch (e) {
      toast(e, 'err');
    }
  }
};

window.Workbench = Workbench;
Workbench.init();
