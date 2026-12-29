/* ============================================================
   工作台布局 — 类微信三列（工具列 / 面板列 / 对话列）
   职责：工具切换、聊天图标未读红点与新消息指引、企业通讯录
         （部门树 / 折叠 / 隐藏开关 / 资料卡 / 角色修改）、
         流程 / 计划占位视图的接线。
   聊天本身的渲染与交互仍由 chat.js 负责，本文件不重复实现。
   ============================================================ */

/* A11 图标配置菜单：界面配置持久化在本机 localStorage，不上传服务器、不随登录人变化 */
/* IT 资源锚点：与服务器 RESOURCE_ID_IT 同值。服务器 Ready.read_resources
   只对 IT 资源拥有人 / block_readers 读者下发这一锚点，是入口可见性的唯一真源。 */
const RESOURCE_ID_IT = 562949953421316;

const A11_UI_CFG_KEY = 'a11_ui_cfg';
const A11_UI_CFG_DEFAULT = {
  railPinned: false,
  showContacts: true,
  tools: { contacts: true, flow: true, plan: true, hr: true, it: true, doc: true, llm: true }
};

const Workbench = {
  tool: 'contacts',
  pending: false,   // 在别的工具页收到新消息，等用户点「聊天」时指引过去
  lastConv: null,   // 最近一条新消息所属会话
  lastContact: null,
  collapsed: new Set(),  // 折叠的部门 id；空集合 = 部门树默认全部展开
  hidden: false,         // 通讯录整体隐藏；false = 默认显示
  uiCfg: JSON.parse(JSON.stringify(A11_UI_CFG_DEFAULT)),

  // 聊天与通讯录合一：唯一入口 contacts。
  // 第二列固定通讯录；第三列默认聊天区(view-chat)，资料卡/身份证为临时视图(view-contacts)。
  // IT 与 HR 都是独立插件：各自有面板(view-it / view-hr)，图标走 plugin_icon 从资源目录读。
  PANELS: { contacts: 'panel-contacts', flow: 'panel-flow', plan: 'panel-plan', hr: 'panel-hr', it: 'panel-it', doc: 'panel-doc', llm: 'panel-llm' },
  VIEWS:  { contacts: 'view-chat', flow: 'view-flow', plan: 'view-plan', hr: 'view-hr', it: 'view-it', doc: 'view-doc', llm: 'view-llm' },
  UNGROUPED: '__ungrouped__',

  init() {
    document.querySelectorAll('.rail-btn[data-tool]').forEach(btn => {
      btn.onclick = () => this.switchTool(btn.dataset.tool);
    });

    // 通讯录列表用事件委托：部门标题折叠、成员单击进聊天、右击看资料卡。
    // 列表会被重绘，委托比逐项绑定更可靠。
    const ul = $('user-list');
    if (ul) {
      ul.addEventListener('click', e => {
        const label = e.target.closest('[data-toggle]');
        if (label) { this.toggleDir(label.dataset.toggle); return; }
        if (e.target.closest('button')) return;
        const item = e.target.closest('.list-item[data-uid]');
        if (item) this.startChatWith(item.dataset.uid);
      });
      // 右击成员 → 属性窗口（资料卡）；屏蔽浏览器默认右键菜单。
      ul.addEventListener('contextmenu', e => {
        const item = e.target.closest('.list-item[data-uid]');
        if (!item) return;
        e.preventDefault();
        this.showContact(item.dataset.uid);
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
    // IT 面板：刷新待确认设备列表
    const itRefresh = $('it-refresh');
    if (itRefresh) itRefresh.onclick = () => {
      if (typeof ItPanel !== 'undefined') ItPanel.refreshList();
    };
    const itAll = $('it-all-devices');
    if (itAll) itAll.onclick = () => {
      if (typeof ItPanel !== 'undefined') ItPanel.showAll();
    };
    const itSync = $('it-sync');
    if (itSync) itSync.onclick = () => {
      if (typeof syncItContent === 'function') syncItContent();
    };
    this.initRailAutoHide();
    this.initA11Menu();
    this.switchTool('contacts');
    this.applyUiCfg();
  },

  /** 工具条自动隐藏：鼠标靠左进入热区展开，移开且无焦点时收起。 */
  initRailAutoHide() {
    const rail = document.querySelector('.rail');
    const hot = $('rail-hotzone');
    const layout = document.querySelector('.layout');
    if (!rail || !hot || !layout) return;
    let timer = null;
    const show = () => {
      clearTimeout(timer);
      rail.classList.add('open');
      layout.classList.add('rail-open');
    };
    const hide = () => {
      clearTimeout(timer);
      timer = setTimeout(() => {
        if (this.uiCfg.railPinned) return;
        if (rail.matches(':hover') || hot.matches(':hover') || rail.contains(document.activeElement)) return;
        const menu = $('a11-menu');
        if (menu && menu.style.display !== 'none') return; // 配置菜单展开时工具列不收起
        rail.classList.remove('open');
        layout.classList.remove('rail-open');
      }, 160);
    };
    hot.addEventListener('mouseenter', show);
    rail.addEventListener('mouseenter', show);
    hot.addEventListener('mouseleave', hide);
    rail.addEventListener('mouseleave', hide);
  },

  /* ---------- A11 图标配置菜单（界面配置存本机，不上传服务器） ---------- */
  loadUiCfg() {
    try {
      const raw = JSON.parse(localStorage.getItem(A11_UI_CFG_KEY) || '{}');
      const cfg = JSON.parse(JSON.stringify(A11_UI_CFG_DEFAULT));
      if (typeof raw.railPinned === 'boolean') cfg.railPinned = raw.railPinned;
      if (typeof raw.showContacts === 'boolean') cfg.showContacts = raw.showContacts;
      if (raw.tools && typeof raw.tools === 'object') {
        for (const k of Object.keys(cfg.tools)) {
          if (k !== 'contacts' && typeof raw.tools[k] === 'boolean') cfg.tools[k] = raw.tools[k];
        }
      }
      return cfg;
    } catch (e) {
      return JSON.parse(JSON.stringify(A11_UI_CFG_DEFAULT));
    }
  },

  saveUiCfg() {
    try { localStorage.setItem(A11_UI_CFG_KEY, JSON.stringify(this.uiCfg)); } catch (e) {}
  },

  /** 工具入口的展示权：仅 IT 按钮按登录人可读资源过滤。
      隐藏只是 UX（让用户只看到自己能用的入口），服务器仍逐命令鉴权，
      不因界面隐藏而放宽任何读写权限。本地 UI 配置只是「愿不愿显示」，
      不能越过这一步把没权限的按钮打开。 */
  toolAllowed(tool) {
    if (tool === 'it' && typeof scopeAllowed === 'function') {
      return scopeAllowed(RESOURCE_ID_IT);
    }
    return true;
  },

  applyUiCfg() {
    const cfg = this.uiCfg;
    const layout = document.querySelector('.layout');
    if (layout) layout.classList.toggle('rail-pinned', !!cfg.railPinned);
    document.querySelectorAll('.rail-btn[data-tool]').forEach(btn => {
      const t = btn.dataset.tool;
      const allowed = this.toolAllowed(t);
      const show = allowed && (t === 'contacts' ? true : cfg.tools[t] !== false);
      btn.style.display = show ? '' : 'none';
      const cb = document.querySelector(`#a11-menu [data-tool-cfg="${t}"]`);
      if (cb) {
        cb.checked = show;
        cb.disabled = !allowed;
        const row = cb.closest('.a11-menu-item');
        if (row) row.style.display = allowed ? '' : 'none';
      }
    });
    const pinCb = document.querySelector('#a11-menu [data-cfg="railPinned"]');
    if (pinCb) pinCb.checked = !!cfg.railPinned;
    const contactsCb = document.querySelector('#a11-menu [data-cfg="showContacts"]');
    if (contactsCb) contactsCb.checked = !!cfg.showContacts;
    this.hidden = !cfg.showContacts;
    this.renderContacts();
    if (!this.toolAllowed(this.tool) || (!cfg.tools[this.tool] && this.tool !== 'contacts')) {
      this.switchTool('contacts');
    }
    const target = $('a11-menu-target');
    if (target && typeof apiTarget === 'function') target.textContent = apiTarget().replace(/^https?:\/\//, '');
  },

  /** 工具列顶部 A11 图标 = 配置菜单按钮 */
  initA11Menu() {
    const btn = $('btn-a11-menu');
    const menu = $('a11-menu');
    if (!btn || !menu) return;
    this.uiCfg = this.loadUiCfg();

    const closeMenu = () => {
      menu.style.display = 'none';
      btn.setAttribute('aria-expanded', 'false');
    };
    const openMenu = () => {
      menu.style.display = 'block';
      btn.setAttribute('aria-expanded', 'true');
      const rail = document.querySelector('.rail');
      const layout = document.querySelector('.layout');
      if (rail) rail.classList.add('open');
      if (layout) layout.classList.add('rail-open');
      const target = $('a11-menu-target');
      if (target && typeof apiTarget === 'function') target.textContent = apiTarget().replace(/^https?:\/\//, '');
    };
    btn.onclick = () => {
      if (menu.style.display === 'none') openMenu(); else closeMenu();
    };
    document.addEventListener('mousedown', e => {
      if (menu.style.display === 'none') return;
      if (!menu.contains(e.target) && !btn.contains(e.target)) closeMenu();
    });
    document.addEventListener('keydown', e => {
      if (e.key === 'Escape' && menu.style.display !== 'none') closeMenu();
    });

    menu.querySelectorAll('input[data-cfg]').forEach(cb => {
      cb.onchange = () => {
        this.uiCfg[cb.dataset.cfg] = cb.checked;
        this.saveUiCfg();
        this.applyUiCfg();
      };
    });
    menu.querySelectorAll('input[data-tool-cfg]').forEach(cb => {
      if (cb.disabled) return;
      cb.onchange = () => {
        this.uiCfg.tools[cb.dataset.toolCfg] = cb.checked;
        this.saveUiCfg();
        this.applyUiCfg();
      };
    });

    const act = (id, fn) => {
      const el = $(id);
      if (el) el.onclick = () => { closeMenu(); fn(); };
    };
    act('menu-settings', () => {
      // 桌面端走独立设置窗；浏览器访问则打开本页设置弹窗
      if (typeof INTERNAL !== 'undefined' && INTERNAL && window.__TAURI__) {
        window.__TAURI__.core.invoke('open_settings').catch(e => toast(String(e), 'err'));
      } else {
        const mask = $('server-set-mask');
        const now = $('server-set-now');
        const input = $('server-set-input');
        if (now) now.textContent = typeof apiTarget === 'function' ? apiTarget() : '';
        if (input) input.value = typeof getApiBase === 'function' ? getApiBase() : '';
        if (mask) mask.style.display = 'flex';
      }
    });
    act('menu-device', () => { const b = $('btn-device'); if (b) b.click(); });
    act('menu-pwd', () => { const b = $('btn-change-pwd'); if (b) b.click(); });
    act('menu-logout', () => { const b = $('btn-logout'); if (b) b.click(); });

    const mask = $('server-set-mask');
    const hideMask = () => { if (mask) mask.style.display = 'none'; };
    const cancel = $('server-set-cancel');
    if (cancel) cancel.onclick = hideMask;
    const reset = $('server-set-reset');
    if (reset) reset.onclick = () => { setApiBase(''); location.reload(); };
    const ok = $('server-set-ok');
    if (ok) ok.onclick = () => {
      const v = $('server-set-input').value.trim();
      if (v && !/^https?:\/\//i.test(v)) { toast('请填写完整地址，如 http://127.0.0.1:42024', 'err'); return; }
      setApiBase(v);
      location.reload();
    };
    const input = $('server-set-input');
    if (input) input.onkeydown = e => { if (e.key === 'Enter') { e.preventDefault(); if (ok) ok.click(); } };
  },

  /** 每次登录（ready）后重置到默认工具（通讯录）、默认展开，界面配置仍按本机保留 */
  reset() {
    this.tool = 'contacts';
    this.pending = false;
    this.lastConv = null;
    this.lastContact = null;
    this.collapsed = new Set();
    this.hidden = false;
    this.renderContacts();
    this.switchTool('contacts');
    this.applyUiCfg();
  },

  /** 切换工具：面板列与公用对话列一起换。聊天已并入 contacts。 */
  switchTool(tool) {
    if (!this.PANELS[tool] || !this.toolAllowed(tool)) tool = 'contacts';
    this.tool = tool;
    S.tool = tool;

    // IT/HR 为单表单工具：收起全局面板列，原列 2 已在 view-it / view-hr 内嵌。
    const workspace = document.querySelector('.workspace');
    if (workspace) workspace.classList.toggle('single', tool === 'it' || tool === 'hr');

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
    // 资料卡/身份证是临时视图，切任何工具都先收起它（回聊天区由下方 VIEWS 循环负责）
    const infoView = $('view-contacts');
    if (infoView) infoView.style.display = 'none';

    // 用户主动点「通讯录」时才跳到最近来消息的会话，不打断正在看的流程/计划
    if (tool === 'contacts' && this.pending && this.lastConv) {
      const cid = this.lastConv;
      this.pending = false;
      this.lastConv = null;
      openConv(cid);
    }
    if (tool === 'contacts') {
      this.updateContactsCount();
      this.renderContacts();
    }
    if (tool === 'hr' && typeof HrPanel !== 'undefined') {
      HrPanel.onShow();
    }
    if (tool === 'it' && typeof ItPanel !== 'undefined') {
      ItPanel.onShow();
    }
    if (tool === 'doc' && typeof WebMd !== 'undefined') {
      WebMd.list();
    }
    if (tool === 'llm' && typeof LlmChat !== 'undefined') {
      LlmChat.onShow();
    }
    this.updateBadge();
  },

  /** A11服务推来新消息：不在通讯录(聊天)页时点亮红点并记录跳转目标 */
  onMessage(m) {
    if (this.tool === 'contacts') return;   // 已在聊天页，仅靠会话未读数提示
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

  /** 切到通讯录(聊天)并定位会话（通讯录成员单击 / 资料卡「发消息」用） */
  focusChat(cid) {
    this.pending = false;
    this.lastConv = null;
    this.switchTool('contacts');
    if (cid) openConv(cid);
  },

  updateBadge() {
    const el = $('rail-unread');
    if (!el) return;
    const n = Object.values(S.unread || {}).reduce((a, b) => a + (b || 0), 0);
    let text = n > 0 ? (n > 99 ? '99+' : String(n)) : (this.pending ? '•' : '');
    if (this.tool === 'contacts' && !this.pending && n === 0) text = '';
    el.textContent = text;
    el.style.display = text ? 'block' : 'none';
  },

  updateContactsCount() {
    const el = $('contacts-count');
    if (el) el.textContent = (S.users && S.users.length) ? `共 ${S.users.length} 人` : '';
  },

  /* ---------- 企业通讯录：部门树 ---------- */

  /** 由 departments(parent_id 主父) + members(主部门) + extra_members(兼任) 构建树；
   *  kind=1 为会话部门，不进组织树；主部门为 0 部门根符号（含 PANGU）的用户留在 root.members。 */
  buildDeptTree(users) {
    const root = { dirs: new Map(), members: [] };
    // 仅组织部门参与通讯录树；会话（群/私聊）另走 conversations_snapshot。
    const depts = (S.departments || []).filter(d => (d.kind || 0) === 0);
    const byId = new Map();
    for (const d of depts) {
      byId.set(d.id, { id: d.id, name: d.name, dirs: new Map(), members: [], extras: [] });
    }
    for (const d of depts) {
      const node = byId.get(d.id);
      const parent = byId.get(d.parent_id);
      // 根节点 parent_id 为 Department kind(0x0004) 高位 id（0 部门根符号，不进库）；裸 '0' 兼容旧库。
      if (parent && d.parent_id !== DEPT_ROOT_ID && d.parent_id !== '0') {
        parent.dirs.set(d.id, node);
      } else {
        root.dirs.set(d.id, node);
      }
    }
    const userMap = new Map((users || []).map(u => [u.id, u]));
    const assigned = new Set();
    for (const d of depts) {
      const node = byId.get(d.id);
      for (const uid of d.members || []) {
        const u = userMap.get(uid);
        if (u) { node.members.push(u); assigned.add(uid); }
      }
    }
    // 兼任成员：显示在兼任部门下，不计入主部门归属（不参与 root.members 兜底）。
    for (const d of depts) {
      const node = byId.get(d.id);
      for (const uid of d.extra_members || []) {
        const u = userMap.get(uid);
        if (u && !assigned.has(uid)) node.extras.push(u);
      }
    }
    for (const u of users || []) if (!assigned.has(u.id)) root.members.push(u);
    return root;
  },

  /** 用户所属部门的完整路径（主部门沿 parent_id 上溯，兼任部门用 "；" 分隔附后） */
  deptPathOf(uid) {
    const depts = (S.departments || []).filter(d => (d.kind || 0) === 0);
    const byId = new Map(depts.map(d => [d.id, d]));
    const paths = [];
    for (const d of depts) {
      const isPrimary = (d.members || []).includes(uid);
      const isExtra = (d.extra_members || []).includes(uid);
      if (!isPrimary && !isExtra) continue;
      const parts = [d.name];
      let cur = d;
      const seen = new Set([d.id]);
      while (cur && cur.parent_id && cur.parent_id !== DEPT_ROOT_ID && cur.parent_id !== '0' && !seen.has(cur.parent_id)) {
        cur = byId.get(cur.parent_id);
        if (!cur) break;
        seen.add(cur.id);
        parts.unshift(cur.name);
      }
      paths.push(parts.join(' / ') + (isExtra && !isPrimary ? '（兼任）' : ''));
    }
    return paths.join('；');
  },

  /** 部门总人数（含所有子部门及兼任成员） */
  countNode(node) {
    let n = node.members.length + (node.extras || []).length;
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
    // 身份证查阅 / 单人录入入口：全员可见（权限一致，写权即改权）
    const idc = $('btn-idcards');
    if (idc) idc.style.display = '';
    const enrollBtn = $('btn-enroll');
    if (enrollBtn) enrollBtn.style.display = '';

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
    for (const [id, child] of tree.dirs) {
      html += this.renderDirNode(child.name, child, id);
    }
    box.innerHTML = html ||
      '<div style="padding:24px;text-align:center;color:var(--muted);font-size:12px">暂无成员</div>';
  },

  /** 递归渲染一个部门节点；折叠键用部门 id，同名部门不冲突 */
  renderDirNode(name, node, id) {
    const body = this.renderMembers(node.members) +
      this.renderMembers(node.extras || [], '兼任') +
      [...node.dirs].map(([cid, c]) => this.renderDirNode(c.name, c, cid)).join('');
    return this.dirHtml(name, this.countNode(node), body, id);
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

  renderMembers(list, tag) {
    return list.map(u => this.renderMember(u, tag)).join('');
  },

  /** 成员条目：显示真实姓名与在线状态（无角色概念）；tag="兼任" 表示非主部门归属 */
  renderMember(u, tag) {
    const me = u.id === S.me.id;
    return `<div class="list-item tree-member" data-uid="${esc(u.id)}" title="单击进入聊天，右击查看资料">
      <div class="avatar">${esc(initial(displayName(u)))}</div>
      <div class="li-main">
        <div class="li-title">${esc(displayName(u))}${me ? '（我）' : ''}</div>
        <div class="li-sub">${u.online ? '在线' : '离线'}${tag ? ' · ' + esc(tag) : ''}</div>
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

  /** 显示第三列临时视图（资料卡/身份证）：收起聊天区，亮出通讯录说明区 */
  showInfoView() {
    const chat = $('view-chat');
    const info = $('view-contacts');
    if (chat) chat.style.display = 'none';
    if (info) info.style.display = 'flex';
  },

  /* ---------- 个人属性窗口（资料卡） ---------- */
  showContact(uid) {
    if (!S.me) return;
    const u = S.users.find(x => x.id === uid);
    if (!u) return;
    this.showInfoView();
    this.lastContact = uid;
    const dept = this.deptPathOf(uid).replace(/\s*\/\s*/g, ' › ') || '未分配部门';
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
        </div>
        <div class="cc-actions">
          ${u.id === S.me.id ? '' : '<button class="btn btn-primary" id="contact-send" type="button">发消息</button>'}
        </div>
      </div>`;
    const numRow = $('cc-number');
    if (numRow) numRow.onclick = () => this.copyNumber(u.id);
    const send = $('contact-send');
    if (send) send.onclick = () => this.startChatWith(uid);
  },

  /* ---------- 身份证查阅（仅 admin / hr；独立敏感资源，查阅写审计） ---------- */
  async showIdCards() {
    this.showInfoView();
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

  /** 找已有私聊 → 打开；没有则复用A11服务「单人私聊自动复用」能力新建 */
  async startChatWith(uid) {
    const mine = S.me && S.me.id;
    const exists = S.convs.find(c => c.members && c.members.length === 2
      && c.members.includes(uid) && c.members.includes(mine));
    if (exists) { this.focusChat(exists.id); return; }
    try {
      // create_conversation 由A11服务 send_to 广播 conversation_created，
      // app.js 的 handleEvent 会自动 openConv。
      // 聊天已并入通讯录：只需收起可能正显示的资料卡，回到聊天视图。
      this.pending = false;
      this.lastConv = null;
      this.switchTool('contacts');
      await invoke('create_conversation', { memberIds: [uid], name: '' });
    } catch (e) {
      toast(e, 'err');
    }
  }
};

window.Workbench = Workbench;
Workbench.init();
