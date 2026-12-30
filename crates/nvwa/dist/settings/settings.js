/* A11 · 设置页脚本：读写本地设置、检测网络连通并打开主窗口（服务器前端） */
const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);

function splitUrl(raw) {
  const s = String(raw || '').trim();
  try {
    const u = new URL(s.includes('://') ? s : 'https://' + s);
    return {
      scheme: u.protocol.replace(':', ''),
      host: u.hostname,
      port: u.port || (u.protocol === 'http:' ? '80' : '443'),
    };
  } catch (e) {
    return { scheme: 'https', host: '', port: '42024' };
  }
}

function composeUrl() {
  const scheme = $('scheme').value;
  const host = $('host').value.trim();
  const port = $('port').value.trim();
  if (!host) return '';
  return scheme + '://' + host + (port ? ':' + port : '');
}

function refreshPreview() {
  const url = composeUrl();
  $('preview').textContent = '当前连接：' + (url || '未填写服务器地址');
}

function setMsg(text, kind) {
  const el = $('msg');
  el.textContent = text || '';
  el.className = 'msg' + (kind ? ' ' + kind : '');
}

function fillFromUrl(raw) {
  const p = splitUrl(raw);
  $('scheme').value = p.scheme === 'http' ? 'http' : 'https';
  $('host').value = p.host;
  $('port').value = p.port;
  refreshPreview();
}

/** 支持在地址栏直接粘贴完整 https://ip:port，自动拆分到协议/地址/端口 */
$('host').addEventListener('input', () => {
  const v = $('host').value.trim();
  if (/^https?:\/\//i.test(v) || (v.includes(':') && !v.includes(']'))) {
    // IPv6 裸地址含多个冒号，只在像 host:port 时拆分
    const m = v.match(/^(https?:\/\/)?([^:/]+):(\d{1,5})$/i);
    if (m) {
      $('scheme').value = (m[1] || 'https:').replace(':', '').toLowerCase();
      $('host').value = m[2];
      $('port').value = m[3];
    }
  }
  refreshPreview();
});
$('scheme').addEventListener('change', refreshPreview);
$('port').addEventListener('input', refreshPreview);

function showPlugin(view) {
  const radios = document.querySelectorAll('input[name="semantic-model"]');
  radios.forEach(r => { r.checked = r.value === view.model_code; });
  const el = $('semantic-saved');
  if (el) {
    el.textContent = view.saved_at
      ? `插件已保存：${view.model_name}（本地语言模型 · id ${view.type_id}）`
      : `默认模型：${view.model_name}（本地语言模型 · id ${view.type_id}）`;
  }
}

function showYieldPolicy(p) {
  const banner = $('semantic-yield');
  const radios = document.querySelectorAll('input[name="semantic-model"]');
  if (!banner) return;
  if (p && p.yielded) {
    banner.textContent = '本机 A11 服务在运行（管理口 42025 可达）：客户端大模型载入通道已关闭（安装保留、停用不卸载）；关闭 A11 服务后自动恢复。请到「大模型」界面与 A11服务大模型 对话（人↔终端，不进通讯录）。';
    radios.forEach(r => { r.disabled = true; });
  } else {
    banner.textContent = '';
    radios.forEach(r => { r.disabled = false; });
  }
}

function initSemanticPlugin() {
  document.querySelectorAll('input[name="semantic-model"]').forEach(radio => {
    radio.onchange = async () => {
      const prev = $('semantic-saved').textContent;
      try {
        const view = await invoke('save_semantic_plugin', { model: radio.value });
        showPlugin(view);
      } catch (e) {
        setMsg('保存语义模型插件失败：' + e, 'err');
        $('semantic-saved').textContent = prev;
        const checked = document.querySelector('input[name="semantic-model"]:checked');
        if (checked) checked.checked = false;
        const saved = document.querySelector('input[name="semantic-model"][value="qwen3_1_7b"]');
        if (saved) saved.checked = true;
      }
    };
  });
  invoke('load_semantic_plugin').then(showPlugin).catch(() => {});
  invoke('llm_policy').then(showYieldPolicy).catch(() => {});
}

async function init() {
  invoke('settings_ready').catch(() => {});
  initSemanticPlugin();
  try {
    const s = await invoke('load_settings');
    fillFromUrl(s.server_url);
    $('trust').checked = !!s.trust_self_signed;
    $('grace').value = String(s.offline_valid_days || 7);
  } catch (e) {
    setMsg('读取设置失败：' + e, 'err');
  }
}

$('probe').onclick = async () => {
  const host = $('host').value.trim();
  const port = parseInt($('port').value, 10);
  if (!host || !port || port < 1 || port > 65535) {
    setMsg('请先填写服务器地址和有效端口', 'err');
    return;
  }
  $('probe').disabled = true;
  setMsg('正在检测 ' + host + ':' + port + ' …', '');
  try {
    const text = await invoke('probe_server', { host, port });
    setMsg(text, 'ok');
  } catch (e) {
    setMsg(String(e), 'err');
  } finally {
    $('probe').disabled = false;
  }
};

$('save').onclick = async () => {
  const url = composeUrl();
  if (!url) { setMsg('请填写服务器地址与端口', 'err'); return; }
  setMsg('', '');
  $('save').disabled = true;
  try {
    await invoke('save_settings', {
      serverUrl: url,
      trustSelfSigned: $('trust').checked,
      offlineValidDays: parseInt($('grace').value, 10) || 7,
    });
    // save_settings 成功后由 Rust 侧打开主窗口并关闭本设置窗口
  } catch (e) {
    setMsg(String(e), 'err');
    $('save').disabled = false;
  }
};

for (const id of ['host', 'port']) {
  $(id).addEventListener('keydown', (ev) => {
    if (ev.key === 'Enter') $('save').click();
  });
}

init();
