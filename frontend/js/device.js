/* ============================================================
   设备授权 — 拥有人把本机开放给他人只读使用
   ------------------------------------------------------------
   规则（用户 2026-12-07 定调）：
   - 设备身份是登录的必要条件；浏览器直连没有设备指纹，登录即被拒绝；
   - 写权唯一属设备拥有人；
   - 非拥有人经拥有人授权后可登录使用，按「设备权限 ∩ 本人权限」取交集，
     写权唯一 → 交集只剩读取权。
   本面板只做名单管理：授权、撤销、退出。设备归属本身走 IT 确认 / 六步移交。
   ============================================================ */

function devicePanelMask() {
  let mask = $('device-mask');
  if (mask) return mask;
  mask = document.createElement('div');
  mask.id = 'device-mask';
  mask.style.cssText =
    'position:fixed;inset:0;background:rgba(0,0,0,.35);display:flex;' +
    'align-items:center;justify-content:center;z-index:9998;';
  const card = document.createElement('div');
  card.style.cssText =
    'width:520px;max-height:76vh;background:var(--bg,#fff);color:inherit;' +
    'border-radius:14px;padding:18px 20px;display:flex;flex-direction:column;gap:10px;' +
    'box-shadow:0 18px 50px rgba(0,0,0,.28);';
  const head = document.createElement('div');
  head.style.cssText = 'display:flex;align-items:center;gap:10px;';
  const title = document.createElement('div');
  title.textContent = '本机设备';
  title.style.cssText = 'font-size:16px;font-weight:700;';
  const close = document.createElement('button');
  close.textContent = '×';
  close.style.cssText =
    'margin-left:auto;border:0;background:transparent;font-size:20px;cursor:pointer;color:inherit;opacity:.6;';
  close.onclick = () => mask.remove();
  head.append(title, close);

  const body = document.createElement('div');
  body.id = 'device-body';
  body.style.cssText = 'overflow:auto;flex:1;display:flex;flex-direction:column;gap:10px;';
  card.append(head, body);
  mask.append(card);
  mask.onclick = e => {
    if (e.target === mask) mask.remove();
  };
  document.body.appendChild(mask);
  return mask;
}

function closeDevicePanel() {
  const mask = $('device-mask');
  if (mask) mask.remove();
}

function userLabel(id) {
  if (!id) return '—';
  const users = (typeof S !== 'undefined' && S.users) || [];
  const u = users.find(x => x.id === id);
  return u ? u.name + '（' + id + '）' : id;
}

