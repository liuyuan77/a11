/* ============================================================
   collector 流程 — IT 资源拥有人（开天期 PANGU 11）拉取「轮到我」的采集建议
   ------------------------------------------------------------
   1) collector 采集 → 流程发给 IT 资源拥有人（receiver_of 只读 resources.owner_id）；
   2) 女娲在该身份下收到流程，点「编辑并保存」交给 IT 编辑插件；
   3) 插件把修改写入 IT 资源目录的 25 列 a11_it.db，Delta 只暂存；
   4) 点「上传 Delta」才经 ResolveFlow 入链、设备入库并关单。
   拥有者默认取提交人；1 号匿名报送必须显式选真实用户。
   ============================================================ */

/** 与 web 端通讯的增量 payload 为 UTF-8 文本、不需要 base64（直接 JSON.parse） */
/** 采集增量 payload 是 Vec<RawChange> 的 JSON 文本（字节为数字数组），取首条资产行 */
function firstAssetRow(block) {
  try {
    const changes = JSON.parse((block && block.payload) || '') || [];
    if (!changes.length) return {};
    const bytes = new Uint8Array(changes[0].payload || []);
    return JSON.parse(new TextDecoder('utf-8').decode(bytes)) || {};
  } catch (e) {
    return {};
  }
}

/** 采集增量的资产摘要（人看的几列） */
function flowSummary(flow) {
  const f = firstAssetRow(flow.delta);
  if (!Object.keys(f).length) return '(无采集字段)';
  const kind = f.terminal_kind ? '（' + (f.terminal_kind === 8 || f.terminal_kind === 9 ? '笔记本' : '台式机') + '）' : '';
  const parts = [
    f.brand_model || '未知机型',
    f.cpu_model || '',
    f.memory || '',
    f.gpu || '',
    f.os_version || '',
  ].filter(Boolean);
  return parts.join(' · ') + kind;
}

function closeFlowPanel() {
  const m = document.getElementById('flow-mask');
  if (m) m.remove();
}

/** 拉取待确认流程（IT 资源拥有人可见；非拥有人服务端返回空）。失败返回 null。 */
async function pullItFlows() {
  try {
    const r = await invoke('pull_flows', { since: '', limit: 50 });
    return (r && r.flows) || [];
  } catch (e) {
    return null;
  }
}

// 已提示过的流程 id：登录时把存量标记为已见，之后只对「新到的」流程弹面板，
// 避免每次轮询都把同一批流程反复弹出来打断用户。
const seenFlowIds = new Set();
let flowWatcherStarted = false;
let flowWatcherBusy = false;

/** 登录那一刻：把当前存量流程标记为已见并弹一次（不是 IT 的人拉回空列表，无感）。 */
async function maybePromptFlows() {
  const flows = await pullItFlows();
  if (flows && flows.length) {
    flows.forEach(f => seenFlowIds.add(f.id));
    showFlowPanel(flows);
  }
}

/**
 * 持续监听新到的终端确认流程。collector 发流程时女娲往往早已登录，
 * 只在登录那一刻拉一次会漏掉后来新发的单——这里低频轮询，发现没见过的
 * 流程就弹面板 + toast，保证「点了发送，女娲有反应」。
 * 非拥有人服务端返回空列表，全程无感。登录后才启动（由 handleEvent('ready') 调）。
 */
function startFlowWatcher() {
  if (flowWatcherStarted) return;
  flowWatcherStarted = true;
  setInterval(async () => {
    if (flowWatcherBusy) return;
    // 只在在线且已登录时查；离线查看态跳过。
    if (typeof S !== 'undefined' && (S.offline || !S.me)) return;
    flowWatcherBusy = true;
    try {
      const flows = await pullItFlows();
      if (flows && flows.length) {
        const fresh = flows.filter(f => !seenFlowIds.has(f.id));
        fresh.forEach(f => seenFlowIds.add(f.id));
        if (fresh.length) {
          showFlowPanel(flows);
          toast('收到新的终端确认流程（' + fresh.length + '）', 'ok');
        }
        // 顺带刷新 IT 面板待办数（不管有无新单，保持角标准确）。
        if (typeof ItPanel !== 'undefined' && typeof ItPanel.refreshCount === 'function') {
          ItPanel.refreshCount();
        }
      }
    } finally {
      flowWatcherBusy = false;
    }
  }, 4000);
}

