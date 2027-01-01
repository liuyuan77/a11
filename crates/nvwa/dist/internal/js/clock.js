/* 全端对时钟（2027-01-01 定调）：服务器时间为唯一权威。
 * 盘古开天校准并固化基准（server_info::clock_baseline），本机 OS 时钟不改动；
 * A11服务在 Ready / /api/cmd / /api/events 响应带 server_now_ms（内部北京毫秒），
 * 前端据 `server_now_ms - Date.now()` 求偏移并单调取时，只用于展示与定时触发参考，
 * 业务到期仍由服务器裁定。异常跳变（>60s）忽略，避免脏响应带飞界面时间。 */
const A11Clock = (() => {
  const MAX_DRIFT = 60_000;
  let offsetMs = 0;
  let synced = false;
  let lastNowMs = 0;
  let lastSyncAt = 0;

  function sync(serverNowMs) {
    if (!Number.isFinite(serverNowMs) || serverNowMs <= 0) return false;
    const local = Date.now();
    const candidate = serverNowMs - local;
    if (synced && Math.abs(candidate - offsetMs) > MAX_DRIFT) return false;
    offsetMs = candidate;
    synced = true;
    lastSyncAt = local;
    return true;
  }

  /** 与服务器 a11::clock::ClockBaseline::now_internal_ms() 同尺度的北京内部毫秒。 */
  function nowMs() {
    const candidate = Date.now() + offsetMs;
    if (candidate > lastNowMs) lastNowMs = candidate;
    return lastNowMs;
  }

  function status() {
    return { synced, offsetMs, lastSyncAt, nowMs: nowMs() };
  }

  return { sync, nowMs, status };
})();
