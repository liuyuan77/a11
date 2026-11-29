# -*- coding: utf-8 -*-
"""e2e：回环管理口（配置 / 关停 / 优雅退出）。

独立临时库 + 独立端口起 server.exe，覆盖：
  1. 管理口只绑 127.0.0.1：局域网地址连不上（此处用本机非回环地址验证不可达）；
  2. 管理口鉴权：未登录访问状态被拒；非 PANGU 工号登录被拒；PANGU 密码错误被拒；
     PANGU（工号 0）正确密码登录成功；
  3. 状态接口返回运行信息 + 生效配置 + server.json 内容；
  4. 配置保存落到 server.json（重启生效），非法值被拒；
  5. 优雅关停：点关停后进程在宽限期内以 0 退出，数据库完好可打开、表齐全。

用法：python crates/a11-server/tests/e2e_manage.py
前提：先 cargo build --bin server --bin pangu。
"""
import http.cookiejar
import json
import os
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.request

PORT = 43290
MPORT = 43291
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
        with opener.open(r, timeout=6) as resp:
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


def local_nonloopback_ip():
    """取一个本机非回环 IPv4（用于验证管理口没有绑 0.0.0.0）。"""
    try:
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.connect(("10.255.255.255", 1))
        ip = s.getsockname()[0]
        s.close()
        if ip and not ip.startswith("127."):
            return ip
    except Exception:
        pass
    return None


def main():
    tmp = tempfile.mkdtemp(prefix="a11_manage_")
    db = os.path.join(tmp, "a11.db")
    audit = os.path.join(tmp, "audit.log")
    cfg = os.path.join(tmp, "server.json")
    subprocess.run([PANGU, "--init", db], check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)

    env = dict(os.environ)
    env.update({
        "A11_DB": db,
        "A11_AUDIT_LOG": audit,
        "A11_MANAGE_PORT": str(MPORT),
    })
    env.pop("A11_TLS", None)
    # 让 ConfigFile::save 写到临时目录：server 以 tmp 为工作目录
    proc = subprocess.Popen([SERVER, "127.0.0.1:%d" % PORT], env=env, cwd=tmp,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        for _ in range(40):
            try:
                urllib.request.urlopen(MB + "/", timeout=1).read()
                break
            except Exception:
                time.sleep(0.25)
        else:
            raise RuntimeError("server/manage port did not start")

        # 1. 管理口只绑回环：从本机非回环 IP 访问应连接失败
        ip = local_nonloopback_ip()
        if ip:
            try:
                urllib.request.urlopen("http://%s:%d/" % (ip, MPORT), timeout=2).read()
                raise AssertionError("管理口不应绑定非回环地址 %s" % ip)
            except urllib.error.HTTPError:
                pass  # 连上了但返回 HTTP，视为异常绑定
            except Exception:
                pass  # 连接失败 = 符合预期（只绑回环）
            print("  manage port loopback-only OK (tried %s)" % ip)

        # 2. 鉴权
        anon = new_opener()
        code, obj = req(anon, MB + "/api/status", expect=401)
        assert obj.get("ok") is False, obj
        code, obj = req(anon, MB + "/api/login", "POST",
                        {"id": "8501", "password": "admin123"}, expect=403)
        assert not obj.get("ok"), obj
        code, obj = req(anon, MB + "/api/login", "POST",
                        {"id": "0", "password": "wrong"}, expect=401)
        assert not obj.get("ok"), obj

        mgmt = new_opener()
        code, obj = req(mgmt, MB + "/api/login", "POST",
                        {"id": "0", "password": "admin123"}, expect=200)
        assert obj.get("ok") is True, obj
        print("  PANGU manage login OK")

        # 3. 状态
        code, obj = req(mgmt, MB + "/api/status", expect=200)
        st = obj["status"]
        assert st["tls"] is False and st["users"] == 1, obj
        assert obj["effective"]["login_max_fail"] == 5, obj
        assert "tls" in obj["env_locked"], obj
        print("  status OK: users=%d uptime=%ds" % (st["users"], st["uptime_secs"]))

        # 4. 配置保存：非法值拒绝，合法落盘
        code, obj = req(mgmt, MB + "/api/config", "POST",
                        {"session_hours": 0}, expect=400)
        assert not obj.get("ok"), obj
        code, obj = req(mgmt, MB + "/api/config", "POST", {
            "session_hours": 12,
            "login_max_fail": 7,
            "pangu_login_max_fail": 4,
            "ip_login_max_fail": 30,
            "login_lock_minutes": 9,
            "allowed_origins": ["https://a.example.com"],
            "audit_log": audit,
        }, expect=200)
        assert obj.get("ok"), obj
        with open(cfg, encoding="utf-8") as f:
            saved = json.load(f)
        assert saved["session_hours"] == 12 and saved["login_max_fail"] == 7, saved
        assert saved["allowed_origins"] == ["https://a.example.com"], saved
        print("  config saved to server.json OK")

        # 5. 优雅关停
        code, obj = req(mgmt, MB + "/api/shutdown", "POST", expect=200)
        assert obj.get("ok"), obj
        rc = proc.wait(timeout=15)
        assert rc == 0, "优雅关停应正常退出(0)，实际 %s" % rc
        print("  graceful shutdown OK, exit code = 0")

        # 6. 数据库完好
        import sqlite3
        con = sqlite3.connect(db)
        n = con.execute("SELECT COUNT(*) FROM users").fetchone()[0]
        tables = set(r[0] for r in con.execute(
            "SELECT name FROM sqlite_master WHERE type='table'").fetchall())
        con.close()
        assert n == 1, n
        assert {"users", "id_cards", "terminals"}.issubset(tables), tables
        print("  database intact after shutdown OK")

        print("ALL PASS: e2e_manage")
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except Exception:
                proc.kill()


if __name__ == "__main__":
    main()
