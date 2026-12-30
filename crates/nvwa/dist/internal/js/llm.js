/* ============================================================
   大模型界面（工具列「大模型」）= 人 ↔ 终端对话
   ------------------------------------------------------------
   大模型对话不是人对人聊天：通讯录只保留人对人会话与聊天记录，
   大模型记录仅在本界面呈现、按发问人与终端分区。

   - 服务端大模型（服务端所在设备 / 锚点 5 / 42023）：走服务器专用命令
     server_llm_chat / server_llm_history，与聊天同等权限，网页版与客户端同权；
     问答在服务端按「本人提问 + 紧随答复」成对留存，回程交默认终端签收。
   - 本机大模型（客户端回环 127.0.0.1:42123）：走 llm_chat / llm_history /
     llm_status，记忆按发问人 + service_res_id 落客户端 a11_llm.db，仅客户端可用。
   - 「设备」组仅内部逻辑：数据源为中心库 terminals.llm_option
     （list_llm_devices），显示所有安装了大模型的设备，只读、不进主通讯录。
   - 同机唯一性：客户端探测 127.0.0.1:42025（A11 服务管理口）可达即关闭
     本机大模型载入通道（state=yielded，安装保留、停用不卸载），引导改用
     本界面内的「A11服务大模型」；服务端关闭后自动恢复。
   ============================================================ */

const LLM_SERVER_HINT = '大模型＝人对终端对话：记录仅保存在本界面，不进通讯录（人对人）聊天记录';
const LLM_WEB_HINT = '大模型选项与聊天同等权限：可查看已安装大模型的设备，并在此与 A11服务大模型 对话；本机大模型仅 A11 客户端可用';

