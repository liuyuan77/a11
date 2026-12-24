/* I128 统一显示格式工具（纯显示，不编辑、不回写、不参与判定）。
 * 与后端 a11-core::I128 线上口径一一对应：16 字节小端 base64 不透明串；
 * 兼容十进制串（含负数）、32 位 hex 与旧版 36 字符 GUID 文本。
 * 与领域 Id 严格隔离：这里只做位模式格式化，绝不把结果当 Id 使用。
 */
const DisplayI128 = (() => {
  function hex(wire) {
    if (wire == null) return '';
    const s = String(wire).trim();
    if (!s) return '';
    if (/^[0-9A-Fa-f]{32}$/.test(s)) return s.toUpperCase();
    if (/^[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}$/.test(s)) {
      return s.replace(/-/g, '').toUpperCase();
    }
    if (/^-?\d+$/.test(s)) {
      return (BigInt(s) & 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFn)
        .toString(16).toUpperCase().padStart(32, '0');
    }
    // base64（16 字节小端，与 I128::to_base64 同口径）
    try {
      const bin = atob(s);
      if (bin.length !== 16) return '';
      let v = 0n;
      for (let i = 15; i >= 0; i--) v = (v << 8n) | BigInt(bin.charCodeAt(i));
      return v.toString(16).toUpperCase().padStart(32, '0');
    } catch (_) {
      return '';
    }
  }

  /** 展示成人眼熟悉的小写连字符 GUID；缺席 / 全 0 / 全 F 返回空串。 */
  function guid(wire) {
    const h = hex(wire);
    if (!h || /^0+$/.test(h) || /^F+$/.test(h)) return '';
    return (h.slice(0, 8) + '-' + h.slice(8, 12) + '-' + h.slice(12, 16) + '-' +
      h.slice(16, 20) + '-' + h.slice(20, 32)).toLowerCase();
  }

  return { hex, guid };
})();
