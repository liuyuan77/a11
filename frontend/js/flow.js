/* ============================================================
   待确认设备 — IT 拥有者拉取「轮到我」的终端确认流程
   ------------------------------------------------------------
   第一登录人在女娲登录后，壳在后台把本机采集提交到这条流程；
   这里把「谁、哪台机器、什么配置」摆出来，IT 确认时：
     · 默认拥有者 = 提交人，可改成别人；
     · 确认即入库（服务端同一事务写设备台账 + 资产投影），
       之后那台设备才允许离线、才谈得上绑定资源。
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

/** 登录后调用：有待确认流程就弹面板（不是 IT 的人拉回空列表，无感）。 */
async function maybePromptFlows() {
  let flows = [];
  try {
    const r = await invoke('pull_flows', { since: '', limit: 50 });
    flows = (r && r.flows) || [];
  } catch (e) {
    return;
  }
  if (!flows.length) return;
  showFlowPanel(flows);
}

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
      // 提交人是 1 号（asset 匿名报送）或已离职：不预选，必须显式指定真实拥有者。
      const ph = document.createElement('option');
      ph.value = '';
      ph.textContent = '请选择拥有者（1 号是占位账号）';
      sel.prepend(ph);
      sel.value = '';
    }

    const ok = document.createElement('button');
    ok.textContent = '确认入库';
    ok.style.cssText =
      'margin-left:auto;padding:6px 14px;border-radius:8px;border:0;' +
      'background:var(--accent,#2563eb);color:#fff;cursor:pointer;font-weight:600;font-size:13px;';
    ok.onclick = async () => {
      const dev = currentDeviceId();
      if (!dev) {
        toast('请在女娲客户端里确认（需要本机设备身份）', 'err');
        return;
      }
      if (!sel.value) {
        toast('请先选择这台设备的拥有者（1 号是占位账号，不能作拥有者）', 'err');
        return;
      }
      ok.disabled = true;
      try {
        await invoke('resolve_flow', {
          flowId: flow.id,
          deviceId: dev,
          delta: flow.delta,
          owner: sel.value,
        });
        row.remove();
        toast('已确认入库：拥有者 ' + sel.options[sel.selectedIndex].textContent, 'ok');
        if (!body.querySelector('div[style*="border"]')) {
          closeFlowPanel();
        } else {
          title.textContent = '待确认设备（' + body.children.length + '）';
        }
      } catch (e) {
        ok.disabled = false;
        toast(e, 'err');
      }
    };

    ops.append(label, sel, ok);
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
