/* nvwa · Markdown 编辑器前端：三视图切换 + 打开/编辑/保存
 * 渲染全部走 Rust 命令 md_render（已做 XSS 清洗），前端只管切换与展示。 */
const { invoke } = window.__TAURI__.core;

const $ = (id) => document.getElementById(id);
const editor = $('editor');
const preview = $('preview');
const paneEdit = $('pane-edit');
const panePreview = $('pane-preview');

const S = {
  path: '',        // 当前文件路径，空 = 未保存
  name: '未命名.md',
  dirty: false,
  mode: 'edit',    // edit | preview | both
  timer: null,
};

function msg(text) { $('st-msg').textContent = text || ''; }

function refreshStatus() {
  $('title').textContent = S.name;
  $('dirty').textContent = S.dirty ? '● 未保存' : '';
  $('st-path').textContent = S.path || '未保存';
  $('st-len').textContent = editor.value.length + ' 字符';
}

function markDirty() {
  if (!S.dirty) { S.dirty = true; refreshStatus(); }
}

/* ------- 渲染预览（防抖，仅预览/分栏模式需要） ------- */
function scheduleRender() {
  if (S.mode === 'edit') return;
  clearTimeout(S.timer);
  S.timer = setTimeout(async () => {
    try {
      const r = await invoke('md_render', { src: editor.value });
      preview.innerHTML = r.html;
    } catch (e) {
      msg('渲染失败：' + e);
    }
  }, 120);
}

function renderNow() {
  clearTimeout(S.timer);
  invoke('md_render', { src: editor.value })
    .then((r) => { preview.innerHTML = r.html; })
    .catch((e) => msg('渲染失败：' + e));
}

/* ------- 三视图切换 ------- */
function setMode(mode) {
  S.mode = mode;
  document.querySelectorAll('#modes button').forEach((b) => {
    b.classList.toggle('active', b.dataset.mode === mode);
  });
  paneEdit.classList.toggle('hidden', mode === 'preview');
  panePreview.classList.toggle('hidden', mode === 'edit');
  if (mode !== 'edit') renderNow();
}

/* ------- 文件操作 ------- */
async function doOpen() {
  try {
    const doc = await invoke('md_open');
    if (!doc) return; // 取消
    S.path = doc.path;
    S.name = doc.name;
    editor.value = doc.content;
    S.dirty = false;
    msg('');
    refreshStatus();
    if (S.mode !== 'edit') renderNow();
  } catch (e) { msg('打开失败：' + e); }
}

async function doSave() {
  try {
    if (!S.path) { await doSaveAs(); return; }
    await invoke('md_save', { path: S.path, content: editor.value });
    S.dirty = false;
    msg('已保存');
    refreshStatus();
    setTimeout(() => msg(''), 2000);
  } catch (e) { msg('保存失败：' + e); }
}

async function doSaveAs() {
  try {
    const path = await invoke('md_save_as', {
      content: editor.value,
      defaultName: S.name,
    });
    if (!path) return; // 取消
    S.path = path;
    S.name = await invoke('md_file_name', { path });
    S.dirty = false;
    msg('已另存为');
    refreshStatus();
    setTimeout(() => msg(''), 2000);
  } catch (e) { msg('另存失败：' + e); }
}

function doNew() {
  editor.value = '';
  S.path = '';
  S.name = '未命名.md';
  S.dirty = false;
  msg('');
  refreshStatus();
  preview.innerHTML = '';
  editor.focus();
}

/* ------- 事件绑定 ------- */
editor.addEventListener('input', () => { markDirty(); scheduleRender(); refreshStatus(); });

// Tab 键插入两个空格
editor.addEventListener('keydown', (e) => {
  if (e.key === 'Tab') {
    e.preventDefault();
    const s = editor.selectionStart, en = editor.selectionEnd;
    editor.value = editor.value.slice(0, s) + '  ' + editor.value.slice(en);
    editor.selectionStart = editor.selectionEnd = s + 2;
    editor.dispatchEvent(new Event('input'));
  }
});

document.addEventListener('keydown', (e) => {
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
    e.preventDefault();
    doSave();
  }
});

$('btn-new').onclick = doNew;
$('btn-open').onclick = doOpen;
$('btn-save').onclick = doSave;
$('btn-saveas').onclick = doSaveAs;
document.querySelectorAll('#modes button').forEach((b) => {
  b.onclick = () => setMode(b.dataset.mode);
});

refreshStatus();
