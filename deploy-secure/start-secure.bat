@echo off
cd /d "%~dp0"
chcp 65001 >nul
title a11 server (secure) - 127.0.0.1:42024

rem 安全加固版启动：Caddy 终结 TLS，a11 只监听本机。
rem 重要：A11_PUBLIC_SCHEME=https 必须设置，否则 Cookie 不带 Secure、无 HSTS。
set A11_PUBLIC_SCHEME=https
set A11_SESSION_HOURS=24
set A11_LOGIN_MAX_FAIL=5
set A11_LOGIN_LOCK_MINUTES=15
set A11_AUDIT_LOG=a11_audit.log
rem 跨源白名单默认留空（只允许同源）；如需多实例再填：
rem set A11_ALLOWED_ORIGINS=https://a.example.com,https://b.example.com

echo ============================================
echo   a11 server (secure)
echo   backend: http://127.0.0.1:42024
echo   public:  via Caddy HTTPS
echo ============================================
echo.

rem 用源码编译出的新 exe（第一批安全加固已编入）；旧 01-deploy 里的 exe 不含加固。
set A11_EXE=%~dp0..\target\debug\server.exe
if not exist "%A11_EXE%" (
  echo 找不到 %A11_EXE%
  echo 请先在 02-source\a11 目录执行 cargo build --bin server
  pause >nul
  exit /b 1
)
"%A11_EXE%" 127.0.0.1:42024

echo.
echo Server stopped.
pause >nul
