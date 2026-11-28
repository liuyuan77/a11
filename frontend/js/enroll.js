/* ============================================================
   用户信息录入模块（网页端没有 Excel 导入）

   花名册批量导入只属于 pangu 本地初始化工具（保存到固定路径）。网页端新增
   用户走这里：一个人一个人新建，速度不如 Excel，但检查严密。

   前端先做与后端 a11::enroll 完全一致的严格校验（姓名 / 手机号 11 位 /
   企业邮箱小写完整地址 / 身份证 GB11643 校验码），给出即时可读反馈；
   真正的入库校验 + 库内查重仍由服务端 create_user 再做一遍（宁少勿错）。
   ============================================================ */

const Enroll = { busy: false };

/* ---------- 与后端 enroll.rs 同规则的校验（返回 null = 通过，否则中文原因） ---------- */
function cleanPhone(raw) {
  return String(raw || '').replace(/[\s\u{3000}\-—−()（）]/gu, '');
}
function validCard(s) {
  s = String(s || '').trim().toUpperCase();
  if (!/^\d{17}[\dX]$/.test(s)) return false;
  const W = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
  const C = '10X98765432';
  let sum = 0;
  for (let i = 0; i < 17; i++) sum += (s.charCodeAt(i) - 48) * W[i];
  return C[sum % 11] === s[17];
}
function validEmail(t) {
  t = String(t || '').trim();
  if (!t || t === '/') return false;
  if (/[A-Z]/.test(t)) return false;
  const at = t.indexOf('@');
  if (at <= 0 || at !== t.lastIndexOf('@')) return false;
  const local = t.slice(0, at), domain = t.slice(at + 1);
  if (!/^[a-z][a-z0-9._-]*$/.test(local)) return false;
  if (!domain.includes('.') || !/^[a-z0-9.-]+$/.test(domain)) return false;
  return true;
}
/** 前端严格校验：返回中文原因或 null */
function checkEnrollForm(name, dept, phone, email, idcard) {
  if (!name.trim()) return '姓名为空';
  if (!/[\p{L}]/u.test(name)) return '姓名异常（无汉字/字母，疑似占位）';
  const p = cleanPhone(phone);
  if (!p) return '缺手机号';
  if (!/^\d{11}$/.test(p)) return '手机号不是 11 位数字';
  if (!email.trim()) return '企业邮箱为空';
  if (email.trim() === '/') return '企业邮箱为 / 占位（边缘人员，不使用本系统）';
  if (!validEmail(email)) return '企业邮箱含大写字母或格式不合规（须小写完整地址）';
  if (idcard.trim() && !validCard(idcard)) return '身份证校验码不通过';
  return null;
}

/* ---------- 视图切换 ---------- */
function showEnrollView() {
  $('auth').style.display = 'none';
  $('app').style.display = 'none';
  $('enroll-view').style.display = 'block';
  clearEnrollForm();
}
function hideEnrollView() {
  $('enroll-view').style.display = 'none';
  // CSS 中 #app 默认 display:none，必须显式设为 block（清空内联会回落到隐藏）
  $('app').style.display = 'block';
  renderMe();
  renderConvs();
  renderUsers();
  if (window.Workbench) Workbench.reset();
}
function clearEnrollForm() {
  ['enroll-name', 'enroll-dept', 'enroll-phone', 'enroll-email', 'enroll-idcard'].forEach(id => {
    if ($(id)) $(id).value = '';
  });
  const err = $('enroll-error');
  if (err) { err.style.display = 'none'; err.textContent = ''; }
}
function showEnrollError(msg) {
  const err = $('enroll-error');
  err.textContent = msg;
  err.style.display = 'block';
}

/* ---------- 工号 4 位一组显示（与登录/资料卡一致） ---------- */
function groupId(id) {
  const d = String(id).replace(/\D/g, '');
  return d.length <= 4 ? d : d.replace(/(\d{4})(?=\d)/g, '$1 ');
}

/* ---------- 提交单人录入 ---------- */
$('enroll-submit').onclick = async () => {
  if (Enroll.busy) return;
  const name = $('enroll-name').value;
  const dept = $('enroll-dept').value;
  const phone = $('enroll-phone').value;
  const email = $('enroll-email').value;
  const idcard = $('enroll-idcard').value;

  const bad = checkEnrollForm(name, dept, phone, email, idcard);
  if (bad) { showEnrollError(bad); return; }

  Enroll.busy = true;
  const btn = $('enroll-submit');
  btn.disabled = true;
  btn.textContent = '录入中…';
  try {
    const ev = await invoke('create_user', {
      name: name.trim(), dept: dept.trim(), phone, email: email.trim(), idCard: idcard.trim()
    });
    const user = ev && ev.user;
    if (!user || !user.id) throw '服务端未返回新建用户';
    // 成功后展示工号 + 初始密码，供线下转交本人
    $('er-name').textContent = user.name || name.trim();
    $('er-id').textContent = groupId(user.id);
    $('er-pwd').textContent = ev.initial_password || '—';
    const warn = $('er-warn');
    if (ev.warning) { warn.textContent = ev.warning; warn.style.display = 'block'; }
    else warn.style.display = 'none';
    $('enroll-result').style.display = 'block';
    clearEnrollForm();
    toast(`已录入 ${user.name || name.trim()}，工号 ${groupId(user.id)}`, 'ok');
  } catch (e) {
    showEnrollError(String(e && e.message ? e.message : e));
  } finally {
    Enroll.busy = false;
    btn.disabled = false;
    btn.textContent = '录入此人';
  }
};

$('er-copy-id').onclick = async () => {
  try { await navigator.clipboard.writeText($('er-id').textContent.replace(/\s/g, '')); toast('工号已复制', 'ok'); }
  catch (_) { toast('复制失败，请手动选择', 'err'); }
};
$('er-copy-pwd').onclick = async () => {
  try { await navigator.clipboard.writeText($('er-pwd').textContent); toast('初始密码已复制', 'ok'); }
  catch (_) { toast('复制失败，请手动选择', 'err'); }
};

$('enroll-done').onclick = () => hideEnrollView();
$('enroll-logout').onclick = async () => {
  try { await invoke('logout'); } catch (_) {}
  location.reload();
};

// Enter 提交（部门/邮箱等输入框）
['enroll-name', 'enroll-dept', 'enroll-phone', 'enroll-email', 'enroll-idcard'].forEach(id => {
  const el = $(id);
  if (el) el.onkeydown = e => {
    if (e.key === 'Enter') { e.preventDefault(); $('enroll-submit').click(); }
  };
});

window.Enroll = Enroll;