/** IT 面板：主动查看待确认设备 → 切到 IT 工具并在第二列列出，点某台载入第三列表单。 */
async function openItFlows() {
  if (typeof Workbench !== 'undefined') Workbench.switchTool('it');
  await ItPanel.refreshList();
}

/** IT 面板待办数显示（供 ItPanel.onShow 调用）。 */
async function itPendingCount() {
  const flows = await pullItFlows();
  return flows ? flows.length : 0;
}

/** 手动同步 IT / HR 定向内容到本机（复用登录后的内容同步链路）。 */
async function syncItContent() {
  if (typeof syncContent !== 'function') { toast('内容同步不可用', 'err'); return; }
  toast('正在同步 IT / 人事内容…', 'ok');
  try { await syncContent(); } catch (e) { toast(String(e), 'err'); }
}

/* ============================================================
   IT 网页版编辑器（女娲内不再拉独立 it_owner-gui）
   第二列：待确认设备列表；第三列：25 列可编辑表单。
   底层命令 itDraftLoad / itDraftSave / itFlowUpload 均为本地 Tauri 命令。
   ============================================================ */
const ItPanel = {
  current: null,   // 当前载入的 { flow, draft }

  onShow() {
    this.refreshList();
  },

  /** 拉流程 → 渲染第二列列表 + 顶部待办数。 */
  async refreshList() {
    const flows = await pullItFlows();
    const cnt = $('it-pending');
    if (cnt) {
      const n = flows ? flows.length : 0;
      cnt.textContent = flows === null ? '拉取失败' : (n > 0 ? `待确认 ${n} 台` : '无待确认设备');
      cnt.className = 'hr-pending' + (n > 0 ? ' has' : '');
    }
    const box = $('it-flow-list');
    if (!box) return;
    if (flows === null) {
      box.innerHTML = '<div class="it-empty">拉取失败，请确认已登录且服务器可达</div>';
      return;
    }
    if (!flows.length) {
      box.innerHTML = '<div class="it-empty">暂无待确认设备<br><small>collector 发送终端确认流程后会显示在这里</small></div>';
      this.showEmpty();
      return;
    }
    const users = ((typeof S !== 'undefined' && S.users) || [])
      .filter(u => u.id !== '0' && u.id !== '1' && u.id !== '11');
    box.innerHTML = flows.map(f => {
      const sender = users.find(u => u.id === f.sender_id);
      const who = sender ? sender.name : (f.sender_id === '1' ? '匿名采集(1号)' : (f.sender_id || '—'));
      const active = this.current && this.current.flow.id === f.id ? ' active' : '';
      return `<div class="it-flow-item${active}" data-fid="${esc(f.id)}">
        <div class="it-fi-title">${esc(flowSummary(f))}</div>
        <div class="it-fi-meta">${esc(who)} · ${esc((f.device_id || '').slice(0, 18))}…</div>
        <button class="btn btn-primary btn-sm" type="button" data-edit="${esc(f.id)}">编辑</button>
      </div>`;
    }).join('');
    box.querySelectorAll('[data-edit]').forEach(btn => {
      btn.onclick = () => {
        const f = flows.find(x => x.id === btn.dataset.edit);
        if (f) this.load(f);
      };
    });
    box.querySelectorAll('.it-flow-item').forEach(item => {
      item.onclick = () => {
        const f = flows.find(x => x.id === item.dataset.fid);
        if (f) this.load(f);
      };
    });
  },

  /** 把某条流程载入第三列表单。 */
  async load(flow) {
    const empty = $('view-it-empty');
    const form = $('view-it-form');
    if (!form) return;
    try {
      const draft = await itDraftLoad(flow);
      this.current = { flow, draft };
      if (empty) empty.style.display = 'none';
      form.style.display = 'flex';
      this.renderForm(draft, flow);
      this.refreshList();
    } catch (e) {
      toast('载入设备失败：' + (typeof e === 'string' ? e : (e.message || e)), 'err');
    }
  },

  showEmpty() {
    const empty = $('view-it-empty');
    const form = $('view-it-form');
    if (empty) empty.style.display = '';
    if (form) form.style.display = 'none';
    this.current = null;
  },

  /** 渲染 25 列表单：顶部设备身份 / 拥有者 / 采集说明，中部字段网格，底部操作。 */
  renderForm(draft, flow) {
    const form = $('view-it-form');
    const users = ((typeof S !== 'undefined' && S.users) || [])
      .filter(u => u.id !== '0' && u.id !== '1' && u.id !== '11');
    // 机器采集的四个身份/指纹字段只看不改；设备类型给台式机/笔记本下拉。
    const READONLY_KEYS = ['id', 'machine_guid', 'system_uuid', 'cpu'];
    const KIND_OPTIONS = ['台式机', '笔记本'];
    const fieldHtml = (draft.fields || []).map(f => {
      const label = esc(f.label || f.key);
      if (f.key === 'terminal_kind') {
        const cur = (f.value || '').trim();
        const opts = KIND_OPTIONS.map(k =>
          `<option value="${k}"${k === cur ? ' selected' : ''}>${k}</option>`).join('');
        const extra = cur && !KIND_OPTIONS.includes(cur)
          ? `<option value="${cur}" selected>${esc(cur)}（原值）</option>` : '';
        return `<label class="it-field"><span>${label}</span>
          <select data-key="terminal_kind">${extra}${opts}</select></label>`;
      }
      const ro = READONLY_KEYS.includes(f.key) ? ' readonly' : '';
      return `<label class="it-field${ro ? ' ro' : ''}"><span>${label}</span>
        <input data-key="${esc(f.key)}" value="${esc(f.value || '')}"${ro} spellcheck="false"></label>`;
    }).join('');
    const sender = users.find(u => u.id === flow.sender_id);
    const defOwner = sender ? sender.id : '';
    form.innerHTML = `
      <div class="it-form-head">
        <div class="it-form-title">设备确认 · 25 列字段</div>
        <div class="it-form-sub">${esc(flowSummary(flow))}</div>
        <label class="it-owner">设备拥有者
          <select id="it-owner">
            ${defOwner ? '' : '<option value="">请选择拥有者（1 号是占位账号）</option>'}
            ${users.map(u => `<option value="${esc(u.id)}"${u.id === defOwner ? ' selected' : ''}>${esc(u.name)}（${esc(u.id)}）</option>`).join('')}
          </select>
        </label>
      </div>
      <div class="it-form-body">${fieldHtml}</div>
      <div class="it-form-foot">
        <div class="it-form-msg" id="it-form-msg">机器采集字段自动填；灰底字段只读，其余由你核对确认。</div>
        <div class="it-form-actions">
          <button class="btn btn-ghost btn-sm" id="it-save-local" type="button">保存到本机</button>
          <button class="btn btn-primary btn-sm" id="it-upload" type="button">保存并上传 Delta</button>
        </div>
      </div>`;
    $('it-save-local').onclick = () => this.saveLocal();
    $('it-upload').onclick = () => this.upload();
  },

  /** 收集表单字段 [{key,value}]（input + 设备类型下拉）。 */
  collectFields() {
    const form = $('view-it-form');
    return [...form.querySelectorAll('input[data-key],select[data-key]')].map(i => ({
      key: i.dataset.key, value: i.value,
    }));
  },

  msg(text, ok) {
    const el = $('it-form-msg');
    if (el) { el.textContent = text; el.className = 'it-form-msg' + (ok ? ' ok' : ' err'); }
  },

  /** 保存到本机 25 列库 + 暂存 Delta，不上传。 */
  async saveLocal() {
    if (!this.current) return;
    try {
      const msg = await itDraftSave(this.current.flow, this.collectFields());
      this.msg(msg, true);
      toast('已保存到本机并暂存 Delta', 'ok');
    } catch (e) {
      this.msg('保存失败：' + (typeof e === 'string' ? e : (e.message || e)), false);
      toast('保存失败', 'err');
    }
  },

  /** 先保存，再把暂存的 Delta 经 ResolveFlow 上传入链、关单。 */
  async upload() {
    if (!this.current) return;
    const owner = $('it-owner') ? $('it-owner').value : '';
    if (!owner) { toast('请先选择设备拥有者（1 号是占位账号，不能作拥有者）', 'err'); return; }
    const btn = $('it-upload');
    if (btn) btn.disabled = true;
    try {
      // 先落本机库 + 暂存（含本轮编辑），再上传，确保上传的是最新字段。
      await itDraftSave(this.current.flow, this.collectFields());
      await itFlowUpload(this.current.flow.id, owner);
      toast('Delta 已上传，流程关单：拥有者 ' + ($('it-owner').selectedOptions[0]?.text || owner), 'ok');
      this.showEmpty();
      this.refreshList();
    } catch (e) {
      this.msg('上传失败：' + (typeof e === 'string' ? e : (e.message || e)), false);
      toast('上传失败', 'err');
    } finally {
      if (btn) btn.disabled = false;
    }
  }
};

