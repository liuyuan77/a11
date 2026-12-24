"""隐藏窗口启动 a11 server（供计划任务 a11-server-relaunch 调用）。

目录真源：%LOCALAPPDATA%/a11（六库 + tls + server.exe 实际所在）；
若该目录缺 server.exe 或 a11_center.db，则回退到脚本所在目录。
用 CREATE_NO_WINDOW 避免控制台窗口，stdout/stderr 分别重定向到
server.log / server.err.log；42024 已在监听时直接跳过，避免双开。
"""

import os
import socket
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
RUNTIME = os.path.join(os.environ.get("LOCALAPPDATA", ""), "a11")
if os.path.isfile(os.path.join(RUNTIME, "server.exe")) and os.path.isfile(
    os.path.join(RUNTIME, "a11_center.db")
):
    BASE = RUNTIME
else:
    BASE = HERE

EXE = os.path.join(BASE, "server.exe")
LOG = os.path.join(BASE, "server.log")
ERR_LOG = os.path.join(BASE, "server.err.log")
CREATE_NO_WINDOW = 0x08000000


def port_open(host: str = "127.0.0.1", port: int = 42024) -> bool:
    with socket.socket() as s:
        s.settimeout(0.3)
        return s.connect_ex((host, port)) == 0


if port_open():
    print("already listening on 42024, skip", flush=True)
    sys.exit(0)

if not os.path.isfile(EXE):
    print(f"missing server.exe: {EXE}", flush=True)
    sys.exit(2)

env = os.environ.copy()
env["A11_TLS"] = "1"
env["A11_DB"] = os.path.join(BASE, "a11_center.db")
env["A11_AUDIT_LOG"] = os.path.join(BASE, "a11_audit.log")
env["A11_TLS_CERT"] = os.path.join(BASE, "tls", "a11_cert.pem")
env["A11_TLS_KEY"] = os.path.join(BASE, "tls", "a11_key.pem")

with open(LOG, "a", encoding="utf-8") as out, open(
    ERR_LOG, "a", encoding="utf-8"
) as err:
    subprocess.Popen(
        [EXE, "0.0.0.0:42024"],
        cwd=BASE,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=out,
        stderr=err,
        creationflags=CREATE_NO_WINDOW,
        close_fds=True,
    )
print(f"launched {BASE}", flush=True)
