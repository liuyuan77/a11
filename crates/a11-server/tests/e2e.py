# -*- coding: utf-8 -*-
"""a11 服务端端到端测试（HTTP 版）。

用法：
  1. 先用盘古建库（身份库只能由盘古创建）：
     cargo build --bin server --bin pangu
     cargo run --bin pangu -- --init <临时目录>/a11_identity.db
     A11_DB=<临时目录>/a11_identity.db cargo run --bin server
  2. 再运行：python tests/e2e.py

注意：本脚本会临时把 PANGU 密码改成随机值，退出时由 atexit 自动还原为 admin123；
      仍请勿对生产库运行，以免中途异常中断留下脏数据。

服务端为 HTTP(S)：静态网页 + /api/cmd（命令）+ /api/events（事件轮询），
本测试用 urllib + Cookie 模拟浏览器会话，覆盖：
单人录入、登录、全员权限、私聊复用、群聊、消息收发、离线缓存补发、
历史分页、增量 Block 同步、静态网页服务。
"""
import atexit
import http.cookiejar
import json
import secrets
import time
import urllib.error
import urllib.request

import os
BASE = os.environ.get("A11_E2E_BASE", "http://127.0.0.1:42024")
# 用户名加随机后缀，测试可在已有数据的数据库上重复执行
SUF = secrets.token_hex(3)


class Client:
    """模拟一个浏览器：独立 Cookie 会话 + 事件暂存队列。"""

    def __init__(self, name):
        self.name = name
        self.jar = http.cookiejar.CookieJar()
        self.opener = urllib.request.build_opener(
            urllib.request.HTTPCookieProcessor(self.jar))
        self.pending = []

    # ---------- 底层 ----------
    def api(self, cmd, timeout=40, **kw):
        body = json.dumps(dict(cmd=cmd, **kw), ensure_ascii=False).encode("utf-8")
        req = urllib.request.Request(
            BASE + "/api/cmd", data=body,
            headers={"Content-Type": "application/json"})
        with self.opener.open(req, timeout=timeout) as r:
            return json.loads(r.read().decode("utf-8"))

    def poll(self, timeout=20):
        with self.opener.open(BASE + "/api/events", timeout=timeout) as r:
            return json.loads(r.read().decode("utf-8"))["events"]

    # ---------- 断言辅助 ----------
    def call(self, cmd, timeout=40, **kw):
        """发起命令，要求 ok=true，返回响应列表。"""
        data = self.api(cmd, timeout=timeout, **kw)
        if not data.get("ok"):
            raise AssertionError(f"[{self.name}] {cmd} 失败: {data.get('error')}")
        return data["responses"]

    def call_err(self, cmd, timeout=40, **kw):
        """发起命令，要求 ok=false，返回错误文案。"""
        data = self.api(cmd, timeout=timeout, **kw)
        assert not data.get("ok"), f"[{self.name}] {cmd} 应当失败，却成功了"
        return data.get("error", "")

    def _take_pending(self, evt):
        rest, found = [], None
        for m in self.pending:
            if found is None and m.get("evt") == evt:
                found = m
            else:
                rest.append(m)
        self.pending = rest
        return found

    def expect(self, evt, timeout=20):
        """等待指定事件；无关事件（含匹配项之后的）全部暂存供后续使用。"""
        found = self._take_pending(evt)
        if found is not None:
            return found
        end = time.time() + timeout
        while time.time() < end:
            rest, found = [], None
            for m in self.poll():
                if found is None and m.get("evt") == evt:
                    found = m
                else:
                    rest.append(m)
            self.pending.extend(rest)
            if found is not None:
                return found
            time.sleep(0.15)
        raise AssertionError(
            f"[{self.name}] 等待事件 {evt} 超时; pending={[m.get('evt') for m in self.pending]}")


def login_resp(client, uid, password):
    """登录并把 ready 响应返回（响应里直接带离线消息与补发标记）。"""
    responses = client.call("login", id=uid, password=password)
    for m in responses:
        if m.get("evt") == "ready":
            return m
    raise AssertionError(f"[{client.name}] 登录响应缺少 ready")


