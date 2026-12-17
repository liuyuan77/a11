# -*- coding: utf-8 -*-
"""e2e：管理口优雅重启（Stop/Restart 两条动作路径）。

独立临时库 + 独立端口起 server.exe，覆盖：
  1. 非 PANGU / 未登录发起重启被拒；
  2. PANGU 登录 → POST /api/restart → 老进程以 0 退出；
  3. 新进程沿用同一端口/库路径重新接管，管理会话失效需重新登录；
  4. 审计日志记录 mgmt_restart；
  5. 新进程再走 /api/shutdown 正常退出，端口释放。

用法：python crates/a11-server/tests/e2e_restart.py
前提：先 cargo build --bin server --bin pangu。
"""
import http.cookiejar
import json
import os
import re
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.request

PORT = 43320
MPORT = 43321
BASE = "http://127.0.0.1:%d" % PORT
MB = "http://127.0.0.1:%d" % MPORT
_BIN = os.path.join(os.path.dirname(__file__), "..", "..", "..", "target", "debug")
SERVER = os.path.join(_BIN, "server.exe")
PANGU = os.path.join(_BIN, "pangu.exe")


def new_opener():
    jar = http.cookiejar.CookieJar()
    return urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))


def req(opener, url, method="GET", body=None, expect=None):
    data = None
    headers = {}
    if body is not None:
        data = json.dumps(body).encode("utf-8")
        headers["Content-Type"] = "application/json"
    r = urllib.request.Request(url, data=data, headers=headers, method=method)
    try:
        with opener.open(r, timeout=8) as resp:
            raw = resp.read().decode("utf-8")
            code = resp.status
    except urllib.error.HTTPError as e:
        raw = e.read().decode("utf-8")
        code = e.code
    try:
        obj = json.loads(raw)
    except Exception:
        obj = {"raw": raw}
    if expect is not None:
        assert code == expect, "HTTP %s != %s: %s %s" % (code, expect, url, raw)
    return code, obj


def port_open(port):
    try:
        s = socket.create_connection(("127.0.0.1", port), timeout=0.6)
        s.close()
        return True
    except Exception:
        return False


def wait_port(port, timeout=15, want=True):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if port_open(port) == want:
            return
        time.sleep(0.25)
    raise RuntimeError("port %d did not become %s" % (port, "open" if want else "closed"))


def pangu_login(manage_base):
    mgmt = new_opener()
    code, obj = req(mgmt, manage_base + "/api/login", "POST",
                    {"id": "11", "password": "admin123"}, expect=200)
    assert obj.get("ok") is True, obj
    return mgmt


def kill_listeners(ports):
    """兜底清理：按端口找 PID 强杀（仅用于本测试的独立高位端口）。"""
    try:
        out = subprocess.run(["netstat", "-ano"], capture_output=True, text=True, timeout=8).stdout
    except Exception:
        return
    pids = set()
    for line in out.splitlines():
        if not line.strip().lower().startswith("tcp"):
            continue
        m = re.search(r"127\.0\.0\.1:(\d+)\s+\S+\s+LISTENING\s+(\d+)", line)
        if m and int(m.group(1)) in ports:
            pids.add(m.group(2))
    for pid in pids:
        subprocess.run(["taskkill", "/PID", pid, "/F"],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def main():
    tmp = tempfile.mkdtemp(prefix="a11_restart_")
    db = os.path.join(tmp, "a11.db")
    audit = os.path.join(tmp, "audit.log")
    subprocess.run([PANGU, "--init", db], check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)

    env = dict(os.environ)
    env.update({"A11_DB": db, "A11_AUDIT_LOG": audit, "A11_MANAGE_PORT": str(MPORT)})
    for k in ("A11_TLS", "A11_ADDR"):
        env.pop(k, None)
    proc = subprocess.Popen([SERVER, "127.0.0.1:%d" % PORT], env=env, cwd=tmp,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        wait_port(PORT)
        wait_port(MPORT)

        # 1. 鉴权：未登录 / 非 PANGU 均被拒
        anon = new_opener()
        req(anon, MB + "/api/restart", "POST", expect=401)
        req(anon, MB + "/api/login", "POST",
            {"id": "8501", "password": "admin123"}, expect=403)

        mgmt = pangu_login(MB)
        print("  mgmt login OK")

        # 2. 发起重启：老进程应 0 退出
        code, obj = req(mgmt, MB + "/api/restart", "POST", expect=200)
        assert obj.get("ok"), obj
        rc = proc.wait(timeout=15)
        assert rc == 0, "重启时老进程应正常退出(0)，实际 %s" % rc
        print("  restart signal OK, old process exit code = 0")

        # 3. 新进程重新接管端口（旧管理会话失效）
        wait_port(PORT, timeout=15)
        wait_port(MPORT, timeout=15)
        code, obj = req(mgmt, MB + "/api/status", expect=401)
        assert obj.get("ok") is False, obj
        mgmt2 = pangu_login(MB)
        code, obj = req(mgmt2, MB + "/api/status", expect=200)
        st = obj["status"]
        assert st["listen"] == "127.0.0.1:%d" % PORT, obj
        assert st["manage_listen"] == "127.0.0.1:%d" % MPORT, obj
        assert st["users"] == 1, obj  # 同一临时库
        print("  new process took over OK: listen=%s users=%d" % (st["listen"], st["users"]))

        # 4. 审计留痕
        with open(audit, encoding="utf-8") as f:
            text = f.read()
        assert "mgmt_restart" in text, text
        print("  mgmt_restart audit OK")

        # 5. 新进程再优雅关停，端口释放
        code, obj = req(mgmt2, MB + "/api/shutdown", "POST", expect=200)
        assert obj.get("ok"), obj
        wait_port(MPORT, timeout=15, want=False)
        print("  new process graceful shutdown OK, ports released")
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except Exception:
                proc.kill()
        # 重启出来的进程不是本测试的直接子进程，按端口兜底清理
        if port_open(MPORT) or port_open(PORT):
            kill_listeners({PORT, MPORT})

    print("ALL PASS: e2e_restart")


if __name__ == "__main__":
    main()
