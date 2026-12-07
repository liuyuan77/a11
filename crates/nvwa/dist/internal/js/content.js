/* 内容同步：把盘古定向下发的人事 / IT 内容拉到本地并落库（仅女娲壳内）。
 *
 * 链路（用户 2026-12-07 定调）：
 *   盘古勾选内容 + 指定人 → 服务器存块（只投给该人）+ 开流程（holder=目标人）
 *   → 目标设备登录（收到 ready）→ 这里拉块 → 交给壳落本地
 *   → 回执 ack_dispatch → 流程办结。
 *
 * 只在内部页（离线版）执行：外链网页版没有壳，写不了本地库；纯浏览器更不行。
 * 定向块与公开块混在一条链上，游标必须用服务端回传的 cursor（序号会跳号）。
 */
async function syncContent() {
  if (typeof INTERNAL === 'undefined' || !INTERNAL || !window.__TAURI__) return;
  const tauri = window.__TAURI__.core;

  for (const scope of ['hr', 'it']) {
    // 客户端这一环：按登录用户权限 ∩ 设备权限决定拉什么（服务器只判设备）。
    if (typeof scopeAllowed === 'function' && !scopeAllowed(scope)) continue;
    try {
      const cur = await tauri.invoke('content_cursor', { scope });
      const resp = await invokeEvents(
        scope === 'hr' ? 'pull_hr_blocks' : 'pull_it_blocks',
        { since: cur || '', limit: 200 }
      );
      const blocks = (resp && resp.blocks) || [];
      if (!blocks.length) continue;
      const n = await tauri.invoke('save_content_blocks', {
        scope,
        blocks,
        cursor: (resp && resp.cursor) || ''
      });
      console.log('[content]', scope, '落本地', n, '块');
    } catch (e) {
      console.warn('[content]', scope, '同步失败', e);
    }
  }

  // 落库完成 → 回执：内容真正到机器上了，流程才算办结。
  try {
    const d = await invokeEvents('list_dispatches', {});
    const items = (d && d.items) || [];
    for (const it of items) {
      if (it.state !== 'active') continue;
      try {
        await invokeEvents('ack_dispatch', { flowId: it.flow_id });
        toast('已收到「' + (it.summary || it.scope) + '」并保存到本机', 'ok');
      } catch (e) {
        console.warn('[content] 回执失败', it.flow_id, e);
      }
    }
  } catch (e) {
    // 没有分发或未登录：静默
  }
}

/* 本地内容查看：返回投影后的可读列表（离线也能看）。 */
async function loadLocalContent(scope) {
  if (typeof INTERNAL === 'undefined' || !INTERNAL || !window.__TAURI__) return [];
  try {
    return await window.__TAURI__.core.invoke('load_content', { scope });
  } catch (e) {
    return [];
  }
}
