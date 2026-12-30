/* ============================================================
   单会话协商界面（用户 2026-12-30 定调）

   同工号仅允许同时在线 1 次，但切换需双方提示：
   - 在线设备收到 other_device_login：20 秒倒计时 +「退出登录」/「不退出」
   - 登录发起方收到 login_waiting：等待对方下线；对方拒绝收到 login_refused
     （提示 +「重新登录」按钮）
   - 倒计时与优先级裁决全在服务端完成，本文件只负责展示与发送应答。
   ============================================================ */
const SessionGuard = (() => {
  let busy = false;          // 正处于协商（弹层未答复 / 等待下线）
  let activeRequestId = '';  // 当前协商单号
  let timer = null;
  let lastLogin = null;      // 仅内存保存最近一次登录凭据，供「重新登录」复用

  const PRIO_NAME = { 4: '主设备', 3: '自有设备', 2: '借用设备', 1: '网页或未认证设备' };

  function $(id) { return document.getElementById(id); }
  function clearTimer() {
    if (timer) { clearInterval(timer); timer = null; }
  }
  function show(el) { if (el) el.style.display = 'flex'; }
  function hide(el) { if (el) el.style.display = 'none'; }
  function setText(id, text) { const el = $(id); if (el) el.textContent = text || ''; }

  function hideAll() {
    clearTimer();
    hide($('takeover-mask'));
    hide($('wait-mask'));
    busy = false;
    activeRequestId = '';
  }

  /** 退回登录页（会话结束 / 取消等待 / 登录失败兜底） */
  function backToLogin(reason) {
    hideAll();
    if (typeof S !== 'undefined') S.me = null;
    // 已明确结束，避免 core.js 的「登录态已失效」兜底再弹一次
    if (typeof sessionLostPrompted !== 'undefined') {
      try { sessionLostPrompted = true; } catch (_) {}
    }
    const stage = $('stage');
    if (stage) stage.classList.remove('workbench');
    show($('auth'));
    if (typeof hideBoot === 'function') hideBoot();
    if (reason && typeof toast === 'function') toast(reason, 'err');
  }

  function countdown(id, secs, onZero) {
    clearTimer();
    let left = Math.max(0, Number(secs) || 20);
    setText(id, String(left));
    timer = setInterval(() => {
      left = Math.max(0, left - 1);
      setText(id, String(left));
      if (left === 0) {
        clearTimer();
        if (typeof onZero === 'function') onZero();
      }
    }, 1000);
  }

  /** 在线设备：另一台同工号设备正在登录 */
  function onOtherDeviceLogin(e) {
    activeRequestId = e.request_id || '';
    busy = true;
    setText('takeover-from', e.from_label || '另一台设备');
    setText('takeover-prio',
      `设备优先级：本机 ${PRIO_NAME[e.my_priority] || '未知'} / 对方 ${PRIO_NAME[e.from_priority] || '未知'}。` +
      '双方均坚持时按高优先级优先；平级维持当前登录状态。');
    setText('takeover-timer-note', '倒计时结束未答复将自动退出登录。');
    show($('takeover-mask'));
    countdown('takeover-countdown', e.countdown_secs, () => {
      setText('takeover-timer-note', '倒计时结束，正在自动退出登录…');
    });
  }

  /** 第二台：已通知在线设备，等待对方下线 */
  function onLoginWaiting(e) {
    activeRequestId = e.request_id || '';
    busy = true;
    setText('wait-target', e.target_label || '当前在线设备');
    setText('wait-timer-note', '对方可选择退出登录或坚持使用。');
    hide($('wait-refused'));
    show($('wait-panel'));
    show($('wait-mask'));
    countdown('wait-countdown', e.countdown_secs, () => {
      setText('wait-timer-note', '倒计时结束，正在确认登录结果…');
    });
  }

  /** 第二台：对方拒绝退出且优先级不低于本设备 */
  function onLoginRefused(e) {
    clearTimer();
    busy = false;
    activeRequestId = '';
    hide($('wait-panel'));
    setText('wait-refuse-reason', e.reason || '对方未退出登录，本次登录未成功');
    show($('wait-refused'));
    show($('wait-mask'));
  }

  /** 在线设备：本会话已结束（主动让位 / 超时 / 对方优先级更高） */
  function onSessionEnded(e) {
    backToLogin(e.reason || '当前会话已结束，请重新登录');
  }

  /** 在线设备：对方取消等待，维持当前登录 */
  function onTakeoverCancelled() {
    hideAll();
    if (typeof toast === 'function') toast('对方已取消本次登录', 'ok');
  }

  function rememberLogin(id, password) {
    lastLogin = { id: String(id || ''), password: String(password || '') };
  }

  function isBusy() { return busy; }

  function init() {
    const yieldBtn = $('takeover-yield');
    if (yieldBtn) yieldBtn.onclick = async () => {
      const req = activeRequestId;
      if (!req) return;
      busy = false;
      clearTimer();
      setText('takeover-timer-note', '正在退出登录…');
      try {
        await invoke('accept_takeover', { requestId: req });
      } catch (e) {
        toast(e, 'err');
      }
      // 服务端推送 session_ended 后切回登录页；此处不自行清 S.me，避免按钮连点。
    };

    const refuseBtn = $('takeover-refuse');
    if (refuseBtn) refuseBtn.onclick = async () => {
      const req = activeRequestId;
      if (!req) return;
      busy = false;
      clearTimer();
      try {
        await invoke('reject_takeover', { requestId: req });
        hide($('takeover-mask'));
      } catch (e) {
        toast(e, 'err');
      }
    };

    const retryBtn = $('wait-retry');
    if (retryBtn) retryBtn.onclick = async () => {
      const c = lastLogin;
      hideAll();
      if (!c || !c.id || !c.password) {
        backToLogin('请重新输入工号与密码登录');
        return;
      }
      try {
        await invokeEvents('login', c);
      } catch (e) {
        backToLogin(String((e && e.message) || e || '登录失败，请重新登录'));
      }
    };

    ['wait-back', 'wait-back-r'].forEach(id => {
      const btn = $(id);
      if (btn) btn.onclick = async () => {
        const req = activeRequestId;
        if (req) {
          try { await invoke('cancel_login_wait', { requestId: req }); } catch (_) {}
        }
        backToLogin('已取消本次登录，请重新登录');
      };
    });
  }

  if (typeof document !== 'undefined') {
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
    else init();
  }

  return {
    onOtherDeviceLogin, onLoginWaiting, onLoginRefused, onSessionEnded,
    onTakeoverCancelled, rememberLogin, hideAll, backToLogin, isBusy
  };
})();
