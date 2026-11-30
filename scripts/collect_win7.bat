@echo off
chcp 936
title a11 设备采集工具 (Win7 兼容版)
echo ==================================================
echo   a11 设备采集工具 - Win7 兼容版
echo   把本文件和 collect_win7.ps1 放在同一目录
echo   需要 PowerShell 5.1 (Win7 SP1 可免费升级)
echo ==================================================
echo.
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0collect_win7.ps1"
echo.
echo --------------------------------------------------
echo   结果 txt 已生成在本脚本所在目录，取走导入台账即可
echo --------------------------------------------------
echo.
pause