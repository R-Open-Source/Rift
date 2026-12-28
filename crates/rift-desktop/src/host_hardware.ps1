# Local Windows only. Do not open a console or ask for elevation.
$ErrorActionPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$processor = Get-CimInstance Win32_Processor -Property Name | Select-Object -First 1
'cpu ' + $processor.Name
Get-CimInstance Win32_VideoController -Property Name | Select-Object -First 16 | ForEach-Object { 'gpu ' + $_.Name }
$modules = @(Get-CimInstance Win32_PhysicalMemory -Property Capacity, PartNumber, SMBIOSMemoryType)
$capacity = ($modules | Measure-Object -Property Capacity -Sum).Sum
if (!$capacity) { $capacity = (Get-CimInstance Win32_ComputerSystem -Property TotalPhysicalMemory).TotalPhysicalMemory }
'ram ' + $capacity.ToString('0')
$types = @{20='DDR'; 21='DDR2'; 24='DDR3'; 26='DDR4'; 30='LPDDR4'; 34='DDR5'; 35='LPDDR5'}
'ram-type ' + $types[[int]$modules[0].SMBIOSMemoryType]
'ram-model ' + $modules[0].PartNumber
$drive = Get-Partition -DriveLetter ($env:SystemDrive[0]) | Get-Disk | Select-Object -First 1
'disk ' + $drive.FriendlyName
'bytes ' + $drive.Size
