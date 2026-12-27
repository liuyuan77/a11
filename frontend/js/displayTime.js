/* ============================================================
   a11 前端「显示时间」工具 — 只格式化，不换算
   ------------------------------------------------------------
   依赖：core.js 的 SYSTEM_TZ（前端时区唯一来源），须在其后加载。

   职责边界（见《时间规范》§五）：
   · 只处理 genuinely 来自 OS / Unix 的时间：文件 mtime、当前时钟。
   · 输入 Unix 毫秒或 Date，输出按 SYSTEM_TZ 格式化的可读串给用户看。
   · 不内建任何时间基准偏移（不写死任何 epoch 毫秒常量）。
   · 不接收、不换算 const-time i64。业务时间由A11服务在接口处换算成
     可读串下发，前端直接显示，永远不要喂给本工具。
   · 强制带 timeZone，杜绝「换台机器就变时间」；空值兜底，不露脏数字。

   一句话：这里没有"时间库"，只有一个把 OS 时间显示给人看的格式化器。
   ============================================================ */

const DisplayTime = {
  /** Unix 毫秒 → 本地日期串（如 2026/12/20）。空值返回空串。 */
  date(unixMs) {
    if (!unixMs) return '';
    const d = new Date(unixMs);
    if (isNaN(d.getTime())) return '';
    return d.toLocaleDateString('zh-CN', { timeZone: SYSTEM_TZ });
  },

  /** Date（默认当前时刻）→ 本地时钟串（如 17:47:19）。 */
  clock(value) {
    const d = value instanceof Date ? value : new Date();
    if (isNaN(d.getTime())) return '';
    return d.toLocaleTimeString('zh-CN', { timeZone: SYSTEM_TZ });
  },
};
