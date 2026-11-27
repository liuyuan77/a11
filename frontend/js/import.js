/* ============================================================
   PANGU 用户导入模块（特殊公民流程）
   PANGU 登录且服务端仅有 PANGU 一个用户时，由 app.js 切换进来。

   导入只在服务器启用时执行一次，确认后入口永久关闭，故「宁少勿错」：
   不合规的行整行不导入，并在下方「未导入人员」表中列出原因，
   后续用「人员录入」逐个补录。
   ============================================================ */

const Import = { rows: [], skipped: [], done: false };

function showImportView() {
  $('auth').style.display = 'none';
  $('app').style.display = 'none';
  $('import-view').style.display = 'block';
}

function hideImportView() {
  $('import-view').style.display = 'none';
  // 与 app.js 的 ready 分支一致：CSS 中 #app 默认 display:none，
  // 清空内联样式会让主界面回落到隐藏状态，必须显式设为 block。
  $('app').style.display = 'block';
  renderMe();
  renderConvs();
  renderUsers();
  // 导入完成后工作台复位：工具列回聊天、部门树默认展开、通讯录默认显示
  if (window.Workbench) Workbench.reset();
}

function renderImportRows() {
  const body = $('import-rows');
  body.innerHTML = Import.rows.map(r => `
    <tr>
      <td>${esc(r.name)}</td>
      <td>${esc(r.dept) || '—'}</td>
      <td>${esc(r.phone) || '—'}</td>
      <td>${esc(r.email) || '—'}</td>
      <td>${esc(r.username)}</td>
      <td>${esc(r.password)}</td>
      <td class="warn">${esc(r.warning) || ''}</td>
    </tr>`).join('');
  $('import-empty').style.display = Import.rows.length ? 'none' : '';
  $('import-count').textContent = Import.rows.length ? `共 ${Import.rows.length} 人` : '';
  $('import-confirm').disabled = Import.rows.length === 0;
}

/* 未导入人员：姓名 / 部门 / 手机号 / 原因 —— 补录时的对照清单 */
function renderImportSkipped() {
  $('import-skip-rows').innerHTML = Import.skipped.map(r => `
    <tr>
      <td>${esc(r.name) || '—'}</td>
      <td>${esc(r.dept) || '—'}</td>
      <td>${esc(r.phone) || '—'}</td>
      <td class="reason">${esc(r.reason)}</td>
    </tr>`).join('');
  const has = Import.skipped.length > 0;
  $('import-skip-wrap').style.display = has ? '' : 'none';
  $('import-skip-empty').style.display = has ? 'none' : '';
  $('import-copy-skip').style.display = has ? '' : 'none';
  // 导入完成后清单只存在于本页内存，离开即丢失 → 提示先复制
  $('import-skip-count').textContent = has
    ? `共 ${Import.skipped.length} 人未导入${Import.done ? '（离开本页后不再显示，请先复制清单）' : ''}`
    : '';
}

$('import-file').onchange = () => {
  const f = $('import-file').files[0];
  $('import-file-name').textContent = f ? `${f.name}（${(f.size / 1024).toFixed(1)} KB）` : '';
};

$('import-parse').onclick = async () => {
  const f = $('import-file').files[0];
  if (!f) return toast('请先选择花名册 .xlsx 文件', 'err');
  try {
    const buf = await f.arrayBuffer();
    const r = await apiFetch('/api/import_excel', {
      method: 'POST',
      headers: { 'Content-Type': 'application/octet-stream' },
      credentials: 'include',
      body: buf
    });
    const j = await r.json();
    if (!j.ok) throw j.error || '解析失败';
    Import.rows = j.users || [];
    Import.skipped = j.skipped_rows || [];
    Import.done = false;
    renderImportRows();
    renderImportSkipped();
    const skip = Import.skipped.length;
    toast(`解析完成：可导入 ${Import.rows.length} 人${skip ? `，${skip} 人整行不导入（见下方清单）` : ''}`, skip ? 'err' : 'ok');
  } catch (e) {
    toast(String(e && e.message ? e.message : e), 'err');
  }
};

$('import-copy-skip').onclick = async () => {
  const head = '姓名\t部门\t手机号\t未导入原因';
  const lines = Import.skipped.map(r => [r.name, r.dept, r.phone, r.reason].join('\t'));
  try {
    await navigator.clipboard.writeText([head, ...lines].join('\n'));
    toast('未导入清单已复制，可粘贴到补录表', 'ok');
  } catch (_) {
    toast('复制失败，请手动选择表格内容', 'err');
  }
};

$('import-confirm').onclick = async () => {
  // 导入完成后按钮变为「进入工作台」
  if (Import.done) return hideImportView();
  if (!Import.rows.length) return;
  const tip =
    `确认导入 ${Import.rows.length} 个用户？\n\n` +
    `导入只执行一次，确认后导入入口永久关闭。\n` +
    (Import.skipped.length
      ? `另有 ${Import.skipped.length} 人不会导入，需稍后用「人员录入」逐个补录。`
      : '');
  if (!confirm(tip)) return;
  $('import-confirm').disabled = true;
  try {
    const done = await invoke('import_users', { users: Import.rows });
    const created = done && done.created !== undefined ? done.created : Import.rows.length;
    // 服务端复核拦下的行（与库内已有用户重复等）也并入未导入清单
    const extra = (done && done.skipped_rows) || [];
    const list = await invoke('list_users');
    if (list && list.users) S.users = list.users;

    Import.rows = [];
    Import.skipped = extra.length ? extra : Import.skipped;
    Import.done = true;
    renderImportRows();
    $('import-empty').textContent = '已完成导入';
    $('import-empty').style.display = '';
    renderImportSkipped();
    $('import-confirm').textContent = '进入工作台';
    $('import-confirm').disabled = false;
    $('import-parse').disabled = true;
    $('import-file').disabled = true;

    const rest = Import.skipped.length;
    if (!rest) return hideImportView();
    toast(`已导入 ${created} 人；${rest} 人未导入（见下方清单，用「人员录入」补录）`, 'err');
  } catch (e) {
    $('import-confirm').disabled = false;
    toast(String(e && e.message ? e.message : e), 'err');
  }
};

$('import-logout').onclick = async () => {
  try { await invoke('logout'); } catch (_) {}
  location.reload();
};