const LlmChat = {
  status: null,
  target: 'server',      // server = A11服务大模型（人↔服务端设备）；local = 本机大模型
  msgs: [],
  busy: false,
  mdSeq: 0,
  retryLeft: 0,
  retryTimer: null,
  scrollTop: null,       // 记住上次浏览位置；null 表示首次进入，默认看最新
  atBottom: true,
  scrollLockUntil: 0,    // 程序设置 scrollTop 后的短锁，忽略浏览器延迟派发的旧 scroll 事件
  devices: [],           // 已安装大模型的设备（中心库 llm_option，服务器下发）
  selectedDevice: null,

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

  webMode() {
    return typeof INTERNAL === 'undefined' || !INTERNAL || !window.__TAURI__;
  },

  async invoke(name, args = {}) {
    // 服务器命令：与聊天同权，网页版走 /api/cmd、客户端走 Rust 桥
    if (name === 'list_llm_devices' || name === 'server_llm_chat' || name === 'server_llm_history') {
      return invoke(name, args);
    }
    if (this.webMode()) {
      throw '本机大模型对话仅在 A11 客户端内部页面可用';
    }
    return window.__TAURI__.core.invoke(name, args);
  },

  userId() {
    try { return Number((S && S.me && S.me.id) || 0); } catch (e) { return 0; }
  },

  nowText() {
    const d = new Date();
    const p = n => String(n).padStart(2, '0');
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${d.getHours()}:${d.getMinutes()}:${d.getSeconds()}`;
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
    if (refresh) refresh.onclick = () => this.refresh();
    // 设备列表事件委托：对话对象切换 / 部门折叠 / 选中设备
    const devList = $('llm-device-list');
    if (devList) devList.addEventListener('click', e => {
      const target = e.target.closest('[data-llm-target]');
      if (target) { this.selectTarget(target.dataset.llmTarget); return; }
      const label = e.target.closest('[data-toggle]');
      if (label) { this.toggleDir(label.dataset.toggle); return; }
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
    if (this.webMode()) {
      this.status = { state: 'web', model_name: '—', endpoint: '网页版', hint: LLM_WEB_HINT };
      this.renderStatus();
      await this.loadDevices();
      return;
    }
    try {
      this.status = await this.invoke('llm_status');
      if (this.status && (this.status.state === 'ready' || this.status.state === 'yielded')) this.clearRetry();
      else this.scheduleRetry();
    } catch (e) {
      this.status = { state: 'unavailable', model_name: '—', endpoint: '—', hint: String(e) };
      this.scheduleRetry();
    }
    this.renderStatus();
    await this.loadDevices();
  },

  renderStatus() {
    const s = this.status || {};
    const yielded = s.state === 'yielded';
    const stateText = yielded ? '已避让' : (s.state === 'ready' ? '就绪' : (s.state === 'stopped' ? '未启动' : '不可用'));
    this.renderDeviceTree();
    const meta = $('llm-meta');
    const title = $('llm-title');
    const dev = this.selectedDevice;
    const devText = dev ? ` · 设备 ${dev.id}（拥有人：${dev.owner_name || this.ownerName(dev.owner)}，只读展示）` : '';
    if (this.target === 'server') {
      if (title) title.textContent = 'A11服务大模型';
      if (meta) meta.textContent = LLM_SERVER_HINT + devText;
      return;
    }
    if (title) title.textContent = yielded
      ? '本机大模型 · 已避让（安装保留）'
      : `本机大模型 · ${s.model_name || '设备大模型'}`;
    if (meta) {
      if (yielded) {
        meta.textContent = (s.hint || '本机 A11 服务在运行（42025 可达）：大模型载入通道已关闭（安装保留），请改用本界面的「A11服务大模型」对话') + devText;
      } else {
        meta.textContent = `${s.model_name || '设备大模型'} · ${s.endpoint || ''} · ${stateText} · 本机回环，不经A11服务${devText}`;
      }
    }
  },

  /** 读取中心库已配置大模型的设备（非 IT 源库）+ 同机避让策略，构建「设备」组 */
  async loadDevices() {
    try {
      const res = this.webMode()
        ? await this.invoke('list_llm_devices')
        : await this.invoke('llm_devices');
      this.devices = Array.isArray(res) ? res : ((res && res.devices) || []);
      if (res && typeof res.yielded === 'boolean') {
        const wasYielded = !!(this.status && this.status.state === 'yielded');
        if (res.yielded !== wasYielded) {
          this.status = Object.assign({}, this.status || {}, {
            state: res.yielded ? 'yielded' : 'stopped',
            hint: res.yielded
              ? '本机 A11 服务在运行（42025 可达）：大模型载入通道已关闭（安装保留），请改用本界面的「A11服务大模型」对话'
              : '',
          });
          if (res.yielded && this.target === 'local') this.target = 'server';
          if (res.yielded) this.clearRetry();
        }
      }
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
    // 折叠状态与主通讯录同一份，代码公用
    if (typeof Workbench !== 'undefined' && Workbench.collapsed) {
      if (Workbench.collapsed.has(path)) Workbench.collapsed.delete(path);
      else Workbench.collapsed.add(path);
    }
    this.renderDeviceTree();
  },

  selectDevice(id) {
    const dev = this.devices.find(d => String(d.id) === String(id)) || null;
    this.selectedDevice = dev;
    this.renderDeviceTree();
    this.renderStatus();
  },

  /** 切换本界面的对话对象（人↔服务端设备 / 人↔本机设备） */
  async selectTarget(t) {
    if (t !== 'server' && t !== 'local') return;
    if (t === 'local' && this.webMode()) {
      toast('本机大模型对话仅在 A11 客户端可用', 'err');
      return;
    }
    if (t === this.target) return;
    this.target = t;
    this.scrollTop = null;
    this.clearRetry();
    if (t === 'local') this.retryLeft = 5;
    this.renderStatus();
    await this.loadHistory();
    if (t === 'local') await this.refresh();
  },

  /** 与主通讯录公用同一份目录树构造（.tree-node 样式与折叠状态） */
  dirHtml(name, count, body, path) {
    return (typeof Workbench !== 'undefined' && Workbench.dirHtml)
      ? Workbench.dirHtml(name, count, body, path) : '';
  },

  deviceItemHtml(d) {
    const active = this.selectedDevice && String(this.selectedDevice.id) === String(d.id);
    const ownerName = d.owner_name || this.ownerName(d.owner);
    const title = d.brand_model || `${ownerName}的设备`;
    const sub = `拥有人：${ownerName} · 已安装大模型`;
    return `<div class="list-item tree-member${active ? ' active' : ''}" data-dev="${esc(d.id)}" title="只读展示：中心库已安装大模型的设备">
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
    const yielded = s.state === 'yielded';
    const stateText = yielded ? '已避让' : (s.state === 'ready' ? '就绪' : (s.state === 'stopped' ? '未启动' : '不可用'));
    const devices = this.devices || [];
    const countEl = $('llm-device-count');
    if (countEl) countEl.textContent = devices.length ? `${devices.length} 台` : '';
    // 顶部两个对话对象：服务端大模型（网页版/客户端同权）+ 本机大模型（仅客户端）
    const serverOn = this.target === 'server';
    const localOn = this.target === 'local';
    let html = `<div class="list-item${serverOn ? ' active' : ''}" data-llm-target="server">
      <div class="avatar">◈</div>
      <div class="li-main">
        <div class="li-title">A11服务大模型 · 服务端设备</div>
        <div class="li-sub">人↔终端 · 与聊天同等权限</div>
      </div>
      <span class="dot on"></span>
    </div>
    <div class="list-item${localOn ? ' active' : ''}" data-llm-target="local">
      <div class="avatar">◈</div>
      <div class="li-main">
        <div class="li-title">${this.webMode() ? '本机大模型 · 仅客户端' : (yielded ? '本机大模型 · 已避让（安装保留）' : '本机大模型 · ' + esc(s.model_name || '—'))}</div>
        <div class="li-sub">${this.webMode() ? '网页版不可用，请用上方服务端大模型' : esc((s.endpoint || '—') + ' · ' + stateText)}</div>
      </div>
      <span class="dot ${(!this.webMode() && s.state === 'ready') ? 'on' : ''}"></span>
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
      html += this.dirHtml('设备', devices.length, body, 'llm-devices');
    } else {
      html += '<div style="padding:14px 18px;color:var(--muted);font-size:12px">暂无已安装大模型的设备</div>';
    }
    list.innerHTML = html;
  },

  async onShow() {
    this.clearRetry();
    if (this.webMode()) this.target = 'server';
    else if (this.status && this.status.state === 'yielded' && this.target === 'local') this.target = 'server';
    else this.retryLeft = 5;
    await this.refresh();
    await this.loadHistory();
  },

  async loadHistory(toBottom = false) {
    try {
      const res = this.target === 'server'
        ? await this.invoke('server_llm_history')
        : await this.invoke('llm_history', { userId: this.userId() });
      this.msgs = (Array.isArray(res) ? res : ((res && res.messages) || []));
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
      const hint = this.target === 'server'
        ? LLM_SERVER_HINT
        : ((this.status && this.status.hint) || '直接输入问题，与设备上的大模型对话（记忆保存在本机）');
      box.innerHTML = `<div class="empty"><div><div class="big">◈</div>${esc(hint)}</div></div>`;
      this.scrollTop = 0;
      return;
    }
    box.innerHTML = this.msgs.map(m => {
      const mine = m.role === 'user';
      const who = mine ? '我' : '◈';
      const aiName = this.target === 'server'
        ? 'A11服务大模型'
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
    if (this.target === 'local' && this.webMode()) {
      toast('本机大模型对话仅在 A11 客户端可用，请用「A11服务大模型」', 'err');
      return;
    }
    if (this.target === 'local' && this.status && this.status.state === 'yielded') {
      toast(this.status.hint || '本机模型已避让下线，请改用本界面的「A11服务大模型」对话', 'err');
      return;
    }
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
      if (this.target === 'server') {
        await this.invoke('server_llm_chat', { content: text });
        await this.loadHistory(true);   // 以服务端成对历史为准，避免占位残留
      } else {
        await this.invoke('llm_chat', { userId: this.userId(), content: text });
        await this.loadHistory(true);   // 以客户端本机记忆库为准
      }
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
