/* ============================================================
   认证模块 — 登录（默认同源直连；可在折叠的「设置」中指定其他实例）、忘记密码
   ============================================================ */

/* ---------- 工号输入：4 位一组显示（借鉴手机号分段记忆规则） ----------
   纯数字内容自动按 4 位分组（8501 2345 6789），粘贴/输入均实时格式化；
   提交前去掉全部分隔符，A11服务只见纯数字。
   登录标识已彻底单一化（2026-11-28 定稿）：仅认工号，姓名/邮箱/手机号/身份证
   旧标识已关闭。 */
const GROUP_SEP = ' ';
function groupDigits(raw) {
  const d = raw.replace(/\D/g, '');
  if (d.length <= 4) return d;
  return d.replace(/(\d{4})(?=\d)/g, '$1' + GROUP_SEP);
}
(function initNumberInput() {
  const el = $('user');
  el.oninput = () => {
    if (!/^[\d\s\-]*$/.test(el.value)) return;
    const digits = el.value.replace(/\D/g, '');
    const pos = digits.length; // 光标始终落在末尾（工号从左到右顺序输入）
    el.value = groupDigits(el.value);
    try { el.setSelectionRange(pos ? el.value.length : 0, el.value.length); } catch (_) {}
  };
})();

/* ---------- 离线登录选项：网页版禁止选，终端版可勾选 ----------
   登录界面共用一份（网页版 / 终端内部页），按是否运行在 A11 桌面壳
   （window.__TAURI__）分流：纯浏览器没有本机通讯录副本与离线命令，禁用；
   A11 桌面终端允许用本机副本离线进入只读查看态，不另立离线登录界面。 */
const IS_TERMINAL = typeof window !== 'undefined' && !!window.__TAURI__;
(function initOfflineLoginOption() {
  const box = $('offline-login');
  const label = $('offline-opt');
  const note = $('offline-note');
  if (!box) return;
  box.disabled = !IS_TERMINAL;
  box.checked = false;
  if (label) label.classList.toggle('disabled', !IS_TERMINAL);
  if (note) note.textContent = IS_TERMINAL
    ? '读取本机通讯录副本，仅可查看'
    : '网页版不可离线登录';
  // 勾选离线登录只改变按钮动作，不禁用工号/密码/服务器地址：
  // 输入框始终可编辑，取消勾选即可用已填内容直接在线登录（用户 2026-12-29 定调）。
  const btn = $('btn-login');
  box.onchange = () => {
    if (btn) btn.textContent = box.checked ? '离线登录' : '登录';
  };
})();

$('btn-login').onclick = async () => {
  try {
    const offBox = $('offline-login');
    if (offBox && offBox.checked) {
      if (typeof enterOfflineFromLocal === 'function') {
        await enterOfflineFromLocal();
        return;
      }
      throw '离线登录仅 A11 桌面终端可用';
    }
    // 应用并持久化折叠区里的服务器地址；留空 = 同源直连当前服务器
    setApiBase($('server').value);
    // 登录通道 3 改 2（用户 2026-12-29 定调）：前端不传设备身份。
    // 桌面端由 Rust 桥按认证结果注入（已认证真实 GUID / 未认证空 guid → Terminal:0），
    // 网页版无 guid → 服务器同样回落 Terminal:0 保底设备（只读，仅可提交确认）。
    const creds = {
      id: $('user').value.replace(/[\s\-]/g, '').trim(),
      password: $('pass').value
    };
    // 仅内存暂存，供「对方未退出登录」弹层的「重新登录」按钮复用，不落盘。
    if (typeof SessionGuard !== 'undefined') SessionGuard.rememberLogin(creds.id, creds.password);
    await invokeEvents('login', creds);
    // 成功后由 app.js 的 ready 事件切换界面
  } catch (e) {
    toast(e, 'err');
  }
};

$('user').onkeydown = e => {
  if (e.key === 'Enter') { e.preventDefault(); $('btn-login').click(); }
};
$('pass').onkeydown = e => {
  if (e.key === 'Enter') { e.preventDefault(); $('btn-login').click(); }
};

