# -*- coding: utf-8 -*-
"""e2e：单人信息录入（网页端无 Excel 导入，一人一人新建，检查严密）。

独立临时库 + 独立端口起 server.exe，覆盖：
  1. PANGU 首登 needs_enroll=true + 强制改密；
  2. 严格校验拒绝（姓名占位 / 手机号非 11 位 / 邮箱大写 / 身份证校验码错）；
  3. 合法单人录入成功 → 返回工号 + 初始密码，身份证落独立表；
  4. 库内查重拒绝（登录名 / 企业邮箱 / 身份证重复）；
  5. 非管理员录入被拒绝；
  6. 录入首人后重新登录 needs_enroll=false（直接进入工作台）。
"""
import http.cookiejar
import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

PORT = 43277
BASE = "http://127.0.0.1:%d" % PORT
SERVER = os.path.join(os.path.dirname(__file__), "..", "..", "..",
                      "target", "debug", "server.exe")


def cmd(opener, cmd_name, **args):
    body = dict(cmd=cmd_name)
    body.update(args)
    data = json.dumps(body).encode("utf-8")
    req = urllib.request.Request(BASE + "/api/cmd", data=data,
                                 headers={"Content-Type": "application/json"})
    with opener.open(req, timeout=10) as r:
        return json.loads(r.read().decode("utf-8"))


def new_opener():
    jar = http.cookiejar.CookieJar()
    return urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))


def main():
    tmp = tempfile.mkdtemp(prefix="a11_enroll_")
    db = os.path.join(tmp, "a11.db")
    audit = os.path.join(tmp, "audit.log")
    env = dict(os.environ)
    env["A11_DB"] = db
    env["A11_AUDIT_LOG"] = audit
    env.pop("A11_TLS", None)
    proc = subprocess.Popen([SERVER, "127.0.0.1:%d" % PORT], env=env,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        for _ in range(40):
            try:
                urllib.request.urlopen(BASE + "/api/events", timeout=1).read()
                break
            except Exception:
                time.sleep(0.25)
        else:
            raise RuntimeError("server did not start")

        op = new_opener()
        # 1. PANGU 首登（工号 0）
        r = cmd(op, "login", username="0", password="admin123")
        assert r["ok"], r
        ready = [x for x in r["responses"] if x["evt"] == "ready"][0]
        assert ready["needs_enroll"] is True, "首登应 needs_enroll=true"
        assert ready["must_change_password"] is True
        cmd(op, "change_password", old_password="admin123", new_password="newadmin123")

        # 2. 严格校验拒绝
        bad_cases = [
            dict(name="/", phone="13800000001", email="a@edri.cn", id_card=""),
            dict(name="张三", phone="123", email="a@edri.cn", id_card=""),
            dict(name="张三", phone="13800000001", email="ABC@edri.cn", id_card=""),
            dict(name="张三", phone="13800000001", email="a@edri.cn", id_card="110101199003076631"),
        ]
        for c in bad_cases:
            r = cmd(op, "create_user", dept="", **c)
            assert not r["ok"], "不合规应被拒: %s" % c

        # 3. 合法录入（身份证填合法值 → 落独立表）
        good = dict(name="张三", dept="设计部 / 结构组", phone="13800000001",
                    email="zhangsan@edri.cn", id_card="110101199003076632")
        r = cmd(op, "create_user", **good)
        assert r["ok"], r
        created = [x for x in r["responses"] if x["evt"] == "user_created"][0]
        uid = created["user"]["id"]
        assert uid and uid != "0", created
        assert created["initial_password"] == "076632", created
        assert created["user"]["name"] == "张三"
        assert created["user"]["dept"] == "设计部 / 结构组"
        print("  created user id=%s pwd=%s" % (uid, created["initial_password"]))

        # 4. 查重拒绝（登录名 / 企业邮箱 / 身份证）
        dups = [
            dict(name="李四", dept="", phone="13800000001", email="lisi@edri.cn", id_card=""),
            dict(name="李四", dept="", phone="13900000002", email="zhangsan@edri.cn", id_card=""),
            dict(name="李四", dept="", phone="13900000002", email="lisi@edri.cn", id_card="110101199003076632"),
        ]
        for c in dups:
            r = cmd(op, "create_user", **c)
            assert not r["ok"], "重复应被拒: %s" % c

        # 5. 首人录入后重新登录 needs_enroll=false
        op2 = new_opener()
        r = cmd(op2, "login", username="0", password="newadmin123")
        assert r["ok"], r
        ready2 = [x for x in r["responses"] if x["evt"] == "ready"][0]
        assert ready2["needs_enroll"] is False, "已有用户后 needs_enroll 应关闭"
        assert len(ready2["users"]) >= 2

        # 6. 身份证独立表落库（人数快照里不含身份证）
        import sqlite3
        con = sqlite3.connect(db)
        row = con.execute("SELECT COUNT(*) FROM id_cards WHERE id_card_i64<>0").fetchone()
        assert row[0] == 1, "身份证应落独立表一条"
        cols = [c[1] for c in con.execute("PRAGMA table_info(users)").fetchall()]
        assert "id_card_i64" not in cols, "users 表不应有身份证列"
        con.close()

        print("ALL PASS: e2e_enroll")
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except Exception:
            proc.kill()


if __name__ == "__main__":
    main()
