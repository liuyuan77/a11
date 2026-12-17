# -*- coding: utf-8 -*-
"""服务器 md 文档端到端测试：登录 → 写 → 列表 → 读 → 即时渲染 → 删除 → XSS 清洗。

用法：
  A11_E2E_BASE=http://127.0.0.1:42090 python tests/e2e_md.py
需服务器已启动（建议用临时库，脚本只写 server_md/ 下的测试文件并清理）。
"""
import http.cookiejar
import json
import os
import secrets
import urllib.request

BASE = os.environ.get("A11_E2E_BASE", "http://127.0.0.1:42024")
SUF = secrets.token_hex(4)
DOC = f"e2e_{SUF}.md"


class Client:
    def __init__(self):
        self.jar = http.cookiejar.CookieJar()
        self.opener = urllib.request.build_opener(
            urllib.request.HTTPCookieProcessor(self.jar))

    def call(self, cmd, **kw):
        body = json.dumps(dict(cmd=cmd, **kw), ensure_ascii=False).encode("utf-8")
        req = urllib.request.Request(
            BASE + "/api/cmd", data=body,
            headers={"Content-Type": "application/json"})
        with self.opener.open(req, timeout=30) as r:
            data = json.loads(r.read().decode("utf-8"))
        assert data.get("ok"), f"{cmd} 失败: {data.get('error')}"
        return data["responses"]

    def call_err(self, cmd, **kw):
        body = json.dumps(dict(cmd=cmd, **kw), ensure_ascii=False).encode("utf-8")
        req = urllib.request.Request(
            BASE + "/api/cmd", data=body,
            headers={"Content-Type": "application/json"})
        with self.opener.open(req, timeout=30) as r:
            data = json.loads(r.read().decode("utf-8"))
        assert not data.get("ok"), f"{cmd} 应当失败"
        return data.get("error", "")


def evt(resps, name):
    for e in resps:
        if e.get("evt") == name:
            return e
    raise AssertionError(f"缺少事件 {name}: {resps}")


def main():
    c = Client()

    # 未登录：md 命令应被拒
    err = c.call_err("md_list")
    assert "登录" in err, err
    print("[ok] 未登录 md_list 被拒")

    # 用创世账号登录
    ready = c.call("login", id="11", password="admin123")
    assert any(e.get("evt") == "ready" for e in ready), ready
    print("[ok] 登录")

    # 删除可能残留的同名文件（幂等）
    try:
        c.call("md_delete", path=DOC)
    except AssertionError:
        pass

    content = "# 标题\n\n**粗体**\n\n<script>alert(1)</script>\n\n- [x] 完成"
    saved = c.call("md_write", path=DOC, content=content)
    ok = evt(saved, "ok")
    assert DOC in ok["message"], ok
    doc = evt(saved, "md_doc")
    assert doc["content"] == content, doc
    assert "<h1>标题</h1>" in doc["html"], doc
    assert "script" not in doc["html"], doc["html"]
    print("[ok] md_write + 服务端渲染清洗")

    listed = c.call("md_list")
    files = evt(listed, "md_files")["files"]
    assert any(f["name"] == DOC for f in files), files
    print("[ok] md_list")

    read = c.call("md_read", path=DOC)
    doc = evt(read, "md_doc")
    assert doc["content"] == content, doc
    assert "script" not in doc["html"], doc["html"]
    print("[ok] md_read")

    rendered = c.call("md_render", text="| a | b |\n|---|---|\n| 1 | 2 |")
    html = evt(rendered, "md_html")["html"]
    assert "<table>" in html, html
    print("[ok] md_render 即时预览（表格）")

    # 路径穿越被拒
    err = c.call_err("md_read", path="../evil.md")
    assert "非法" in err or "文件名" in err, err
    print("[ok] 路径穿越被拒")

    c.call("md_delete", path=DOC)
    listed = c.call("md_list")
    files = evt(listed, "md_files")["files"]
    assert not any(f["name"] == DOC for f in files), files
    print("[ok] md_delete")

    print("\nALL MD E2E PASSED")


if __name__ == "__main__":
    main()