/* ---------- 忘记密码 ---------- */
/* 当前无邮箱/短信渠道，找回流程需A11服务支持；这里提供联系管理员的占位弹层 */
$('btn-forgot').onclick = () => { $('forgot-mask').style.display = 'flex'; };
$('forgot-ok').onclick = () => { $('forgot-mask').style.display = 'none'; };
$('forgot-mask').onclick = e => {
  if (e.target === $('forgot-mask')) $('forgot-mask').style.display = 'none';
};

/* ---------- 服务器地址：回填 / 连通性自检 / 恢复直连 ----------
   能力保留但默认折叠。历史残留的跨源或已关闭实例地址会让带 Cookie 的登录请求
   被浏览器拦截（A11服务当前未实装 CORS）：core.js 的 getApiBase() 已忽略跨源值，
   index.html 的内联迁移脚本会清掉旧设置。这里补充自检与可操作的提示。 */
(function initServerField() {
  const el = $('server');
  if (!el) return;
  const fold = $('server-fold');
  const note = $('fold-note');
  const status = $('server-status');

  function render(base, msg, kind) {
    el.value = base;
    if (note) note.textContent = base ? '· ' + base : '· 直连当前服务器';
    if (status) {
      status.style.display = msg ? 'block' : 'none';
      status.textContent = msg || '';
      status.className = 'server-status' + (msg && kind ? ' ' + kind : '');
    }
    if (fold) fold.open = !!base || !!msg;
  }

  render(getApiBase(), '');

  // 手动改动即时生效；登录时再兜底设置一次
  el.addEventListener('change', () => {
    const raw = (el.value || '').trim().replace(/\/+$/, '');
    setApiBase(raw);
    const applied = getApiBase();
    if (raw && !applied) {
      render('', `已忽略 ${raw}：当前A11服务未开启跨域，只能连接与本页面同源的服务器（${location.origin}）。`, 'warn');
    } else {
      render(applied, '');
    }
  });

  // 一键恢复：清空自定义地址，回到当前页面所在服务器
  const reset = $('btn-reset-server');
  if (reset) reset.onclick = () => {
    setApiBase('');
    render('', '已恢复直连当前服务器，请重新登录。', 'ok');
  };

})();

/* ---------- 主动修改密码 ----------
   由工具列「改密」打开，可随时取消；后端不再有强制改密标志。 */
function showChangePwd() {
  const mask = $('pwd-mask');
  if (!mask) return;
  $('pwd-old').value = '';
  $('pwd-new').value = '';
  $('pwd-new2').value = '';
  mask.style.display = 'flex';
  setTimeout(() => $('pwd-old').focus(), 0);
}

function closeChangePwd() {
  const mask = $('pwd-mask');
  if (mask) mask.style.display = 'none';
}

async function submitChangePwd() {
  const oldPwd = $('pwd-old').value;
  const newPwd = $('pwd-new').value;
  const confirm = $('pwd-new2').value;
  if (!oldPwd) { toast('请输入当前密码', 'err'); return; }
  if (newPwd.length < 6) { toast('新密码至少 6 位', 'err'); return; }
  if (newPwd !== confirm) { toast('两次输入的新密码不一致', 'err'); return; }
  if (newPwd === oldPwd) { toast('新密码不能与当前密码相同', 'err'); return; }
  const btn = $('pwd-ok');
  btn.disabled = true;
  try {
    await invoke('change_password', { oldPassword: oldPwd, newPassword: newPwd });
    closeChangePwd();
    toast('密码修改成功，下次登录请使用新密码', 'ok');
  } catch (e) {
    toast(e, 'err');
  } finally {
    btn.disabled = false;
  }
}

$('pwd-ok').onclick = submitChangePwd;
$('pwd-cancel').onclick = closeChangePwd;
const changeBtn = $('btn-change-pwd');
if (changeBtn) changeBtn.onclick = showChangePwd;
['pwd-old', 'pwd-new', 'pwd-new2'].forEach(id => {
  $(id).onkeydown = e => {
    if (e.key === 'Enter') { e.preventDefault(); $('pwd-ok').click(); }
  };
});

