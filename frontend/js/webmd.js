/* ============================================================
   文档工具 — 服务器 md 文件的查看 / 编辑（偏手机网页浏览）
   所有读写走 invoke('md_list'/'md_read'/'md_write'/'md_delete')，
   由 core.js 统一分发：网页版 → /api/cmd，A11桌面内部页 → Tauri 桥 → /api/cmd。
   预览 html 由A11服务 a11::md 渲染并清洗，前端不引任何 JS markdown 库。
   ============================================================ */

const WebMd = {
  files: [],
  path: '',       // 当前文件名
  name: '',
  dirty: false,
  mode: 'preview', // 手机优先：默认预览；编辑/预览/分栏三态
  timer: null,
  renderSeq: 0,    // 即时预览序号：丢弃过期响应，避免乱序覆盖

  init() {
    const list = $('md-file-list');
    if (list) {
      list.addEventListener('click', (e) => {
        const item = e.target.closest('[data-md-name]');
        if (item) this.open(item.dataset.mdName);
      });
    }
    const ed = $('md-editor');
    if (ed) {
      ed.addEventListener('input', () => {
        this.dirty = true;
        this.refreshStatus();
        this.schedulePreview();
      });
      ed.addEventListener('keydown', (e) => {
        if (e.key === 'Tab') {
          e.preventDefault();
          const s = ed.selectionStart, en = ed.selectionEnd;
          ed.value = ed.value.slice(0, s) + '  ' + ed.value.slice(en);
          ed.selectionStart = ed.selectionEnd = s + 2;
          ed.dispatchEvent(new Event('input'));
        }
        if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
          e.preventDefault();
          this.save();
        }
      });
    }
    document.querySelectorAll('#md-modes button').forEach((b) => {
      b.onclick = () => this.setMode(b.dataset.mode);
    });
    if ($('md-new')) $('md-new').onclick = () => this.newDoc();
    if ($('md-save')) $('md-save').onclick = () => this.save();
    if ($('md-delete')) $('md-delete').onclick = () => this.remove();
    if ($('md-refresh')) $('md-refresh').onclick = () => this.list();
  },

  /** 切到文档工具时拉一次列表 */
  list() {
    invoke('md_list').catch((e) => toast('读取文档列表失败：' + e, 'err'));
  },

  /** handleEvent: md_files */
  onFiles(e) {
    this.files = e.files || [];
    this.renderList();
  },

  renderList() {
    const list = $('md-file-list');
    if (!list) return;
    if (!this.files.length) {
      list.innerHTML = '<div class="md-empty">服务器还没有文档，点「新建」创建第一篇。</div>';
      return;
    }
    list.innerHTML = this.files.map((f) => {
      const active = f.name === this.path ? ' active' : '';
      const size = f.size < 1024 ? f.size + ' B' : (f.size / 1024).toFixed(1) + ' KB';
      // modified 是文件系统 Unix 毫秒（api_md.rs 取 UNIX_EPOCH），走显示工具带 timeZone，不加 const-time 偏移。
      const time = DisplayTime.date(f.modified);
      return `<div class="md-item${active}" data-md-name="${esc(f.name)}">
        <div class="md-item-name">${esc(f.name)}</div>
        <div class="md-item-meta">${time} · ${size}</div>
      </div>`;
    }).join('');
  },

  open(name) {
    invoke('md_read', { path: name }).catch((e) => toast('打开失败：' + e, 'err'));
  },

  /** handleEvent: md_doc（读取与保存都会回传） */
  onDoc(e) {
    this.path = e.path || '';
    this.name = e.path || '未命名';
    const ed = $('md-editor');
    if (ed) ed.value = e.content || '';
    const pv = $('md-preview');
    if (pv) pv.innerHTML = e.html || '';
    this.dirty = false;
    this.renderList();
    this.refreshStatus();
    if ($('md-title')) $('md-title').textContent = this.name;
  },

  newDoc() {
    const name = prompt('新文档文件名（可不含 .md）：', '未命名');
    if (!name || !name.trim()) return;
    this.path = name.trim();
    this.name = this.path.toLowerCase().endsWith('.md') ? this.path : this.path + '.md';
    this.path = this.name;
    const ed = $('md-editor');
    if (ed) ed.value = '';
    if ($('md-preview')) $('md-preview').innerHTML = '';
    this.dirty = true;
    this.renderList();
    this.refreshStatus();
    if ($('md-title')) $('md-title').textContent = this.name;
    toast('新建草稿，点「保存」写入服务器', 'ok');
  },

  save() {
    if (!this.path) { toast('请点「新建」或选择一个文档', 'err'); return; }
    const ed = $('md-editor');
    invoke('md_write', { path: this.path, content: ed ? ed.value : '' })
      .catch((e) => toast('保存失败：' + e, 'err'));
  },

  remove() {
    if (!this.path) { toast('请先选择一个文档', 'err'); return; }
    if (!confirm('确定删除服务器上的「' + this.name + '」？此操作不可恢复。')) return;
    invoke('md_delete', { path: this.path }).catch((e) => toast('删除失败：' + e, 'err'));
    // md_delete 只回 ok，需主动刷新列表并清空当前文档
    this.path = '';
    this.name = '';
    if ($('md-editor')) $('md-editor').value = '';
    if ($('md-preview')) $('md-preview').innerHTML = '';
    setTimeout(() => this.list(), 100);
  },

  setMode(mode) {
    this.mode = mode;
    document.querySelectorAll('#md-modes button').forEach((b) => {
      b.classList.toggle('active', b.dataset.mode === mode);
    });
    const editPane = $('md-edit-pane');
    const prevPane = $('md-preview-pane');
    if (editPane) editPane.classList.toggle('hidden', mode === 'preview');
    if (prevPane) prevPane.classList.toggle('hidden', mode === 'edit');
    if (mode !== 'edit') this.previewNow();
  },

  schedulePreview() {
    if (this.mode === 'edit') return;
    clearTimeout(this.timer);
    this.timer = setTimeout(() => this.previewNow(), 200);
  },

  /** 编辑中的即时预览：走A11服务 md_render 渲染，不落盘。
   *  invoke 返回最后一个响应（即 MdHtml），用序号丢弃过期响应防乱序。 */
  previewNow() {
    const ed = $('md-editor');
    if (!ed) return;
    const seq = ++this.renderSeq;
    invoke('md_render', { text: ed.value }).then((r) => {
      if (seq !== this.renderSeq) return;       // 已有更新的预览在途，丢弃旧结果
      const pv = $('md-preview');
      if (pv) pv.innerHTML = (r && r.html) || '';
    }).catch((e) => {
      if (seq !== this.renderSeq) return;
      const pv = $('md-preview');
      if (pv) pv.textContent = '预览失败：' + e;
    });
  },

  refreshStatus() {
    if ($('md-dirty')) $('md-dirty').textContent = this.dirty ? '● 未保存' : '';
    if ($('md-status')) {
      const n = $('md-editor') ? $('md-editor').value.length : 0;
      $('md-status').textContent = n + ' 字符 · ' + (this.path || '未保存');
    }
  },
};