function showFlowPanel(flows) {
  closeFlowPanel();
  const mask = document.createElement('div');
  mask.id = 'flow-mask';
  mask.style.cssText =
    'position:fixed;inset:0;background:rgba(0,0,0,.45);display:flex;' +
    'align-items:center;justify-content:center;z-index:9998;';

  const card = document.createElement('div');
  card.style.cssText =
    'background:var(--panel,#fff);color:var(--fg,#222);border-radius:12px;' +
    'padding:20px 22px;width:640px;max-width:94vw;max-height:80vh;display:flex;' +
    'flex-direction:column;box-shadow:0 12px 40px rgba(0,0,0,.25);';

  const title = document.createElement('div');
  title.textContent = '待确认设备（' + flows.length + '）';
  title.style.cssText = 'font-size:17px;font-weight:600;margin-bottom:6px;';

  const desc = document.createElement('div');
  desc.textContent =
    '确认后设备才入库：拥有者默认是提交人，可以改成实际使用人；' +
    '确认前该设备只能用网页版，不能离线、也不能绑定资源。';
  desc.style.cssText = 'font-size:13px;opacity:.75;line-height:1.6;margin-bottom:12px;';

  const body = document.createElement('div');
  body.style.cssText = 'overflow:auto;flex:1;display:flex;flex-direction:column;gap:10px;';

  // 0（无资源哨兵）、1（占位，无客户端登录权）、11（PANGU）都不能成为设备拥有者。
  const users = ((typeof S !== 'undefined' && S.users) || [])
    .filter(u => u.id !== '0' && u.id !== '1' && u.id !== '11');

  flows.forEach(flow => {
    const row = document.createElement('div');
    row.style.cssText =
      'border:1px solid var(--line,#e5e5e5);border-radius:10px;padding:10px 12px;';

    const head = document.createElement('div');
    head.textContent = flowSummary(flow);
    head.style.cssText = 'font-size:14px;font-weight:600;margin-bottom:4px;';

    const meta = document.createElement('div');
    const sender = users.find(u => u.id === flow.sender_id);
    meta.textContent =
      '提交人：' + (sender ? sender.name : flow.sender_id) +
      '　设备：' + (flow.device_id || '').slice(0, 18) + '…';
    meta.style.cssText = 'font-size:12px;opacity:.65;margin-bottom:8px;';

    const ops = document.createElement('div');
    ops.style.cssText = 'display:flex;align-items:center;gap:8px;';

    const edit = document.createElement('button');
    edit.textContent = '编辑并确认 →';
    edit.style.cssText =
      'margin-left:auto;padding:6px 12px;border-radius:8px;border:0;' +
      'background:var(--accent,#2563eb);color:#fff;cursor:pointer;font-weight:600;font-size:13px;';
    edit.onclick = async () => {
      edit.disabled = true;
      try {
        // 网页版编辑：切到 IT 工具，把该流程载入第三列表单；在表单里确认拥有者、
        // 保存到本机并上传。浮层不再单独上传，避免旧 Delta 误传。
        closeFlowPanel();
        if (typeof Workbench !== 'undefined') Workbench.switchTool('it');
        await ItPanel.load(flow);
      } catch (e) {
        toast(e, 'err');
      } finally {
        edit.disabled = false;
      }
    };

    ops.append(edit);
    row.append(head, meta, ops);
    body.appendChild(row);
  });

  const foot = document.createElement('div');
  foot.style.cssText = 'display:flex;justify-content:flex-end;margin-top:14px;';
  const later = document.createElement('button');
  later.textContent = '稍后处理';
  later.style.cssText =
    'padding:7px 14px;border-radius:8px;border:1px solid var(--line,#ddd);' +
    'background:transparent;color:inherit;cursor:pointer;';
  later.onclick = closeFlowPanel;
  foot.appendChild(later);

  card.append(title, desc, body, foot);
  mask.appendChild(card);
  document.body.appendChild(mask);
}
