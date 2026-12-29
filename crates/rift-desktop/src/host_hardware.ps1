# Local Windows only. Do not open a console or ask for elevation.
$ErrorActionPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$processors = @(Get-CimInstance Win32_Processor -Property Name,NumberOfCores)
'cpu ' + $processors[0].Name
'cpu-cores ' + ($processors | Measure-Object -Property NumberOfCores -Sum).Sum
Get-CimInstance Win32_VideoController -Property Name | Select-Object -First 16 | ForEach-Object { 'gpu ' + $_.Name }
$modules = @(Get-CimInstance Win32_PhysicalMemory -Property Capacity, SMBIOSMemoryType)
$capacity = ($modules | Measure-Object -Property Capacity -Sum).Sum
if (!$capacity) { $capacity = (Get-CimInstance Win32_ComputerSystem -Property TotalPhysicalMemory).TotalPhysicalMemory }
'ram ' + $capacity.ToString('0')
$types = @{20='DDR'; 21='DDR2'; 24='DDR3'; 26='DDR4'; 30='LPDDR4'; 34='DDR5'; 35='LPDDR5'}
'ram-type ' + $types[[int]$modules[0].SMBIOSMemoryType]
# Do not count file-backed virtual disks or Storage Spaces volumes as drives.
$ssdBytes = $hddBytes = $unknownBytes = $logicalBytes = [long]0
$ssd = 0
$hdd = 0
$unknown = 0
$storage = 'root/Microsoft/Windows/Storage'
$disks = Get-CimInstance -Namespace $storage -ClassName MSFT_PhysicalDisk -Property Size,BusType,FriendlyName,MediaType
foreach ($drive in $disks) {
    if ($drive.Size -le 0 -or [int]$drive.BusType -in 14,15,16) { continue }
    if ($drive.FriendlyName -match 'RAID[ _-]*(0\+1|1\+0|10|50|60|[01456])(?!\d)') {
        'raid ' + $Matches[1]
        $logicalBytes += $drive.Size
    } elseif ([int]$drive.BusType -eq 8) {
        # A hardware controller may expose only a single logical unit.
        'raid controller'
        $logicalBytes += $drive.Size
    } elseif ([int]$drive.MediaType -eq 4) {
        $ssd++
        $ssdBytes += $drive.Size
    } elseif ([int]$drive.MediaType -eq 3) {
        $hdd++
        $hddBytes += $drive.Size
    } else {
        $unknown++
        $unknownBytes += $drive.Size
    }
}
"drives $ssd $hdd $unknown"
"drive-bytes $ssdBytes $hddBytes $unknownBytes $logicalBytes"

# Storage Spaces resiliency is reported as named by Windows.
foreach ($volume in (Get-VirtualDisk)) {
    switch ($volume.ResiliencySettingName) {
        'Mirror' { 'raid mirror' }
        'Parity' { if ($volume.PhysicalDiskRedundancy -ge 2) { 'raid dual-parity' } else { 'raid parity' } }
        'Simple' { if ($volume.NumberOfColumns -gt 1) { 'raid stripe' } }
    }
}
