/* ============================================================
   人事编辑面板（女娲内部页面专用）
   —— 同步机制的可见入口：编辑动作 → 暂存 → 点保存压缩上传。

   数据模型对齐 §0B：一个编辑动作 = 一条增量记录（op + resource + 整行快照）。
   本面板提供一个通用动作录入器（底层入口），供验证与日常单点编辑；
   在未来接入各人事表的专用表单时，表单保存只需调用 hrStageAction 即可。
   ============================================================ */

const HrPanel = {
  OP_TEXT: { 1: '增 Insert', 2: '改 Update', 3: '删 Delete', 4: '标记 Mark' },

  init() {
    const stageBtn = $('hr-stage');
    if (stageBtn) stageBtn.onclick = () => this.stage();
    const saveBtn = $('hr-save');
    if (saveBtn) saveBtn.onclick = () => this.save();
    const clearHint = $('hr-fields');
    if (clearHint) clearHint.value = clearHint.value.trim();
  },

  /** 切到人事工具时刷新待保存计数。 */
  onShow() {
    this.refreshCount();
  },

  async refreshCount() {
    const el = $('hr-pending');
    if (!el) return;
    try {
      const n = await hrPendingCount();
      el.textContent = n > 0 ? `待保存 ${n} 条动作` : '无待保存动作';
      el.className = n > 0 ? 'hr-pending has' : 'hr-pending';
    } catch (e) {
      el.textContent = '—';
    }
  },

  async stage() {
    const resource = ($('hr-resource')?.value || '').trim();
    const op = Number($('hr-op')?.value || '2');
    const raw = ($('hr-fields')?.value || '').trim();
    if (!resource || !/^\d+$/.test(resource)) {
      toast('资源 id 必须是十进制数字串', 'err'); return;
    }
    if (op >= 1 && op <= 2 && !raw) {
      toast('增/改需要填写整行 JSON', 'err'); return;
    }
    // 校验 JSON 合法性并归一（删除/标记可留空）
    let fields = '{}';
    if (raw) {
      try { JSON.parse(raw); fields = raw; }
      catch (e) { toast('整行 JSON 格式错误：' + e.message, 'err'); return; }
    }
    try {
      await hrStageAction(op, resource, fields);
      toast(`已暂存：${this.OP_TEXT[op]} · ${resource}`, 'ok');
      $('hr-fields').value = '';
      this.refreshCount();
    } catch (e) {
      toast(typeof e === 'string' ? e : '暂存失败', 'err');
    }
  },

  async save() {
    // 本地粗筛：你是不是这台机器的登记主人（不是权限判定，最终以服务器为准）。
    if (typeof canWrite === 'function' && !canWrite()) {
      toast('这台设备上你没有写权（拥有人授权使用），改动只留在本机', 'err');
      this.log('保存被拦：当前登录人在这台设备上不可写');
      return;
    }
    const btn = $('hr-save');
    if (btn) btn.disabled = true;
    try {
      const n = await hrSave();
      toast(`已压缩 ${n} 条动作成 1 个增量包并上传`, 'ok');
      this.log(`保存成功：${n} 条动作 → 1 个增量包`);
      this.refreshCount();
    } catch (e) {
      toast(typeof e === 'string' ? e : '保存上传失败', 'err');
      this.log(`保存失败：${typeof e === 'string' ? e : e.message || e}`);
    } finally {
      if (btn) btn.disabled = false;
    }
  },

  log(msg) {
    const box = $('hr-log');
    if (!box) return;
    const line = document.createElement('div');
    line.className = 'hr-log-line';
    const d = new Date();
    line.textContent = `[${d.toLocaleTimeString('zh-CN', { timeZone: SYSTEM_TZ })}] ${msg}`;
    box.insertBefore(line, box.firstChild);
    while (box.children.length > 30) box.removeChild(box.lastChild);
  },
};
