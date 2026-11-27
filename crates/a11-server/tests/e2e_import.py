# -*- coding: utf-8 -*-
"""PANGU 特殊公民流程端到端测试（独立服务端实例）。

用 A11_DB 指向临时数据库、监听 42025，验证：
  1. 无数据库时自动新建并注入 PANGU
  2. PANGU 登录且仅 1 个用户时，ready 携带 needs_import
  3. 上传花名册 xlsx → /api/import_excel 解析出用户清单
  4. 确认导入后用户入库、导入入口关闭、导入用户可登录
  5. 姓名 / 企业邮箱完整地址 / 手机号 / 身份证号四类标识均可登录并指向同一 id
  6. 一次性导入「宁少勿错」：11 行边界数据（/ 占位、大写录入错、重复邮箱 2 行、
     坏身份证、坏手机号、缺手机号、手机号重复 2 行、身份证重复 2 行）
     整行不导入并给出原因
  7. 服务端对篡改行二次复核：前端塞入手机号 10 位 / 身份证校验码错误的数据一律不写库
"""
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import e2e

ROOT = pathlib.Path(__file__).resolve().parent.parent
PORT = 42025
BASE = f"http://127.0.0.1:{PORT}"
PASSWORD = "admin123"


def server_exe():
    for rel in ("target/debug/server.exe", "target2/debug/server.exe"):
        p = ROOT / rel
        if p.exists():
            return p
    raise SystemExit("未找到 server.exe，请先 cargo build --bin server")


def wait_ready():
    for _ in range(80):
        try:
            with urllib.request.urlopen(BASE + "/", timeout=1) as r:
                if r.status == 200:
                    return
        except Exception:
            time.sleep(0.25)
    raise AssertionError("独立服务端启动超时")


def upload(client, data):
    req = urllib.request.Request(
        BASE + "/api/import_excel", data=data,
        headers={"Content-Type": "application/octet-stream"})
    with client.opener.open(req, timeout=30) as r:
        return json.loads(r.read().decode("utf-8"))


