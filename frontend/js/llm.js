/* ============================================================
   设备大模型聊天插件（工具列「大模型」）
   ------------------------------------------------------------
   双目标：
   - local：本机回环 127.0.0.1:8080（llm_chat），不经A11服务；
   - server：服务器定制大模型（锚点 5，llm_server_chat），经
     A11 SendMessage 走 chat_message 流程单，服务器按需拉起独立
     1.7B 实例（8081）并用回程签收闭环，服务器不建记忆库。
   两端记忆统一按发问人 + service_res_id 落客户端 a11_llm.db。
   ============================================================ */

// 服务器定制大模型固定资源锚点 5 = (0x0002 << 48) | 5；< 2^53，JS 安全整数
const SERVER_LLM_RES_ID = 562949953421317;

const LlmChat = {
  status: null,
  serverStatus: null,
  target: 'local',       // 'local' 本机回环 | 'server' 服务器定制大模型
  msgs: [],
  busy: false,
  mdSeq: 0,
  retryLeft: 0,
  retryTimer: null,
  scrollTop: null,       // 记住上次浏览位置；null 表示首次进入，默认看最新
  atBottom: true,
  scrollLockUntil: 0,    // 程序设置 scrollTop 后的短锁，忽略浏览器延迟派发的旧 scroll 事件
  devices: [],           // 设备通讯录（本机 IT 源库 it_list_devices）
  selectedDevice: null,
  collapsedDirs: new Set(),

  /** Markdown 输入预览：与聊天输入框同源（本地 md_render，防抖，有内容才显示） */
  inputMd: {
    seq: 0,
    timer: null,
    sync() {
      const pv = $('llm-input-preview');
      const input = $('llm-input');
      if (!pv || !input) return;
      if (!input.value.trim()) { this.reset(); return; }
      pv.style.display = '';
      clearTimeout(this.timer);
      this.timer = setTimeout(() => {
        const seq = ++this.seq;
        const src = input.value;
        if (window.__TAURI__ && window.__TAURI__.core) {
          window.__TAURI__.core.invoke('md_render', { src })
            .then(r => { if (seq === this.seq) pv.innerHTML = (r && r.html) || ''; })
            .catch(e => { if (seq === this.seq) pv.textContent = '预览失败：' + e; });
        }
      }, 180);
    },
    reset() {
      this.seq++;
      clearTimeout(this.timer);
      const pv = $('llm-input-preview');
      if (pv) { pv.innerHTML = ''; pv.style.display = 'none'; }
    }
  },

  async invoke(name, args = {}) {
    if (typeof INTERNAL === 'undefined' || !INTERNAL || !window.__TAURI__) {
      throw '设备大模型聊天仅在 A11 客户端内部页面可用';
    }
    return window.__TAURI__.core.invoke(name, args);
  },

  userId() {
    try { return Number((S && S.me && S.me.id) || 0); } catch (e) { return 0; }
  },

  nowText() {
    const d = new Date();
    const p = n => String(n).padStart(2, '0');
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
  },

  init() {
    const input = $('llm-input');
    const send = $('llm-send');
    if (input) {
      input.oninput = () => {
        if (send) send.disabled = this.busy || !input.value.trim();
        this.inputMd.sync();
      };
      input.onkeydown = e => {
        if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); this.send(); }
      };
    }
    if (send) send.onclick = () => this.send();
    const refresh = $('llm-refresh');
    if (refresh) refresh.onclick = () => { this.refresh(); this.loadDevices(); };
    // 设备通讯录事件委托：部门折叠 / 选中设备
    const devList = $('llm-device-list');
    if (devList) devList.addEventListener('click', e => {
      const label = e.target.closest('[data-toggle]');
      if (label) { this.toggleDir(label.dataset.toggle); return; }
      const entry = e.target.closest('.list-item[data-target]');
      if (entry) { this.selectTarget(entry.dataset.target); return; }
      const item = e.target.closest('.list-item[data-dev]');
      if (item) this.selectDevice(item.dataset.dev);
    });
    const box = $('llm-messages');
    if (box) {
      box.onscroll = () => {
        if (performance.now() < this.scrollLockUntil) return;
        this.scrollTop = box.scrollTop;
        this.atBottom = box.scrollHeight - box.scrollTop - box.clientHeight < 40;
      };
    }
    const top = $('llm-top');
    if (top) top.onclick = () => this.jump(false);
    const bottom = $('llm-bottom');
    if (bottom) bottom.onclick = () => this.jump(true);
  },

  /** 程序设定的滚动位置：同步写记忆并加短锁，防止延迟 scroll 事件回填旧值 */
  setScroll(target) {
    const box = $('llm-messages');
    if (!box) return;
    const max = Math.max(0, box.scrollHeight - box.clientHeight);
    const t = Math.min(Math.max(0, target), max);
    this.scrollLockUntil = performance.now() + 400;
    box.scrollTop = t;
    this.scrollTop = t;
    this.atBottom = max - t < 40;
  },

  /** 一键跳到最早 / 最新；位置同步写入记忆，切走再回来不丢 */
  jump(toBottom) {
    this.setScroll(toBottom ? Number.MAX_SAFE_INTEGER : 0);
  },

  /** 渲染后恢复浏览位置；toBottom 仅用于自己发出/刚收到回复时跟随最新 */
  applyScroll(toBottom) {
    const box = $('llm-messages');
    if (!box) return;
    const max = Math.max(0, box.scrollHeight - box.clientHeight);
    const target = toBottom ? max : (this.scrollTop == null ? max : this.scrollTop);
    this.setScroll(target);
  },

  scheduleRetry() {
    if (this.retryTimer || this.retryLeft <= 0) return;
    this.retryLeft -= 1;
    this.retryTimer = setTimeout(() => {
      this.retryTimer = null;
      if (this.status && this.status.state === 'ready') return;
      this.refresh();
    }, 2000);
  },

  clearRetry() {
    if (this.retryTimer) { clearTimeout(this.retryTimer); this.retryTimer = null; }
    this.retryLeft = 0;
  },

  async refresh() {
    try {
      this.status = await this.invoke('llm_status');
      if (this.status && this.status.state === 'ready') this.clearRetry();
      else this.scheduleRetry();
    } catch (e) {
      this.status = { state: 'unavailable', model_name: '—', endpoint: '—', hint: String(e) };
      this.scheduleRetry();
    }
    try {
      const ev = await this.invoke('llm_server_status');
      this.serverStatus = {
        state: ev && ev.state ? ev.state : 'unavailable',
        endpoint: (ev && ev.endpoint) || '',
        model_name: (ev && ev.model_name) || 'A11服务大模型',
        hint: (ev && ev.hint) || ''
      };
    } catch (e) {
      this.serverStatus = { state: 'unavailable', model_name: 'A11服务大模型', hint: String(e) };
    }
    this.renderStatus();
  },

  stateTextOf(s) {
    return s && s.state === 'ready' ? '就绪'
      : (s && s.state === 'stopped' ? '未启动（发消息自动拉起）' : '不可用');
  },

  renderStatus() {
    const s = this.status || {};
    const ss = this.serverStatus || {};
    const stateText = this.stateTextOf(s);
    const serverText = this.stateTextOf(ss);
    const detail = serverText === '不可用' && ss.hint ? ` · ${String(ss.hint).slice(0, 80)}` : '';
    this.renderDeviceTree();
    const meta = $('llm-meta');
    const dev = this.selectedDevice;
    if (meta) {
      if (this.target === 'server') {
        meta.textContent = `${ss.model_name || 'A11服务大模型'} · ${ss.endpoint || ''} · ${serverText}${detail} · A11流程单通道，记忆保存在本机`;
      } else if (dev) {
        meta.textContent = `${s.model_name || '设备大模型'} · 本机回环 · 通讯录设备：${dev.brand_model || dev.terminal_kind || dev.id}（${this.ownerName(dev.owner)}）`;
      } else {
        meta.textContent = `${s.model_name || '设备大模型'} · ${s.endpoint || ''} · ${stateText} · 本机回环，不经A11服务`;
      }
    }
    const title = $('llm-title');
    if (title) {
      const name = this.target === 'server'
        ? (ss.model_name || 'A11服务大模型')
        : (s.model_name || '设备大模型');
      title.textContent = `设备大模型聊天 · ${name}`;
    }
  },

  /** 切换本机 / 服务器定制大模型：各自独立记忆分区，切换即刷新历史 */
  async selectTarget(target) {
    if (target !== 'local' && target !== 'server') return;
    if (this.target === target) return;
    this.target = target;
    this.selectedDevice = null;
    this.scrollTop = null;
    this.renderDeviceTree();
    this.renderStatus();
    await this.loadHistory();
  },

  /** 读取本机 IT 源库设备，构建与聊天界面同构的树形设备通讯录 */
  async loadDevices() {
    try {
      const res = await this.invoke('it_list_devices');
      this.devices = (res && res.devices) || [];
    } catch (e) {
      this.devices = [];
    }
    this.renderDeviceTree();
  },

  ownerName(owner) {
    const id = String(owner || '');
    const u = (S.users || []).find(x => String(x.id) === id);
    return u ? displayName(u) : (id && id !== '0' ? id : '未分配');
  },

  toggleDir(path) {
    if (!path) return;
    if (this.collapsedDirs.has(path)) this.collapsedDirs.delete(path);
    else this.collapsedDirs.add(path);
    this.renderDeviceTree();
  },

  selectDevice(id) {
    const dev = this.devices.find(d => String(d.id) === String(id)) || null;
    this.selectedDevice = dev;
    this.target = 'local';   // 设备条目仅展示通讯录信息，聊天仍走本机推理
    this.renderDeviceTree();
    this.renderStatus();
  },

  /** 复用聊天通讯录的 .tree-node 样式，部门分组 → 设备条目 */
  dirHtml(name, count, body, path) {
    const collapsed = this.collapsedDirs.has(path);
    return `<div class="tree-node ${collapsed ? 'collapsed' : ''}" data-path="${esc(path)}">
      <div class="tree-label" data-toggle="${esc(path)}" title="点击${collapsed ? '展开' : '折叠'}">
        <span class="tree-caret">▾</span>
        <span class="tree-name">${esc(name)}</span>
        <span class="tree-count">${count}</span>
      </div>
      <div class="tree-children">${body}</div>
    </div>`;
  },

  deviceItemHtml(d) {
    const active = this.selectedDevice && String(this.selectedDevice.id) === String(d.id);
    const title = d.brand_model || d.terminal_kind || '未命名设备';
    const sub = `${this.ownerName(d.owner)} · ${d.terminal_kind || '设备'}${d.asset_no ? ' · ' + d.asset_no : ''}`;
    return `<div class="list-item tree-member${active ? ' active' : ''}" data-dev="${esc(d.id)}" title="点击查看设备信息（聊天仍走本机推理）">
      <div class="avatar">${esc(initial(title))}</div>
      <div class="li-main">
        <div class="li-title">${esc(title)}</div>
        <div class="li-sub">${esc(sub)}</div>
      </div>
      <span class="dot ${d.confirmed === '1' ? 'on' : ''}"></span>
    </div>`;
  },

  renderDeviceTree() {
    const list = $('llm-device-list');
    if (!list) return;
    const s = this.status || {};
    const stateText = s.state === 'ready' ? '就绪' : (s.state === 'stopped' ? '未启动' : '不可用');
    const devices = this.devices || [];
    const countEl = $('llm-device-count');
    if (countEl) countEl.textContent = devices.length ? `${devices.length} 台` : '';
    const ss = this.serverStatus || {};
    const serverStateText = this.stateTextOf(ss);
    const localActive = this.target === 'local' && !this.selectedDevice;
    const serverActive = this.target === 'server';
    // 顶部固定：本机大模型 / 服务器定制大模型两个独立入口（锚点 5，独立记忆分区）
    let html = `<div class="list-item${localActive ? ' active' : ''}" data-target="local">
      <div class="avatar">◈</div>
      <div class="li-main">
        <div class="li-title">本机大模型 · ${esc(s.model_name || '—')}</div>
        <div class="li-sub">${esc((s.endpoint || '—') + ' · ' + stateText)}</div>
      </div>
      <span class="dot ${s.state === 'ready' ? 'on' : ''}"></span>
    </div>
    <div class="list-item${serverActive ? ' active' : ''}" data-target="server" title="服务器定制大模型 · 走A11流程单，记忆保存在本机">
      <div class="avatar">▣</div>
      <div class="li-main">
        <div class="li-title">${esc(ss.model_name || 'A11服务大模型')}</div>
        <div class="li-sub">${esc((ss.endpoint || '—') + ' · ' + serverStateText)}</div>
      </div>
      <span class="dot ${ss.state === 'ready' ? 'on' : ''}"></span>
    </div>`;
    if (devices.length) {
      // 与聊天界面同一棵部门树：按责任人主部门把设备挂到对应部门节点下
      const tree = (typeof Workbench !== 'undefined' && Workbench.buildDeptTree)
        ? Workbench.buildDeptTree(S.users || []) : { dirs: new Map(), members: [] };
      const deptOf = new Map();
      for (const d of (S.departments || [])) {
        if ((d.kind || 0) !== 0) continue;
        for (const uid of (d.members || [])) deptOf.set(String(uid), d.id);
      }
      const byDept = new Map();
      for (const d of (S.departments || [])) if ((d.kind || 0) === 0) byDept.set(d.id, []);
      const ungrouped = [];
      for (const dev of devices) {
        const did = deptOf.get(String(dev.owner || ''));
        if (did && byDept.has(did)) byDept.get(did).push(dev);
        else ungrouped.push(dev);
      }
      const countSubtree = node => {
        let n = (byDept.get(node.__id) || []).length;
        for (const c of node.dirs.values()) n += countSubtree(c);
        return n;
      };
      const renderDept = (name, node, id) => {
        node.__id = id;
        const own = byDept.get(id) || [];
        const body = own.map(d => this.deviceItemHtml(d)).join('') +
          [...node.dirs].map(([cid, c]) => renderDept(c.name, c, cid)).join('');
        const count = countSubtree(node);
        return count ? this.dirHtml(name, count, body, 'dev-' + id) : '';
      };
      const body = ungrouped.map(d => this.deviceItemHtml(d)).join('') +
        [...tree.dirs].map(([id, child]) => renderDept(child.name, child, id)).join('');
      html += this.dirHtml('设备通讯录', devices.length, body, 'llm-devices');
    } else {
      html += '<div style="padding:14px 18px;color:var(--muted);font-size:12px">本机 IT 源库暂无设备</div>';
    }
    list.innerHTML = html;
  },

  async onShow() {
    this.clearRetry();
    this.retryLeft = 5;
    await this.refresh();
    await this.loadHistory();
    await this.loadDevices();
  },

  async loadHistory(toBottom = false) {
    try {
      const args = { userId: this.userId() };
      if (this.target === 'server') args.serviceResId = SERVER_LLM_RES_ID;
      this.msgs = await this.invoke('llm_history', args) || [];
      this.render(toBottom);
    } catch (e) {
      this.msgs = [];
      this.render(toBottom);
      toast(String(e), 'err');
    }
  },

  render(toBottom = false) {
    const box = $('llm-messages');
    if (!box) return;
    if (!this.msgs.length) {
      const hint = (this.status && this.status.hint) || '直接输入问题，与设备上的大模型对话（记忆保存在本机）';
      box.innerHTML = `<div class="empty"><div><div class="big">◈</div>${esc(hint)}</div></div>`;
      this.scrollTop = 0;
      return;
    }
    box.innerHTML = this.msgs.map(m => {
      const mine = m.role === 'user';
      const who = mine ? '我' : '◈';
      const aiName = this.target === 'server'
        ? ((this.serverStatus && this.serverStatus.model_name) || 'A11服务大模型')
        : ((this.status && this.status.model_name) || '设备大模型');
      const whoName = mine ? '我' : aiName;
      const time = (m.time_text || '').slice(11) || '';
      const pending = m.seq < 0;
      const id = pending ? '' : 'llm-' + m.seq;
      return `<div class="msg ${mine ? 'mine' : ''}${pending ? ' pending' : ''}">
        <div class="avatar">${esc(who)}</div>
        <div class="msg-body">
          <div class="msg-meta"><span class="msg-name">${esc(whoName)}</span><span class="msg-time">${esc(time)}</span></div>
          <div class="bubble md-msg"${pending ? '' : ` data-md="${esc(id)}"`}>${esc(m.content)}</div>
        </div>
      </div>`;
    }).join('');
    this.applyScroll(toBottom);
    this.renderMarkdown(toBottom);
  },

  renderMarkdown(toBottom = false) {
    const box = $('llm-messages');
    if (!box) return;
    const seq = ++this.mdSeq;
    const jobs = [];
    box.querySelectorAll('.md-msg[data-md]').forEach(el => {
      const src = el.textContent;
      if (window.__TAURI__ && window.__TAURI__.core) {
        jobs.push(window.__TAURI__.core.invoke('md_render', { src })
          .then(r => { if (seq === this.mdSeq && r && r.html) el.innerHTML = r.html; })
          .catch(() => {}));
      }
    });
    // Markdown 异步替换会改变高度，全部完成后再校一次位置；用户已手动滚动则不打扰
    if (jobs.length) Promise.all(jobs).then(() => {
      if (seq !== this.mdSeq) return;
      const cur = box.scrollTop;
      if (!toBottom && this.scrollTop != null && Math.abs(this.scrollTop - cur) > 2) return;
      this.applyScroll(toBottom);
    });
  },

  async send() {
    const input = $('llm-input');
    const send = $('llm-send');
    const text = input ? input.value.trim() : '';
    if (!text || this.busy) return;
    this.busy = true;
    if (send) { send.disabled = true; send.textContent = '思考中…'; }
    if (input) input.value = '';
    this.inputMd.reset();
    // 立即回显提问与思考占位，避免长推理期间界面看起来「没反应」
    this.msgs.push({ seq: -1, role: 'user', content: text, time_text: this.nowText() });
    this.msgs.push({ seq: -2, role: 'assistant', content: '正在思考…', time_text: '' });
    this.render(true);
    try {
      const cmd = this.target === 'server' ? 'llm_server_chat' : 'llm_chat';
      await this.invoke(cmd, { userId: this.userId(), content: text });
      await this.loadHistory(true);   // 以客户端本机记忆库为准，回显提问与完整回复
      await this.refresh();
    } catch (e) {
      toast(String(e), 'err');
      if (input) input.value = text;   // 失败回填原文，便于直接重试
      this.inputMd.sync();
      await this.loadHistory(true);
      await this.refresh();
    } finally {
      this.busy = false;
      if (send) { send.textContent = '发送'; send.disabled = !(input && input.value.trim()); }
      if (input) input.focus();
    }
  }
};

LlmChat.init();
