# a11 设备采集 · Win7 兼容版
# 用法：与 collect_win7.bat 放同一目录，双击 bat 即可。
# 依赖：PowerShell 5.1（Win7 SP1 可免费升级；Get-CimInstance 需要 PS 3.0+）。
# 说明：只把 Win7 不支持的 Get-NetAdapter / Get-PhysicalDisk 换成等价 CIM 类；
#       输出字段顺序与 Rust 端 a11-terminal::collect() 完全一致，
#       额外多一行 terminal_kind（中文设备形态）方便人工核对。
# 编码：UTF-8 无 BOM 写出，可直接被现有 parse_kv 流程读取。

[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = 'SilentlyContinue'

# ---- 基础字段：以下 CIM 类 Win7 全都有 ----
$g  = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Cryptography' -Name MachineGuid).MachineGuid
$p  = Get-CimInstance Win32_ComputerSystemProduct
$b  = Get-CimInstance Win32_BIOS
$c  = Get-CimInstance Win32_Processor | Select-Object -First 1
$cs = Get-CimInstance Win32_ComputerSystem

# ---- MAC：Win7 没有 Get-NetAdapter，改用 Win32_NetworkAdapter ----
# 无线项加“无线”前缀上报，入库时剥离并写 net_type=1；蓝牙不采。
$macItems = @(Get-CimInstance Win32_NetworkAdapter |
  Where-Object { $_.NetEnabled -eq $true -and $_.MACAddress } |
  ForEach-Object {
    $prefix = if ($_.Name -match 'Wireless|Wi-Fi|无线' -or $_.InterfaceType -eq 9) { '无线' } else { '' }
    "$prefix$($_.MACAddress.Trim())"
  })
$macs = ($macItems -join ',')

# ---- 磁盘：Win7 没有 Get-PhysicalDisk，改用 Win32_DiskDrive ----
# capacity 按盘输出并与 disks 按位置对齐；型号含 SSD/Solid State 判固态，其余默认机械。
$dd = @(Get-CimInstance Win32_DiskDrive | Sort-Object DeviceID)
$diskLines = @($dd | ForEach-Object {
  $serial = if ($_.SerialNumber) { $_.SerialNumber.Trim() } else { '' }
  $cap = if ($_.Size) { '{0}GB' -f [math]::Round($_.Size / 1GB) } else { '' }
  if ($_.Model -match 'SSD|Solid State') { $cap = "$cap SSD" }
  [pscustomobject]@{ Serial = $serial; Cap = $cap }
})
$disks = (($diskLines | ForEach-Object { $_.Serial } | Where-Object { $_ }) -join ',')
$cap = (($diskLines | Where-Object { $_.Serial } | ForEach-Object { $_.Cap }) -join ' + ')

$gpu  = (Get-CimInstance Win32_VideoController | Select-Object -First 1).Name
$os   = Get-CimInstance Win32_OperatingSystem
$mons = (Get-CimInstance Win32_DesktopMonitor | ForEach-Object { $_.Name }) -join ','
$chassis = @((Get-CimInstance Win32_SystemEnclosure | Select-Object -First 1).ChassisTypes)[0]

$mem = if ($cs.TotalPhysicalMemory) { '{0}GB' -f [math]::Round($cs.TotalPhysicalMemory / 1GB) } else { '' }

# ---- 设备形态：与 Rust kind_from_chassis 一致，只输出笔记本/台式机 ----
$kind = ''
if    (@(8,9,10,14,30,31,32) -contains $chassis)      { $kind = '笔记本' }
elseif (@(3,4,5,6,7,13,15,16,24) -contains $chassis)  { $kind = '台式机' }

# ---- 输出：字段顺序与 Rust collect() 一致，UTF-8 无 BOM ----
$lines = @(
  "machine_guid=$g"
  "system_uuid=$($p.UUID)"
  "terminal_sn=$($b.SerialNumber)"
  "cpu=$($c.ProcessorId)"
  "cpu_model=$($c.Name)"
  "macs=$macs"
  "disks=$disks"
  "brand=$($cs.Manufacturer) $($cs.Model)"
  "chassis=$chassis"
  "memory=$mem"
  "gpu=$gpu"
  "capacity=$cap"
  "os=$($os.Caption) $($os.Version)"
  "install=$($os.InstallDate)"
  "monitors=$mons"
  "terminal_kind=$kind"
)
$kv = ($lines -join "`r`n") + "`r`n"
$out = Join-Path $PSScriptRoot ("collect_{0}_{1}.txt" -f $env:COMPUTERNAME, (Get-Date -Format yyyyMMdd_HHmmss))
[System.IO.File]::WriteAllText($out, $kv, (New-Object System.Text.UTF8Encoding($false)))

Write-Host "采集完成，结果文件：$out"
Write-Host "------------------------------"
$lines | ForEach-Object { Write-Host $_ }