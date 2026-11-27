/* ============================================================
   认证模块 — 登录（默认同源直连；可在折叠的「服务器设置」中指定其他实例）、忘记密码
   ============================================================ */

$('btn-login').onclick = async () => {
  try {
    // 应用并持久化折叠区里的服务器地址；留空 = 同源直连当前服务器
    setApiBase($('server').value);
    await invokeEvents('login', {
      username: $('user').value.trim(),
      password: $('pass').value
    });
    // 成功后由 app.js 的 ready 事件切换界面
  } catch (e) {
    toast(e, 'err');
  }
};

$('pass').onkeydown = e => {
  if (e.key === 'Enter') { e.preventDefault(); $('btn-login').click(); }
};

/* ---------- 忘记密码 ---------- */
/* 当前无邮箱/短信渠道，找回流程需服务端支持；这里提供联系管理员的占位弹层 */
$('btn-forgot').onclick = () => { $('forgot-mask').style.display = 'flex'; };
$('forgot-ok').onclick = () => { $('forgot-mask').style.display = 'none'; };
$('forgot-mask').onclick = e => {
  if (e.target === $('forgot-mask')) $('forgot-mask').style.display = 'none';
};

/* ---------- 服务器地址：回填 / 连通性自检 / 恢复直连 ----------
   能力保留但默认折叠。历史残留的跨源或已关闭实例地址会让带 Cookie 的登录请求
   被浏览器拦截（服务端当前未实装 CORS）：core.js 的 getApiBase() 已忽略跨源值，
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
      render('', `已忽略 ${raw}：当前服务端未开启跨域，只能连接与本页面同源的服务器（${location.origin}）。`, 'warn');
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

