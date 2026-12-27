/* ============================================================
   设备授权 — 拥有人把本机开放给他人只读使用
   ------------------------------------------------------------
   规则（用户 2026-12-07 定调）：
   - 设备身份是登录的必要条件；浏览器直连没有设备指纹，登录即被拒绝；
   - 写权唯一属设备拥有人；
   - 非拥有人经拥有人授权后可登录使用，**只给读**（写权不随授权转移）；
     人的读范围仍按本人权限执行，客户端不另算交集。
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
  const devGuid = DisplayI128.guid(d.machine_guid);
  const devShort = devGuid.slice(0, 18) + (devGuid.length > 18 ? '…' : '');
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
  renderMigrationSection(body);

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
      '只保留读取权（写权唯一属拥有人，不随授权转移）。';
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

/* ============================================================
   资源移交 — 接收人在这里确认接收 / 拒收
   ------------------------------------------------------------
   盘古选中你之后只是「把棒交给你」，资源一点不动；
   你确认接收，转移条件才成立、才开始冻结与搬数据（用户 2026-12-07 定调）。
   ============================================================ */
const MIGRATION_STAGE_TEXT = {
  proposed: '待你确认接收',
  frozen: '已受理（冻结中）',
  snapshot: '快照已就位，等待收全确认',
  confirmed: '已收全，待提交',
  committed: '已完成',
  rejected: '已拒收',
  expired: '超时未受理',
  cancelled: '已取消',
  revived: '已复活回老拥有者'
};

function myDeviceId() {
  if (typeof S !== 'undefined' && S.device && S.device.machine_guid) return S.device.machine_guid;
  return (typeof window !== 'undefined' && window.__A11_MACHINE_GUID__) || '';
}

async function renderMigrationSection(body) {
  let d;
  try {
    d = await invoke('list_migrations', {});
  } catch (_) {
    return; // 读不到不影响设备面板其它内容
  }
  const items = (d && d.items) || [];
  if (!items.length) return;

  const sec = document.createElement('div');
  sec.style.cssText = 'display:flex;flex-direction:column;gap:8px;margin-top:8px;';
  const head = document.createElement('div');
  head.textContent = '资源移交（' + items.length + '）';
  head.style.cssText = 'font-size:13px;font-weight:700;';
  sec.appendChild(head);

  items.forEach(it => {
    const row = document.createElement('div');
    row.style.cssText =
      'border:1px solid var(--line,#e5e5e5);border-radius:10px;padding:8px 10px;' +
      'font-size:13px;display:flex;flex-direction:column;gap:6px;';
    const line = document.createElement('div');
    line.innerHTML =
      '<b>' + esc(it.resource_name || it.resource_kind || it.resource_id) + '</b> ｜ ' +
      esc(it.from_name) + ' → ' + esc(it.to_name) + ' ｜ ' +
      esc(MIGRATION_STAGE_TEXT[it.stage] || it.stage);
    row.appendChild(line);

    if (it.sealed_until) {
      const s = document.createElement('div');
      // A11服务已按系统时区格式化（YYYY-MM-DD HH:MM:SS），直接显示；
      // 早先这里用 Date 解析，把内部 i64 当 Unix 毫秒，会显示成 1970 年。
      s.textContent = '老拥有者封存保留至 ' + (it.sealed_until || '—') +
        '（期内无可用终端可由服务器判定复活）';
      s.style.cssText = 'font-size:12px;opacity:.65;';
      row.appendChild(s);
    }

    if (it.stage === 'proposed') {
      if (it.my_role === 'to') {
        const btns = document.createElement('div');
        btns.style.cssText = 'display:flex;gap:8px;';
        const ok = document.createElement('button');
        ok.textContent = '确认接收';
        ok.style.cssText =
          'padding:6px 14px;border-radius:8px;border:0;background:var(--accent,#2563eb);' +
          'color:#fff;cursor:pointer;font-weight:600;font-size:13px;';
        ok.onclick = async () => {
          ok.disabled = true;
          try {
            await invoke('accept_migration', {
              migrationId: it.migration_id,
              machineGuid: myDeviceId()
            });
            toast('已确认接收：资源开始冻结并搬迁', 'ok');
            openDevicePanel();
          } catch (e) {
            ok.disabled = false;
            toast(e, 'err');
          }
        };
        const no = document.createElement('button');
        no.textContent = '拒收';
        no.style.cssText =
          'padding:6px 14px;border-radius:8px;border:1px solid #c0392b;' +
          'background:transparent;color:#c0392b;cursor:pointer;font-size:13px;';
        no.onclick = async () => {
          no.disabled = true;
          try {
            await invoke('reject_migration', { migrationId: it.migration_id, reason: '' });
            toast('已拒收：资源归属不变', 'ok');
            openDevicePanel();
          } catch (e) {
            no.disabled = false;
            toast(e, 'err');
          }
        };
        btns.append(ok, no);
        row.appendChild(btns);
      } else {
        const wait = document.createElement('div');
        wait.textContent = '已提出，等 ' + (it.to_name || it.to_owner) + ' 确认接收';
        wait.style.cssText = 'font-size:12px;opacity:.65;';
        row.appendChild(wait);
      }
    }
    sec.appendChild(row);
  });
  body.appendChild(sec);
}
