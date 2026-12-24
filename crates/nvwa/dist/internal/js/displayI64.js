/* I64 统一显示格式工具（纯显示，不编辑、不回写、不参与判定）。
 * 与后端 a11-core::I64 线上口径一一对应：8 字节小端 base64 不透明串；
 * 兼容十进制串（含负数）与迁移前 16 位 hex 文本。
 * 与领域 Id 类型严格隔离：这里只做位模式格式化，绝不把结果当 Id 使用。
 */
const DisplayI64 = (() => {
  function hex(wire) {
    if (wire == null) return '';
    const s = String(wire).trim();
    if (!s) return '';
    // 历史库 TEXT 形态：16 位 hex
    if (/^[0-9A-Fa-f]{16}$/.test(s)) return s.toUpperCase();
    // 十进制口径（含负数），BigInt 无损还原 64 位位模式
    if (/^-?\d+$/.test(s)) {
      return (BigInt(s) & 0xFFFFFFFFFFFFFFFFn)
        .toString(16).toUpperCase().padStart(16, '0');
    }
    // base64（8 字节小端，与 a11_id::wire_encode 同口径）
    try {
      const bin = atob(s);
      if (bin.length !== 8) return '';
      let v = 0n;
      for (let i = 7; i >= 0; i--) v = (v << 8n) | BigInt(bin.charCodeAt(i));
      return v.toString(16).toUpperCase().padStart(16, '0');
    } catch (_) {
      return '';
    }
  }
  return { hex };
})();
