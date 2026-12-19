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

/** IT 插件面板：主动查看待确认设备，无待办时给出明确提示而非空面板。 */
async function openItFlows() {
  const flows = await pullItFlows();
  if (flows === null) { toast('拉取待确认设备失败（请确认已登录）', 'err'); return; }
  if (!flows.length) { toast('暂无待确认设备', 'ok'); return; }
  showFlowPanel(flows);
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

/** IT 插件视图状态：切到 it 工具时刷新待办数。 */
const ItPanel = {
  async refreshCount() {
    const el = $('it-pending');
    if (!el) return;
    const n = await itPendingCount();
    el.textContent = n > 0 ? `待确认 ${n} 台` : '无待确认设备';
    el.className = 'hr-pending' + (n > 0 ? ' has' : '');
  },
  onShow() {
    this.refreshCount();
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

    const label = document.createElement('span');
    label.textContent = '拥有者';
    label.style.cssText = 'font-size:12px;opacity:.7;';

    const sel = document.createElement('select');
    sel.style.cssText =
      'padding:6px 8px;border-radius:8px;border:1px solid var(--line,#ddd);' +
      'background:transparent;color:inherit;font-size:13px;max-width:220px;';
    // 默认 = 提交人；其余在职用户都可选（找不到提交人时留一个空选项）
    users.forEach(u => {
      const o = document.createElement('option');
      o.value = u.id;
      o.textContent = u.name + '（' + u.id + '）';
      sel.appendChild(o);
    });
    if (users.some(u => u.id === flow.sender_id)) {
      sel.value = flow.sender_id;
    } else {
      // 提交人是 1 号（collector 匿名报送）或已离职：不预选，必须显式指定真实拥有者。
      const ph = document.createElement('option');
      ph.value = '';
      ph.textContent = '请选择拥有者（1 号是占位账号）';
      sel.prepend(ph);
      sel.value = '';
    }

    const edit = document.createElement('button');
    edit.textContent = '编辑并保存';
    edit.style.cssText =
      'margin-left:auto;padding:6px 12px;border-radius:8px;border:0;' +
      'background:var(--accent,#2563eb);color:#fff;cursor:pointer;font-weight:600;font-size:13px;';
    edit.onclick = async () => {
      edit.disabled = true;
      try {
        const msg = await invoke('it_flow_editor', { flow });
        toast(msg, 'ok');
      } catch (e) {
        toast(e, 'err');
      } finally {
        edit.disabled = false;
      }
    };

    const upload = document.createElement('button');
    upload.textContent = '上传 Delta';
    upload.style.cssText =
      'padding:6px 12px;border-radius:8px;border:1px solid var(--accent,#2563eb);' +
      'background:transparent;color:var(--accent,#2563eb);cursor:pointer;font-weight:600;font-size:13px;';
    upload.onclick = async () => {
      if (!sel.value) {
        toast('请先选择这台设备的拥有者（1 号是占位账号，不能作拥有者）', 'err');
        return;
      }
      upload.disabled = true;
      try {
        await invoke('it_flow_upload', { flowId: flow.id, owner: sel.value });
        row.remove();
        toast('Delta 已上传，流程关单：拥有者 ' + sel.options[sel.selectedIndex].textContent, 'ok');
        if (!body.querySelector('div[style*="border"]')) {
          closeFlowPanel();
        } else {
          title.textContent = '待确认设备（' + body.children.length + '）';
        }
      } catch (e) {
        upload.disabled = false;
        toast(e, 'err');
      }
    };

    ops.append(label, sel, edit, upload);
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
