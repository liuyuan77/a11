/* 内容同步：把盘古定向下发的人事 / IT 内容拉到本地并落库（仅A11桌面壳内）。
 *
 * 链路（用户 2026-12-07 定调）：
 *   盘古勾选内容 + 指定人 → 服务器存增量（只投给该人）+ 开流程（holder=目标人）
 *   → 目标设备登录（收到 ready）→ 这里拉增量 → 交给壳落本地
 *   → 回执 ack_dispatch → 流程办结。
 *
 * 只在内部页（离线版）执行：外链网页版没有壳，写不了本地库；纯浏览器更不行。
 * 定向增量与公开增量混在一条链上，游标必须用A11服务回传的 cursor（序号会跳号）。
 *
 * 去 scope 后两类内容按广义资源锚点 i64 区分（IdKind::Resource<<48 | time）：
 * HR = (0x0002<<48)|3，IT = (0x0002<<48)|4。与A11服务 chain.deltas.resource_id 同维度。
 */
const CONTENT_ANCHORS = [
  { id: 562949953421315, cmd: 'pull_hr_deltas', name: '人事' }, // HR
  { id: 562949953421316, cmd: 'pull_it_deltas', name: 'IT' },   // IT
];
async function syncContent() {
  if (typeof INTERNAL === 'undefined' || !INTERNAL || !window.__TAURI__) return;
  const tauri = window.__TAURI__.core;

  for (const src of CONTENT_ANCHORS) {
    // 装载按设备蓝本：本机副本只有一份，以「这台机器给谁用」为准，不随登录人变。
    // 展示/编辑入口按 scopeAllowed（read_resources 已由服务器取设备∩本人交集）。
    if (typeof deviceAllows === 'function' && !deviceAllows(src.id)) continue;
    try {
      const cur = await tauri.invoke('content_cursor', { resourceId: src.id });
      const resp = await invokeEvents(src.cmd, { since: cur || '', limit: 200 });
      const deltas = (resp && resp.deltas) || [];
      if (!deltas.length) continue;
      const n = await tauri.invoke('save_content_blocks', {
        resourceId: src.id,
        blocks: deltas,
        cursor: (resp && resp.cursor) || ''
      });
      console.log('[content]', src.name, '落本地', n, '增量');
    } catch (e) {
      // 服务器判无权限 → 本机拿不到这个资源，按现状收手即可（清单本身已说明）。
      console.warn('[content]', src.name, '未取到（服务器拒绝或无发布）', e);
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
        toast('已收到「' + (it.summary || it.resource_id) + '」并保存到本机', 'ok');
      } catch (e) {
        console.warn('[content] 回执失败', it.flow_id, e);
      }
    }
  } catch (e) {
    // 没有分发或未登录：静默
  }
}

/* 本地内容查看：返回投影后的可读列表（离线也能看）。
 * 展示这一环按登录人：本机副本可能含设备能读、但这个人不能看的资源。 */
async function loadLocalContent(resourceId) {
  if (typeof INTERNAL === 'undefined' || !INTERNAL || !window.__TAURI__) return [];
  if (typeof scopeAllowed === 'function' && !scopeAllowed(resourceId)) return [];
  try {
    return await window.__TAURI__.core.invoke('load_content', { resourceId });
  } catch (e) {
    return [];
  }
}