def main():
    e2e.BASE = BASE
    tmp = tempfile.mkdtemp(prefix="a11_import_")
    db = os.path.join(tmp, "import.db")
    env = dict(os.environ, A11_DB=db)
    proc = subprocess.Popen(
        [str(server_exe()), f"127.0.0.1:{PORT}"],
        cwd=str(ROOT), env=env,
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        wait_ready()
        assert os.path.exists(db), "服务端未新建数据库"
        print("[0] 无数据库时自动新建并注入 PANGU")

        pangu = e2e.Client("PANGU")
        ready = e2e.login_resp(pangu, "PANGU", PASSWORD)
        assert ready.get("needs_import") is True, "仅 PANGU 时应触发导入引导"
        assert len(ready["users"]) == 1
        print("[1] PANGU 登录触发用户导入界面（needs_import=true）")

        data = (ROOT / "tests/fixtures/roster.xlsx").read_bytes()
        preview = upload(pangu, data)
        assert preview.get("ok") and len(preview["users"]) == 5, preview
        # 9 行边界数据：/ 占位、大写录入错、重复邮箱 2 行、坏身份证、坏手机号、
        # 缺手机号、手机号重复、身份证重复 —— 全部整行不导入
        assert preview["skipped"] == 11, preview
        rejected = {r["name"]: r["reason"] for r in preview["skipped_rows"]}
        assert len(rejected) == 11, preview["skipped_rows"]
        assert "/ 占位" in rejected["边缘人员"], rejected
        assert "大写" in rejected["大写录入错"], rejected
        assert "重复" in rejected["重复甲"] and "重复" in rejected["重复乙"], rejected
        assert "身份证校验码" in rejected["坏身份证"], rejected
        assert "手机号" in rejected["坏手机号"], rejected
        assert "缺手机号" in rejected["缺手机号"], rejected
        assert "手机号" in rejected["重号甲"] and "重复" in rejected["重号乙"], rejected
        assert "身份证" in rejected["同证甲"] and "重复" in rejected["同证乙"], rejected
        assert preview["users"][0]["name"] == "张三"
        assert preview["users"][0]["dept"] == "设计部 / 设计一所 / 结构组"
        assert preview["users"][0]["username"] == "13800000001"
        assert preview["users"][0]["password"] == "076632"
        assert preview["users"][0]["email"] == "zhangsan@edri.cn", preview["users"][0]
        # 企业邮箱必须是完整地址；边界行（边缘人员/大写/重复）整行不出现在预览中
        assert all("@" in u["email"] for u in preview["users"]), preview["users"]
        names = [u["name"] for u in preview["users"]]
        assert not any(n in names for n in ("边缘人员", "大写录入错", "重复甲", "重复乙")), names
        assert "钱七" in names, names
        # 可导入清单里的行必须自洽：11 位手机号、身份证要么为空要么合法
        assert all(len(u["phone"]) == 11 and u["phone"].isdigit()
                   for u in preview["users"]), preview["users"]
        assert all(u["id_card"] == "" or u["id_card"][:17].isdigit()
                   for u in preview["users"]), preview["users"]
        assert all(isinstance(u["phone"], str) for u in preview["users"])
        print(f"[2] 花名册解析出 {len(preview['users'])} 人、跳过 {preview['skipped']} 行（企业邮箱完整地址 / 占位与录入错整行跳过）")

        # 非 PANGU 不能上传（此时仅 PANGU，换一个匿名会话）
        anon = e2e.Client("anon")
        denied = upload(anon, data)
        # 匿名会话连登录态都没有，守卫会先回「尚未登录」；同样是拒绝访问
        assert not denied.get("ok") and (
            "PANGU" in denied.get("error", "") or "登录" in denied.get("error", "")
        ), denied
        print("[3] 非 PANGU（未登录）上传被拒")

        # 服务端复核（防前端篡改）：手机号 10 位、身份证校验码错误都不得写库
        tampered = [
            dict(preview["users"][0], name="篡改手机号", phone="1380000000"),
            dict(preview["users"][0], name="篡改身份证", id_card="110101199003076631",
                 email="tamper@edri.cn", phone="13800000099"),
        ]
        # 全部不合规 → 服务端回错误；绝不能有用户被写库
        err = pangu.call_err("import_users", users=tampered)
        assert "没有可导入的用户" in err, err
        users_now = pangu.call("list_users")[-1]["users"]
        assert len(users_now) == 1, [u["name"] for u in users_now]
        print("[3b] 篡改行（手机号 10 位 / 身份证校验码错误）被服务端复核拦下，未写库")

        done = pangu.call("import_users", users=preview["users"])[-1]
        assert done["evt"] == "import_done" and done["created"] == 5, done
        assert done["skipped"] == 0 and done["skipped_rows"] == [], done
        print(f"[4] 确认导入完成：created={done['created']} skipped={done['skipped']}")

        closed = upload(pangu, data)
        assert not closed.get("ok") and "用户数" in closed.get("error", ""), closed
        print("[5] 用户数 ≥ 2 后导入入口自动关闭")

        u = preview["users"][0]
        guest = e2e.Client(u["username"])
        r = e2e.login_resp(guest, u["username"], u["password"])
        assert r["me"]["username"] == u["username"] and not r.get("needs_import")
        print(f"[6] 导入用户 {u['username']} 可正常登录")

        # 姓名 / 企业邮箱完整地址 / 手机号 / 身份证号四类标识都应映射到同一个 id。
        # 手机号走 phone TEXT 字符串列；身份证走压缩的 id_card_i64（仅登录标识，不用于 ID）。
        base_id = r["me"]["id"]
        assert r["me"]["email"] == u["email"], r["me"]
        assert "@" in r["me"]["email"], r["me"]
        for label, ident in [
            ("姓名", u["name"]),
            ("企业邮箱", u["email"]),
            ("手机号", u["phone"]),
            ("身份证号", u["id_card"]),
        ]:
            c = e2e.Client("by-" + label)
            rr = e2e.login_resp(c, ident, u["password"])
            assert rr["me"]["id"] == base_id, (label, ident, rr["me"])
            assert rr["me"]["username"] == u["username"], (label, rr["me"])
        print("[7] 姓名 / 企业邮箱 / 手机号 / 身份证号 四类标识均可登录且指向同一 id")

        # 企业邮箱登录大小写不敏感；旧「拼音前缀」不再是登录标识
        cc = e2e.Client("by-upper-email")
        rr = e2e.login_resp(cc, u["email"].upper(), u["password"])
        assert rr["me"]["id"] == base_id, rr["me"]
        print("[7b] 企业邮箱大小写不敏感登录通过")
        prefix_err = e2e.Client("by-prefix").call_err(
            "login", username=u["email"].split("@")[0], password=u["password"])
        assert "用户名或密码错误" in prefix_err, prefix_err
        print("[7c] 拼音前缀不再作为登录标识（已改为完整地址）")

        # 校验码非法的身份证、错误密码都不得登录
        bad = e2e.Client("bad-card")
        err = bad.call_err("login", username=u["id_card"][:-1] + "X",
                           password=u["password"])
        assert "用户名或密码错误" in err, err
        bad2 = e2e.Client("bad-pass")
        err2 = bad2.call_err("login", username=u["name"], password="wrong-pass")
        assert "用户名或密码错误" in err2, err2
        print("[8] 校验码错误的身份证 / 错误密码均被拒绝")

        p2 = e2e.Client("PANGU2")
        r2 = e2e.login_resp(p2, "PANGU", PASSWORD)
        assert not r2.get("needs_import"), "导入后不应再提示引导"
        print("[9] PANGU 再次登录回归正轨期（不再引导）")

        print("\nPANGU 导入流程全部通过 ✓")
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
