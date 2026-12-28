/* ============================================================
   设备大模型聊天插件（工具列「大模型」）
   ------------------------------------------------------------
   走 A11 桌面本机命令 llm_status / llm_history / llm_chat，
   模型请求只到 127.0.0.1 回环，不经过A11服务、不写流程单。
   记忆按发问人 + service_res_id 落本机 a11_llm.db。
   ============================================================ */

const LlmChat = {
  status: null,
  msgs: [],
  busy: false,
  mdSeq: 0,
  retryLeft: 0,
  retryTimer: null,
  scrollTop: null,       // 记住上次浏览位置；null 表示首次进入，默认看最新
  atBottom: true,
  scrollLockUntil: 0,    // 程序设置 scrollTop 后的短锁，忽略浏览器延迟派发的旧 scroll 事件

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
      input.oninput = () => { if (send) send.disabled = this.busy || !input.value.trim(); };
      input.onkeydown = e => {
        if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); this.send(); }
      };
    }
    if (send) send.onclick = () => this.send();
    const refresh = $('llm-refresh');
    if (refresh) refresh.onclick = () => this.refresh();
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
      this.renderStatus();
      if (this.status && this.status.state === 'ready') this.clearRetry();
      else this.scheduleRetry();
    } catch (e) {
      this.status = { state: 'unavailable', model_name: '—', endpoint: '—', hint: String(e) };
      this.renderStatus();
      this.scheduleRetry();
    }
  },

  renderStatus() {
    const s = this.status || {};
    const stateText = s.state === 'ready' ? '就绪' : (s.state === 'stopped' ? '未启动（发消息自动拉起）' : '不可用');
    const detail = stateText === '不可用' && s.hint ? ` · ${String(s.hint).slice(0, 80)}` : '';
    const list = $('llm-device-list');
    if (list) {
      list.innerHTML = `<div class="list-item active">
        <div class="li-main">
          <div class="li-title">本机大模型 · ${esc(s.model_name || '—')}</div>
          <div class="li-sub">${esc((s.endpoint || '—') + ' · ' + stateText + detail)}</div>
        </div>
      </div>`;
    }
    const meta = $('llm-meta');
    if (meta) meta.textContent = `${s.model_name || '设备大模型'} · ${s.endpoint || ''} · ${stateText} · 本机回环，不经A11服务`;
    const title = $('llm-title');
    if (title) title.textContent = `设备大模型聊天 · ${s.model_name || ''}`;
  },

  async onShow() {
    this.clearRetry();
    this.retryLeft = 5;
    await this.refresh();
    await this.loadHistory();
  },

  async loadHistory(toBottom = false) {
    try {
      this.msgs = await this.invoke('llm_history', { userId: this.userId() }) || [];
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
      const whoName = mine ? '我' : (this.status && this.status.model_name ? this.status.model_name : '设备大模型');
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
    // 立即回显提问与思考占位，避免长推理期间界面看起来「没反应」
    this.msgs.push({ seq: -1, role: 'user', content: text, time_text: this.nowText() });
    this.msgs.push({ seq: -2, role: 'assistant', content: '正在思考…', time_text: '' });
    this.render(true);
    try {
      await this.invoke('llm_chat', { userId: this.userId(), content: text });
      await this.loadHistory(true);   // 以本机记忆库为准，回显提问与完整回复
      await this.refresh();
    } catch (e) {
      toast(String(e), 'err');
      if (input) input.value = text;   // 失败回填原文，便于直接重试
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
