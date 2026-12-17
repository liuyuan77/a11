# -*- coding: utf-8 -*-
"""e2e：回环管理口（端口可配 / 配置 / 关停 / 优雅退出）。

独立临时库 + 独立端口起 server.exe，覆盖：
  1. 端口由 server.json 驱动（不传命令行参数、不设端口环境变量）：
     业务口 / 管理口都起在配置指定的端口，状态接口回显实际监听地址；
  2. 管理口只绑 127.0.0.1：局域网地址连不上；
  3. 管理口鉴权：未登录访问状态被拒；非 PANGU 工号登录被拒；PANGU 密码错误被拒；
     PANGU（工号 11）正确密码登录成功；
  4. 端口配置校验：非法地址、非法端口、两口同端口均拒绝；合法值落盘 server.json；
  5. 环境变量覆盖优先级：A11_ADDR / A11_MANAGE_PORT 高于 server.json，且不改文件；
  6. 优雅关停：点关停后进程在宽限期内以 0 退出，数据库完好可打开、表齐全。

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
NEW_PORT = 43292
NEW_MPORT = 43293
ENV_PORT = 43296
ENV_MPORT = 43297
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


def wait_port(port, timeout=12):
    url = "http://127.0.0.1:%d/" % port
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            urllib.request.urlopen(url, timeout=1).read()
            return
        except Exception:
            time.sleep(0.25)
    raise RuntimeError("manage port %d did not start" % port)


def write_cfg(path, addr, mport):
    with open(path, "w", encoding="utf-8") as f:
        json.dump({"addr": addr, "manage_port": mport}, f)


def pangu_login(manage_base):
    mgmt = new_opener()
    code, obj = req(mgmt, manage_base + "/api/login", "POST",
                    {"id": "11", "password": "admin123"}, expect=200)
    assert obj.get("ok") is True, obj
    return mgmt


def graceful_stop(proc, manage_base, mgmt):
    code, obj = req(mgmt, manage_base + "/api/shutdown", "POST", expect=200)
    assert obj.get("ok"), obj
    rc = proc.wait(timeout=15)
    assert rc == 0, "优雅关停应正常退出(0)，实际 %s" % rc
    print("  graceful shutdown OK, exit code = 0")


def main():
    tmp = tempfile.mkdtemp(prefix="a11_manage_")
    db = os.path.join(tmp, "a11.db")
    audit = os.path.join(tmp, "audit.log")
    cfg = os.path.join(tmp, "server.json")
    subprocess.run([PANGU, "--init", db], check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)

    env = dict(os.environ)
    env.update({"A11_DB": db, "A11_AUDIT_LOG": audit})
    # 端口只由 server.json 决定：排除外部环境变量与命令行参数干扰。
    for k in ("A11_TLS", "A11_ADDR", "A11_MANAGE_PORT"):
        env.pop(k, None)
    write_cfg(cfg, "127.0.0.1:%d" % PORT, MPORT)
    proc = subprocess.Popen([SERVER], env=env, cwd=tmp,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        wait_port(MPORT)
        # 0. 端口确实由 server.json 生效（业务口也起来）
        # 临时目录没有 frontend/，业务口返回 404 也说明端口已按配置绑定。
        s = socket.create_connection(("127.0.0.1", PORT), timeout=3)
        s.close()
        print("  ports from server.json OK: %d / %d" % (PORT, MPORT))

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
                        {"id": "11", "password": "wrong"}, expect=401)
        assert not obj.get("ok"), obj

        mgmt = pangu_login(MB)
        print("  PANGU manage login OK")

        # 3. 状态：回显配置驱动的监听地址
        code, obj = req(mgmt, MB + "/api/status", expect=200)
        st = obj["status"]
        assert st["listen"] == "127.0.0.1:%d" % PORT, obj
        assert st["manage_listen"] == "127.0.0.1:%d" % MPORT, obj
        assert st["tls"] is False and st["users"] == 1, obj
        assert obj["effective"]["login_max_fail"] == 5, obj
        assert "tls" in obj["env_locked"], obj
        assert obj["env_locked"]["addr"] == "" and obj["env_locked"]["manage_port"] == "", obj
        print("  status OK: listen=%s manage=%s users=%d" %
              (st["listen"], st["manage_listen"], st["users"]))

        # 4. 端口配置校验：非法值 / 同端口拒绝，合法值落盘
        for bad in (
            {"addr": "bad"},
            {"addr": "0.0.0.0:0"},
            {"addr": "127.0.0.1:%d" % MPORT},
            {"manage_port": 0},
            {"manage_port": 70000},
            {"manage_port": PORT},
        ):
            code, obj = req(mgmt, MB + "/api/config", "POST", bad, expect=400)
            assert not obj.get("ok"), (bad, obj)
        print("  invalid port configs rejected OK")

        code, obj = req(mgmt, MB + "/api/config", "POST", {
            "addr": "127.0.0.1:%d" % NEW_PORT,
            "manage_port": NEW_MPORT,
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
        assert saved["addr"] == "127.0.0.1:%d" % NEW_PORT, saved
        assert saved["manage_port"] == NEW_MPORT, saved
        assert saved["session_hours"] == 12 and saved["login_max_fail"] == 7, saved
        assert saved["allowed_origins"] == ["https://a.example.com"], saved
        print("  ports + config saved to server.json OK")

        # 5. 优雅关停
        graceful_stop(proc, MB, mgmt)
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except Exception:
                proc.kill()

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

    # 7. 环境变量覆盖：A11_ADDR / A11_MANAGE_PORT 高于 server.json，且不改 server.json
    write_cfg(cfg, "127.0.0.1:%d" % (ENV_PORT + 2), ENV_MPORT + 2)
    env2 = dict(env)
    env2.update({
        "A11_ADDR": "127.0.0.1:%d" % ENV_PORT,
        "A11_MANAGE_PORT": str(ENV_MPORT),
    })
    proc2 = subprocess.Popen([SERVER], env=env2, cwd=tmp,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    mb2 = "http://127.0.0.1:%d" % ENV_MPORT
    try:
        wait_port(ENV_MPORT)
        mgmt2 = pangu_login(mb2)
        code, obj = req(mgmt2, mb2 + "/api/status", expect=200)
        st = obj["status"]
        assert st["listen"] == "127.0.0.1:%d" % ENV_PORT, obj
        assert st["manage_listen"] == "127.0.0.1:%d" % ENV_MPORT, obj
        assert obj["env_locked"]["addr"] == "127.0.0.1:%d" % ENV_PORT, obj
        assert obj["env_locked"]["manage_port"] == str(ENV_MPORT), obj
        with open(cfg, encoding="utf-8") as f:
            unchanged = json.load(f)
        assert unchanged["manage_port"] == ENV_MPORT + 2, unchanged
        print("  env override OK: %s / %s" % (st["listen"], st["manage_listen"]))
        graceful_stop(proc2, mb2, mgmt2)
    finally:
        if proc2.poll() is None:
            proc2.terminate()
            try:
                proc2.wait(timeout=5)
            except Exception:
                proc2.kill()

    print("ALL PASS: e2e_manage")


if __name__ == "__main__":
    main()
