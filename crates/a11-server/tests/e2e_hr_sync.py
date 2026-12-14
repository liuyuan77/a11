# -*- coding: utf-8 -*-
"""人事增量链端到端测试。

前置：服务端已启动、库由盘古建好（同 e2e.py）。
用法：python tests/e2e_hr_sync.py

覆盖：
  1) 登录 → 上传一个压缩后的增量包（同资源多条动作已由客户端压成一条）
  2) 拉取人事链 → 增量包内容原样返回（服务器不解读、不合并）
  3) 0 号全量包 → 旧链转历史、当前链以此为新起点
  4) 未登录不可上传 / 拉取
  5) 写权校验：空 device_id 被拒；普通用户 + 未登记设备被拒（PANGU 初始拥有人放行）
"""
import base64
import json
import secrets
import time

from e2e import Client, BASE, login_resp, SUF

STAFF_KIND = 0x000B
DEPT_KIND = 0x0004


def rid(kind, low):
    """构造领域资源 id 十进制串：kind 高 14 位 + 低位时间。"""
    return str((kind << 48) | low)


def change(op, resource, fields=None):
    """一条 WireChange：payload = 整行 JSON（含 __rid 行资源 id）的 base64。"""
    row = dict(fields or {})
    row["__rid"] = int(resource)
    payload = json.dumps(row, ensure_ascii=False).encode("utf-8")
    return {
        "op": op,
        "payload": base64.b64encode(payload).decode("ascii"),
    }


def block(start, end, changes):
    return {"id": start, "end": end, "changes": changes}


def main():
    admin = Client("hr-admin")
    login_resp(admin, "0", "admin123")
    print("[0] HR（PANGU）登录成功")

    # 两个不同资源；同资源两条动作在客户端已压缩为最终一条（这里直接给净结果）
    r1 = rid(STAFF_KIND, 1000)
    r2 = rid(DEPT_KIND, 2000)

    # ---------- 1) 上传增量包 ----------
    incr = block(
        "100000", "100001",
        [
            change(2, r1, {"user_id": int(r1), "position": "高级工程师"}),
            change(1, r2, {"id": int(r2), "name": "新部门"}),
        ],
    )
    resp = admin.call("push_hr_block", device_id="test-device-" + SUF, block=incr)[0]
    assert resp["evt"] == "hr_block_pushed", resp
    assert resp["count"] == 2 and resp["archived"] is False, resp
    print("[1] 增量包上传成功，服务器暂存 2 条变更、未合并")

    # ---------- 2) 拉取，验证原样 ----------
    pulled = admin.call("pull_hr_blocks", since="", limit=200)[0]
    assert pulled["evt"] == "hr_blocks", pulled
    assert len(pulled["blocks"]) >= 1, "链为空"
    got = pulled["blocks"][-1]
    assert got["id"] == "100000" and got["end"] == "100001", got
    ops = sorted(c["op"] for c in got["changes"])
    assert ops == [1, 2], f"变更项不符：{ops}"
    # payload 原样（服务器不解读、不改写）
    body = json.loads(base64.b64decode(got["changes"][0]["payload"]).decode("utf-8"))
    assert body["position"] == "高级工程师", body
    print("[2] 拉取到原样增量包，服务器未合并/未改写内容")

    # ---------- 3) 0 号全量包 → 旧链转历史 ----------
    full = block(
        "0", "200000",
        [change(2, r1, {"user_id": int(r1), "position": "院长"})],
    )
    resp2 = admin.call("push_hr_block", device_id="test-device-" + SUF, block=full)[0]
    assert resp2["archived"] is True and resp2["count"] == 1, resp2
    pulled2 = admin.call("pull_hr_blocks", since="", limit=200)[0]
    assert len(pulled2["blocks"]) == 1, f"全量上传后当前链应只剩 1 增量包：{pulled2}"
    assert pulled2["blocks"][0]["id"] == "0", "新链起点应是 0 号全量包"
    print("[3] 0 号全量包已把旧链转历史，当前链重置为新起点")

    # ---------- 4) 未登录不可写 / 不可读 ----------
    anon = Client("anon")
    err = anon.call_err("pull_hr_blocks", since="", limit=10)
    assert "登录" in err, err
    err2 = anon.call_err("push_hr_block", device_id="x", block=incr)
    assert "登录" in err2, err2
    print("[4] 未登录读写均被拒绝")

    # ---------- 5) 写权校验：空 device_id 拒绝；普通用户 + 未登记设备拒绝 ----------
    # PANGU（0 号，万物起源 / 移交前初始拥有人）放行——上面的 1/3 已覆盖。
    err_empty = admin.call_err("push_hr_block", device_id="   ", block=incr)
    assert "设备未认可" in err_empty, err_empty
    print("[5a] 空 device_id 被拒绝")

    # 建一个普通用户（登录用），其设备未登记 → 写权应拒绝。
    uid = None
    try:
        created = admin.call(
            "create_user",
            name="写权测试" + SUF,
            phone="13700000001",
            email="wrauth" + SUF + "@edri.cn",
            id_card="110101199003076632",
        )
        made = next((m for m in created if m["evt"] == "user_created"), None)
        if made:
            uid, pwd = made["user"]["id"], made["initial_password"]
    except AssertionError:
        uid = None  # 库内已有同号时跳过该子用例
    if uid:
        normal = Client("wr-auth")
        login_resp(normal, uid, pwd)
        err_normal = normal.call_err(
            "push_hr_block",
            device_id="unregistered-" + SUF,
            block=incr,
        )
        assert "设备未认可" in err_normal, err_normal
        normal.call("logout")
        print("[5b] 普通用户 + 未登记设备被拒绝")
    else:
        print("[5b] 跳过（测试库已有同号用户）")

    admin.call("logout")
    print("\n人事增量链端到端测试全部通过 ✓")


if __name__ == "__main__":
    main()
