/* nvwa · 设置页脚本：读写本地设置并打开主窗口（服务器前端） */
const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);

async function init() {
  try {
    const s = await invoke('load_settings');
    $('url').value = s.server_url || '';
    $('trust').checked = !!s.trust_self_signed;
    $('grace').value = String(s.offline_valid_days || 7);
  } catch (e) {
    $('msg').textContent = '读取设置失败：' + e;
  }
}

$('save').onclick = async () => {
  $('msg').textContent = '';
  $('save').disabled = true;
  try {
    await invoke('save_settings', {
      serverUrl: $('url').value.trim(),
      trustSelfSigned: $('trust').checked,
      offlineValidDays: parseInt($('grace').value, 10) || 7
    });
    // save_settings 成功后由 Rust 侧打开主窗口并关闭本设置窗口
  } catch (e) {
    $('msg').textContent = String(e);
    $('save').disabled = false;
  }
};

$('url').addEventListener('keydown', (ev) => {
  if (ev.key === 'Enter') $('save').click();
});

init();
