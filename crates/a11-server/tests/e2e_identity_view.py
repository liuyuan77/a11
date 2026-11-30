# -*- coding: utf-8 -*-
"""e2e：回环管理口「身份库阅读」页（只读检查实行情况）。

独立临时库 + 独立端口起 server.exe，覆盖：
  1. 业务口单人录入一个带身份证的用户，身份证落独立表 id_cards；
  2. 管理口未登录访问三个新接口均被拒；
  3. 总览：路径是实际 A11_DB、结构核对全通过、PANGU/兜底终端已注入、资源库表齐全；
  4. 单表阅读：users 不含 password 列、id 以字符串输出；id_cards 解压出 18 位身份证；
     白名单外的表名被拒；
  5. 审计日志接口能读到 mgmt_identity_read，日志文件本身也留痕。

用法：python crates/a11-server/tests/e2e_identity_view.py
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

PORT = 43300
MPORT = 43301
BASE = "http://127.0.0.1:%d" % PORT
MB = "http://127.0.0.1:%d" % MPORT
_BIN = os.path.join(os.path.dirname(__file__), "..", "..", "..", "target", "debug")
SERVER = os.path.join(_BIN, "server.exe")
PANGU = os.path.join(_BIN, "pangu.exe")
CARD = "110101199003076632"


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


def biz_cmd(opener, cmd_name, **args):
    body = dict(cmd=cmd_name)
    body.update(args)
    code, obj = req(opener, BASE + "/api/cmd", "POST", body, expect=200)
    assert obj.get("ok"), obj
    return obj


def wait_port(port, timeout=12):
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            s = socket.create_connection(("127.0.0.1", port), timeout=1)
            s.close()
            return
        except Exception:
            time.sleep(0.25)
    raise RuntimeError("port %d did not start" % port)


def main():
    tmp = tempfile.mkdtemp(prefix="a11_identity_view_")
    db = os.path.join(tmp, "a11.db")
    audit = os.path.join(tmp, "audit.log")
    subprocess.run([PANGU, "--init", db], check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)

    env = dict(os.environ)
    # 管理口必须显式指定独立端口：默认 42025 可能已被正式运行的服务占用。
    env.update({"A11_DB": db, "A11_AUDIT_LOG": audit, "A11_MANAGE_PORT": str(MPORT)})
    for k in ("A11_TLS", "A11_ADDR"):
        env.pop(k, None)
    proc = subprocess.Popen([SERVER, "127.0.0.1:%d" % PORT], env=env, cwd=tmp,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        wait_port(PORT)
        wait_port(MPORT)

        # 1. 业务口：PANGU 登录并单人录入一个带身份证的用户
        biz = new_opener()
        r = biz_cmd(biz, "login", id="0", password="admin123")
        assert any(x.get("evt") == "ready" for x in r["responses"]), r
        r = biz_cmd(biz, "create_user", name="张三", phone="13800000001",
                    email="zhangsan@edri.cn", id_card=CARD)
        created = [x for x in r["responses"] if x.get("evt") == "user_created"]
        assert len(created) == 1, r
        uid = created[0]["user"]["id"]
        assert isinstance(uid, str) and uid.isdigit(), uid
        print("  create_user OK: uid=%s" % uid)

        # 2. 未登录访问三个新接口均被拒
        anon = new_opener()
        for path in ("/api/identity/overview", "/api/identity/table?name=users",
                     "/api/identity/audit"):
            code, obj = req(anon, MB + path, expect=401)
            assert obj.get("ok") is False, obj
        print("  identity endpoints require mgmt auth OK")

        mgmt = new_opener()
        code, obj = req(mgmt, MB + "/api/login", "POST",
                        {"id": "0", "password": "admin123"}, expect=200)
        assert obj.get("ok"), obj

        # 3. 总览：路径/结构/创世种子/资源库表
        code, obj = req(mgmt, MB + "/api/identity/overview", expect=200)
        d = obj["data"]
        ident = d["identity"]
        assert os.path.normcase(ident["db"]) == os.path.normcase(db), ident
        assert os.path.normcase(ident["message_db"]) == os.path.normcase(
            os.path.join(tmp, "a11_message.db")), ident
        assert os.path.normcase(ident["resource_db"]) == os.path.normcase(
            os.path.join(tmp, "a11_resource.db")), ident
        assert ident["db_exists"] and ident["message_exists"] and ident["resource_exists"], ident
        assert os.path.normcase(ident["audit_log"]) == os.path.normcase(audit), ident
        assert ident["pangu_seed"] and ident["fallback_terminal"], ident
        assert set(d["message_tables"]) == {"groups", "relations", "messages", "offline_queue"}, d["message_tables"]
        # v3.7：app_log 归位身份库 main；资源库保留空文件供后续资源模型落表。
        assert "app_log" in d["main_tables"], d["main_tables"]
        assert set(d["resource_tables"]) <= {"sqlite_sequence"}, d["resource_tables"]
        assert all(s["ok"] for s in d["schema"]), d["schema"]
        users_schema = [s for s in d["schema"] if s["table"] == "users"][0]
        assert users_schema["actual"] == ["id", "password", "name", "phone", "email"], users_schema
        assert users_schema["rows"] == 2, users_schema  # PANGU + 新用户
        names = set(t["name"] for t in d["tables"])
        assert {"users", "id_cards", "terminals"}.issubset(names), names
        assert not {"groups", "relations"}.intersection(names), names
        print("  overview paths/schema/seed OK")

        # 4. 单表阅读
        code, obj = req(mgmt, MB + "/api/identity/table?name=users", expect=200)
        assert obj["headers"] == ["工号", "姓名", "手机", "邮箱"], obj
        assert all("password" not in h.lower() for h in obj["headers"]), obj
        row = [r for r in obj["rows"] if r[0] == uid]
        assert len(row) == 1 and row[0][1] == "张三", obj["rows"]
        assert all(isinstance(c, str) for c in row[0]), row  # id 走字符串，不丢精度
        print("  users table OK (no password column, id as string)")

        code, obj = req(mgmt, MB + "/api/identity/table?name=id_cards", expect=200)
        cards = [r for r in obj["rows"] if r[0] == uid]
        assert len(cards) == 1 and cards[0][2] == CARD, obj["rows"]
        print("  id_cards table OK (decoded %s)" % CARD)

        for name in ("departments", "department_members", "terminals"):
            code, obj = req(mgmt, MB + "/api/identity/table?name=" + name, expect=200)
            assert obj.get("ok"), obj
            if obj["rows"]:
                assert len(obj["headers"]) == len(obj["rows"][0]), obj
        # app_log：id 自带时间（低 48 位）+ 类型（高位 kind）；页面只显示一列“时间”（由 id 还原），
        # 不再单列裸 id。类型列由 id 高位 kind 解析；boot=启动诊断(0x0006) / audit=业务审计(0x0007)。
        code, obj = req(mgmt, MB + "/api/identity/table?name=app_log", expect=200)
        assert obj.get("ok"), obj
        assert "时间" in obj["headers"], obj["headers"]
        assert "id" not in obj["headers"], "id 与时间应合并为一列时间，不再单列裸 id"
        ti = obj["headers"].index("类型")
        si = obj["headers"].index("来源")
        tmi = obj["headers"].index("时间")
        ei = obj["headers"].index("事件")
        assert any(row[ei] == "pangu_db_create" and row[si] == "pangu"
                   for row in obj["rows"]), "盘古建库审计应写入 app_log"
        for row in obj["rows"]:
            if row[si] == "pangu":
                assert row[ti] == "业务审计", row  # 建库审计 kind=LogAudit
                continue
            expected = "启动诊断" if row[si] == "boot" else "业务审计"
            assert row[ti] in (expected, "通用(旧)"), row
            # 时间列由 id 还原，形如 YYYY-MM-DD HH:MM:SS
            assert len(row[tmi]) == 19 and row[tmi][4] == "-", row
        print("  app_log id=time+type OK (pangu建库审计 + boot/audit 类型)")

        code, obj = req(mgmt, MB + "/api/identity/table?name=sqlite_master", expect=400)
        assert obj.get("ok") is False, obj
        print("  whitelist + all readable tables OK")

        # 5. 审计留痕
        code, obj = req(mgmt, MB + "/api/identity/audit?lines=50", expect=200)
        assert obj["total"] > 0 and obj["lines"], obj
        assert any("mgmt_identity_read" in line for line in obj["lines"]), obj["lines"]
        with open(audit, encoding="utf-8") as f:
            text = f.read()
        assert "mgmt_identity_read" in text, text
        assert text.count("mgmt_identity_read") >= 4, text  # overview + 多张表 + audit
        print("  audit trail of identity reads OK")

        # 6. 优雅关停
        code, obj = req(mgmt, MB + "/api/shutdown", "POST", expect=200)
        assert obj.get("ok"), obj
        rc = proc.wait(timeout=15)
        assert rc == 0, rc
        print("  graceful shutdown OK")
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except Exception:
                proc.kill()

    import sqlite3
    con = sqlite3.connect(db)
    cols = [r[1] for r in con.execute("PRAGMA table_info(users)").fetchall()]
    con.close()
    assert "id_card_i64" not in cols and "password_hash" not in cols, cols
    print("  identity DB intact after shutdown OK")

    print("ALL PASS: e2e_identity_view")


if __name__ == "__main__":
    main()