/** 打开设备面板：列名单、授权、撤销。 */
async function openDevicePanel() {
  devicePanelMask();
  const body = $('device-body');
  body.innerHTML = '<div style="font-size:13px;opacity:.7">正在读取本机设备…</div>';

  let d;
  try {
    d = await invoke('list_device_users', {});
  } catch (e) {
    body.innerHTML = '';
    const err = document.createElement('div');
    err.textContent = String(e);
    err.style.cssText = 'font-size:13px;color:#c0392b;line-height:1.6;';
    body.appendChild(err);
    return;
  }

  body.innerHTML = '';
  const role = d.my_role;
  const ownerName = d.owner_name || d.owner_id || '—';

  // 设备摘要
  const info = document.createElement('div');
  info.style.cssText =
    'font-size:13px;line-height:1.8;padding:10px 12px;border-radius:10px;' +
    'background:rgba(127,127,127,.08);';
  const devShort = (d.device_id || '').slice(0, 18) + (d.device_id ? '…' : '');
  info.innerHTML =
    '设备：<b>' + devShort + '</b>（terminal ' + (d.terminal_id || '—') + '）<br>' +
    '拥有人：<b>' + ownerName + '</b><br>' +
    '我的权限：<b>' +
    (role === 'owner' ? '拥有人（完整写权）'
      : role === 'granted' ? '被授权使用（只读）'
      : role === 'pending' ? '待 IT 确认（只可提交确认）'
      : '未授权') +
    '</b>';
  body.appendChild(info);

  if (role === 'pending') {
    const tip = document.createElement('div');
    tip.textContent = '这台设备还没有经 IT 确认入库：现在只能查看与提交设备确认，不能修改业务数据。';
    tip.style.cssText = 'font-size:13px;opacity:.75;line-height:1.6;';
    body.appendChild(tip);
    return;
  }

  if (role === 'granted') {
    const tip = document.createElement('div');
    tip.textContent =
      '这台设备属于 ' + ownerName + '。你被授权在这台机器上登录使用，' +
      '按交集权限只保留读取权（写权唯一属拥有人）。';
    tip.style.cssText = 'font-size:13px;opacity:.75;line-height:1.6;';
    const quit = document.createElement('button');
    quit.textContent = '退出本机授权';
    quit.style.cssText =
      'align-self:flex-start;padding:6px 14px;border-radius:8px;border:1px solid #c0392b;' +
      'background:transparent;color:#c0392b;cursor:pointer;font-size:13px;';
    quit.onclick = async () => {
      quit.disabled = true;
      try {
        await invoke('revoke_device_user', { userId: S.me.id });
        toast('已退出本机授权', 'ok');
        closeDevicePanel();
      } catch (e) {
        quit.disabled = false;
        toast(e, 'err');
      }
    };
    body.append(tip, quit);
    return;
  }

  // ---- 拥有人：授权名单 ----
  const hint = document.createElement('div');
  hint.textContent = '被授权人可以在这台机器上登录，但只有读取权。工号从通讯录取。';
  hint.style.cssText = 'font-size:12px;opacity:.65;line-height:1.6;';
  body.appendChild(hint);

  const addRow = document.createElement('div');
  addRow.style.cssText = 'display:flex;gap:8px;align-items:center;';
  const input = document.createElement('input');
  input.placeholder = '被授权人工号';
  input.style.cssText =
    'flex:1;padding:7px 10px;border-radius:8px;border:1px solid var(--line,#ddd);' +
    'background:transparent;color:inherit;font-size:13px;';
  const add = document.createElement('button');
  add.textContent = '授权只读使用';
  add.style.cssText =
    'padding:7px 14px;border-radius:8px;border:0;background:var(--accent,#2563eb);' +
    'color:#fff;cursor:pointer;font-weight:600;font-size:13px;';
  add.onclick = async () => {
    const uid = input.value.replace(/[\s\-]/g, '').trim();
    if (!uid) { toast('请填写工号', 'err'); return; }
    add.disabled = true;
    try {
      await invoke('grant_device_user', { userId: uid });
      toast('已授权 ' + uid + ' 只读使用本机', 'ok');
      openDevicePanel();
    } catch (e) {
      add.disabled = false;
      toast(e, 'err');
    }
  };
  addRow.append(input, add);
  body.appendChild(addRow);

  const list = document.createElement('div');
  list.style.cssText = 'display:flex;flex-direction:column;gap:8px;margin-top:4px;';
  const users = d.users || [];
  if (!users.length) {
    const empty = document.createElement('div');
    empty.textContent = '还没有授权任何人使用这台设备。';
    empty.style.cssText = 'font-size:13px;opacity:.6;';
    list.appendChild(empty);
  }
  users.forEach(u => {
    const row = document.createElement('div');
    row.style.cssText =
      'display:flex;align-items:center;gap:8px;border:1px solid var(--line,#e5e5e5);' +
      'border-radius:10px;padding:8px 10px;font-size:13px;';
    const name = document.createElement('span');
    name.textContent = (u.name || u.user_id) + '（' + u.user_id + '）';
    name.style.cssText = 'flex:1;';
    const tag = document.createElement('span');
    tag.textContent = '只读';
    tag.style.cssText =
      'font-size:11px;padding:2px 8px;border-radius:999px;background:rgba(127,127,127,.14);';
    const revoke = document.createElement('button');
    revoke.textContent = '撤销';
    revoke.style.cssText =
      'border:1px solid #c0392b;background:transparent;color:#c0392b;border-radius:8px;' +
      'padding:3px 10px;cursor:pointer;font-size:12px;';
    revoke.onclick = async () => {
      revoke.disabled = true;
      try {
        await invoke('revoke_device_user', { userId: u.user_id });
        toast('已撤销 ' + u.user_id, 'ok');
        openDevicePanel();
      } catch (e) {
        revoke.disabled = false;
        toast(e, 'err');
      }
    };
    row.append(name, tag, revoke);
    list.appendChild(row);
  });
  body.appendChild(list);
}