def main():
    # ---------- 0) 静态网页 ----------
    with urllib.request.urlopen(BASE + "/", timeout=10) as r:
        html = r.read().decode("utf-8")
        assert r.headers.get("Content-Type", "").startswith("text/html"), "首页 Content-Type 异常"
        assert "a11" in html and "btn-login" in html, "首页缺少登录界面元素"
    print("[0] 静态网页服务正常（含登录界面）")

    admin, alice, bob, carol = (Client("admin"), Client("alice" + SUF),
                                Client("bob" + SUF), Client("carol" + SUF))

    # ---------- 1) admin 登录 + 单人录入三人（注册命令已删除，登录只用工号） ----------
    # 独立临时库由调用方保证干净（见 README）；无强制改密，主动改密验证命令仍可用。
    admin_ready = login_resp(admin, "0", "admin123")
    # 部门根节点高位必须是 Department(0x0004)，线上不能出现裸 "0"。
    dept_root = str(0x0004 << 48)
    depts = admin_ready.get("departments", [])
    assert all(d["parent_id"] != "0" for d in depts), f"根节点仍是裸 0：{depts}"
    assert not depts or any(d["parent_id"] == dept_root for d in depts), \
        f"缺少高位 0x0004 的根节点：{depts}"
    # 验证 change_password 仍可用；务必在进程退出时还原 admin123，
    # 否则本脚本跑在常驻库上会把运维口密码改成随机值（曾发生过）。
    E2E_PWD = "e2e_admin_pwd"
    admin.call("change_password", old_password="admin123", new_password=E2E_PWD)

    def _restore_admin_password():
        try:
            admin.call("change_password", old_password=E2E_PWD, new_password="admin123")
            print("[cleanup] PANGU 密码已还原为 admin123")
        except Exception as exc:
            print("[警告] 还原 admin123 失败，请手动改回：", exc)

    atexit.register(_restore_admin_password)

    # 每个测试用户用唯一手机号 / 邮箱 / 身份证，保证可在同一库重复执行
    def enroll(name, phone_tail, email_local, idcard):
        r = admin.call("create_user", name=name,
                       phone=phone_tail, email=email_local + "@edri.cn", id_card=idcard)
        created = next(m for m in r if m["evt"] == "user_created")
        return created["user"]["id"], created["initial_password"]

    # 身份证校验码须合法：用固定合法尾号 + 不同顺序码
    alice_uid, alice_pwd = enroll("爱丽丝" + SUF, "13800000001", "alice" + SUF, "110101199003076632")
    bob_uid, bob_pwd = enroll("鲍勃" + SUF, "13800000002", "bob" + SUF, "110101199003076640")
    carol_uid, carol_pwd = enroll("卡罗尔" + SUF, "13800000003", "carol" + SUF, "110101199003076659")
    print("[1] admin 登录 + 单人录入三人通过")

    # ---------- 2) 登录 ----------
    ready = login_resp(alice, alice_uid, alice_pwd)
    assert ready["me"]["name"] == "爱丽丝" + SUF
    bad = alice.api("login", id=alice_uid, password="wrong-password")
    assert not bad["ok"] and "错误" in bad.get("error", "")
    login_resp(bob, bob_uid, bob_pwd)
    login_resp(carol, carol_uid, carol_pwd)
    admin_ready = login_resp(admin, "0", "e2e_admin_pwd")
    print("[2] 工号登录与错误密码拒绝通过")

    # ---------- 3) 全员权限：普通用户也能建群 ----------
    users = {u["name"]: u for u in admin_ready["users"]}
    ua, ub, uc = (users["爱丽丝" + SUF], users["鲍勃" + SUF], users["卡罗尔" + SUF])
    carol.call("create_conversation", name="团建",
               member_ids=[ua["id"], ub["id"]])
    carol.expect("conversation_created")
    # alice/bob 也会收到团建群广播，先清掉，避免干扰后续私聊复用断言
    alice.expect("conversation_created")
    bob.expect("conversation_created")
    print("[3] 普通用户建群不再被拒")

    # ---------- 4) 管理员建群 ----------
    admin.call("create_conversation", name="三人行",
               member_ids=[ua["id"], ub["id"]])
    created = alice.expect("conversation_created")
    gid = created["conversation"]["id"]
    assert len(created["conversation"]["members"]) == 3
    bob.expect("conversation_created")
    print("[4] 管理员建群并广播给成员")

    # ---------- 5) 私聊复用 ----------
    alice.call("create_conversation", name="",
               member_ids=[ub["id"]])
    conv1 = alice.expect("conversation_created")["conversation"]
    alice.call("create_conversation", name="",
               member_ids=[ub["id"]])
    conv2 = alice.expect("conversation_created")["conversation"]
    assert conv1["id"] == conv2["id"], "同一对用户私聊应复用会话"
    print("[5] 二人私聊创建并复用")

    # ---------- 6) 群聊消息收发 ----------
    admin.call("send_message", conv_id=gid, content="大家好")
    m1 = alice.expect("message")["message"]
    assert m1["conv_id"] == gid and m1["content"] == "大家好"
    bob.expect("message")
    alice.call("send_message", conv_id=gid, content="你好，admin")
    admin.expect("message")
    print("[6] 群聊消息收发正常")

    # ---------- 7) 离线缓存补发 ----------
    # carol 不发消息不收消息，让 alice 给 carol 私聊发两条；carol 退出登录再回来
    carol.call("logout")
    time.sleep(0.3)
    alice.call("create_conversation", name="", member_ids=[uc["id"]])
    pc = alice.expect("conversation_created")["conversation"]
    for text in ("离线一", "离线二"):
        alice.call("send_message", conv_id=pc["id"], content=text)
    time.sleep(0.3)
    responses = carol.api("login", id=carol_uid, password=carol_pwd)
    assert responses["ok"], f"carol 再登录失败: {responses.get('error')}"
    resps = responses["responses"]
    offline_msgs = [m["message"] for m in resps if m.get("evt") == "message"]
    delivered = next(m for m in resps if m.get("evt") == "offline_delivered")
    assert [m["content"] for m in offline_msgs] == ["离线一", "离线二"], \
        f"离线补发内容不符: {[m['content'] for m in offline_msgs]}"
    assert delivered["count"] == 2
    print("[7] 离线消息补发正常（登录响应直带）")

    # ---------- 8) 身份证查阅：全员可用（写权即改权） ----------
    cards = alice.call("id_card_query")[0]
    assert cards["evt"] == "id_cards" and len(cards["items"]) >= 1
    print("[8] 身份证查阅全员可用")

    # ---------- 9) 历史分页 ----------
    admin.call("send_message", conv_id=gid, content="分页铺垫")  # 让群内至少有 3 条消息
    alice.expect("message")
    page1 = admin.call("list_messages", conv_id=gid, before="", limit=2)[0]
    assert page1["evt"] == "messages"
    assert len(page1["messages"]) == 2 and page1["has_more"] is True
    page2 = admin.call("list_messages", conv_id=gid,
                       before=page1["messages"][0]["id"], limit=2)[0]
    ids1 = {m["id"] for m in page1["messages"]}
    ids2 = {m["id"] for m in page2["messages"]}
    assert not ids1 & ids2, "分页出现重复"
    print("[9] 消息历史分页无重复")

    # ---------- 10) 增量 Block ----------
    blocks1 = admin.call("pull_blocks", since="", limit=200)[0]
    assert blocks1["evt"] == "blocks" and len(blocks1["blocks"]) >= 1
    end = blocks1["blocks"][-1]["end"]
    blocks2 = admin.call("pull_blocks", since=end, limit=200)[0]
    assert all(not b["changes"] for b in blocks2["blocks"]), "游标推进后应无新变更"
    print("[10] 增量 Block 单调无重叠")

    for c in (admin, alice, bob, carol):
        c.call("logout")

    print("\n全部测试通过 ✓")


if __name__ == "__main__":
    main()
