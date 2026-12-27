/* ============================================================
   资源绑定 — 拥有人登录后，把「还没指定修改终端的资源」勾到本机
   ------------------------------------------------------------
   设备经 IT 确认入库后，由本人决定哪些资源用这台机器改：
   没绑定就没有写权（A11服务不再偷偷取「名下第一台设备」）。
   浏览器直连拿不到设备身份（window.__A11_MACHINE_GUID__ 为空），
   只提示去A11桌面绑定；A11桌面注入后弹勾选面板。
   ============================================================ */

/** 当前设备 id（A11桌面壳注入；浏览器直连为空） */
function currentDeviceId() {
  return (typeof window !== 'undefined' && window.__A11_MACHINE_GUID__) || '';
}

/** 登录后调用：有未绑定资源就提示（A11桌面里弹面板，浏览器里只提示）。 */
async function maybePromptResourceBinding() {
  // 只读会话（被授权使用他人设备 / 设备未确认）不提示：绑定被A11服务闸门拦住，
  // 弹面板只会让用户反复失败（写权唯一属设备拥有人）。
  if (typeof S !== 'undefined' && S.device && S.device.read_only) return;
  let list = [];
  try {
    const r = await invoke('list_unbound_resources', {});
    list = (r && r.resources) || [];
  } catch (e) {
    return; // A11服务不支持 / 未登录：静默，不影响主流程
  }
  if (!list.length) return;
  const dev = currentDeviceId();
  if (!dev) {
    toast('有 ' + list.length + ' 个资源还没绑定修改终端，请在A11桌面登录后绑定', 'warn');
    return;
  }
  showBindPanel(list, dev);
}

function closeBindPanel() {
  const m = document.getElementById('bind-mask');
  if (m) m.remove();
}

function showBindPanel(list, dev) {
  closeBindPanel();
  const mask = document.createElement('div');
  mask.id = 'bind-mask';
  mask.style.cssText =
    'position:fixed;inset:0;background:rgba(0,0,0,.45);display:flex;' +
    'align-items:center;justify-content:center;z-index:9999;';

  const card = document.createElement('div');
  card.style.cssText =
    'background:var(--panel,#fff);color:var(--fg,#222);border-radius:12px;' +
    'padding:20px 22px;width:460px;max-width:92vw;max-height:76vh;display:flex;' +
    'flex-direction:column;box-shadow:0 12px 40px rgba(0,0,0,.25);';

  const title = document.createElement('div');
  title.textContent = '资源绑定';
  title.style.cssText = 'font-size:17px;font-weight:600;margin-bottom:6px;';

  const desc = document.createElement('div');
  desc.textContent =
    '下面这些资源还没有指定修改终端。勾选后，只有本机可以修改它们；' +
    '换机请在这台设备上发起移交。';
  desc.style.cssText = 'font-size:13px;opacity:.75;line-height:1.6;margin-bottom:12px;';

  const body = document.createElement('div');
  body.id = 'bind-list';
  body.style.cssText = 'overflow:auto;flex:1;display:flex;flex-direction:column;gap:8px;';
  list.forEach(r => {
    const row = document.createElement('label');
    row.style.cssText =
      'display:flex;align-items:center;gap:10px;padding:9px 10px;border:1px solid ' +
      'var(--line,#e5e5e5);border-radius:8px;cursor:pointer;font-size:14px;';
    const cb = document.createElement('input');
    cb.type = 'checkbox';
    cb.value = r.id;
    cb.checked = true;
    const name = document.createElement('span');
    name.textContent = r.name || r.id;
    const kind = document.createElement('span');
    kind.textContent = r.kind || '';
    kind.style.cssText = 'margin-left:auto;font-size:11px;opacity:.55;';
    row.append(cb, name, kind);
    body.appendChild(row);
  });

  const actions = document.createElement('div');
  actions.style.cssText = 'display:flex;justify-content:flex-end;gap:10px;margin-top:14px;';
  const later = document.createElement('button');
  later.textContent = '稍后再说';
  later.style.cssText =
    'padding:7px 14px;border-radius:8px;border:1px solid var(--line,#ddd);' +
    'background:transparent;color:inherit;cursor:pointer;';
  later.onclick = closeBindPanel;
  const ok = document.createElement('button');
  ok.textContent = '绑定到本机';
  ok.style.cssText =
    'padding:7px 16px;border-radius:8px;border:0;background:var(--accent,#2563eb);' +
    'color:#fff;cursor:pointer;font-weight:600;';
  ok.onclick = async () => {
    ok.disabled = true;
    const ids = [...document.querySelectorAll('#bind-list input:checked')].map(i => i.value);
    if (!ids.length) { toast('请先勾选要绑定的资源', 'err'); ok.disabled = false; return; }
    let done = 0, fail = 0;
    for (const id of ids) {
      try {
        await invoke('bind_resource', { resourceId: id, machineGuid: dev });
        done++;
      } catch (e) {
        fail++;
      }
    }
    closeBindPanel();
    if (done) toast('已把 ' + done + ' 个资源绑定到本机', 'ok');
    if (fail) toast(fail + ' 个资源绑定失败（可能已被绑定或权限不符）', 'err');
  };
  actions.append(later, ok);

  card.append(title, desc, body, actions);
  mask.appendChild(card);
  document.body.appendChild(mask);
}
