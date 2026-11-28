"""nvwa 进程级退出案例（可复核）。

启动一个独立的 nvwa 实例 → 等主窗口出现 → 向主窗口发 WM_CLOSE
→ 验证进程确实退出、不留「幽灵进程」。

这正是此前缺失的退出案例：过去只有「补了退出代码」的说法，
没有任何能证明「点 X 真的退得掉」的可执行验证。

用法：python crates/nvwa/tests/exit_case.py
前提：先 cargo build --bin nvwa；target/debug/nvwa_settings.json 指向可达的 server
      （没有 server 时 nvwa 开设置窗，本案例会等不到 main 窗口而失败）。
"""

import ctypes
import os
import shutil
import subprocess
import sys
import tempfile
import time
from ctypes import wintypes

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", ".."))
EXE = os.path.join(ROOT, "target", "debug", "nvwa.exe")

WM_CLOSE = 0x0010
user32 = ctypes.WinDLL("user32", use_last_error=True)
_enum_proc = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
user32.IsWindowVisible.argtypes = [wintypes.HWND]
user32.GetWindowTextLengthW.argtypes = [wintypes.HWND]
user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]


def visible_windows_of(pid):
    """返回 [(hwnd, title), ...]。按标题区分 main / settings 窗口。"""
    found = []

    def cb(hwnd, _):
        p = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(p))
        if p.value == pid and user32.IsWindowVisible(hwnd):
            n = user32.GetWindowTextLengthW(hwnd)
            buf = ctypes.create_unicode_buffer(n + 1)
            user32.GetWindowTextW(hwnd, buf, n + 1)
            found.append((hwnd, buf.value))
        return True

    user32.EnumWindows(_enum_proc(cb), 0)
    return found


def main():
    if not os.path.isfile(EXE):
        sys.exit(f"[exit-case] 找不到 {EXE}，请先 cargo build --bin nvwa")

    # 隔离 WebView2 user-data 目录，避免与用户已在运行的 nvwa 实例抢占同一目录
    # （不隔离时第二个实例会 failed to create webview 而回退设置窗，测不到主窗退出）。
    udf = tempfile.mkdtemp(prefix="nvwa-exit-case-")
    env = os.environ.copy()
    env["WEBVIEW2_USER_DATA_FOLDER"] = udf
    p = subprocess.Popen([EXE], env=env)
    pid = p.pid
    print(f"[exit-case] 启动 nvwa pid={pid}（隔离 WebView2 数据目录）")

    deadline = time.time() + 40
    hwnd = None
    while time.time() < deadline:
        wins = visible_windows_of(pid)
        if wins:
            print(f"[exit-case] 可见窗口：{wins}")
            # 精确锁定主窗口（标题含「综合通讯」）；否则退而求其次取第一个。
            main = [h for h, t in wins if "综合通讯" in t]
            hwnd = main[0] if main else wins[0][0]
            break
        if p.poll() is not None:
            shutil.rmtree(udf, ignore_errors=True)
            sys.exit(f"[exit-case] FAIL 进程过早退出 rc={p.returncode}")
        time.sleep(0.4)

    if hwnd is None:
        p.terminate()
        p.wait(timeout=5)
        shutil.rmtree(udf, ignore_errors=True)
        sys.exit("[exit-case] FAIL 未等到可见主窗口（settings 是否指向可达 server？）")

    print(f"[exit-case] 主窗口 hwnd={hwnd}，发送 WM_CLOSE 模拟点 X")
    user32.PostMessageW(hwnd, WM_CLOSE, 0, 0)

    try:
        rc = p.wait(timeout=20)
    except subprocess.TimeoutExpired:
        p.terminate()
        p.wait(timeout=5)
        shutil.rmtree(udf, ignore_errors=True)
        sys.exit("[exit-case] FAIL 发 WM_CLOSE 后进程仍在（幽灵进程），退出能力失效")

    shutil.rmtree(udf, ignore_errors=True)
    print(f"[exit-case] PASS 主窗口关闭后进程退出 rc={rc}，无幽灵进程")
    return 0


if __name__ == "__main__":
    sys.exit(main())
