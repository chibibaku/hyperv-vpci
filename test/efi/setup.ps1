[CmdletBinding()]
param(
    [string]$VMName = 'VirtualPCI EFI Test',
    [string]$DiskPath
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

# Paths
$root = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$testDir = Join-Path $root 'test'

if (-not $DiskPath) {
    $DiskPath = Join-Path $testDir 'VirtualPCI-EFI.vhdx'
}

$diskPath = [IO.Path]::GetFullPath($DiskPath)
$vmPath = Join-Path $testDir $vmName
$id = [guid]::NewGuid().ToString('N')
$diskDirectory = Split-Path -LiteralPath $diskPath
$staging = Join-Path $diskDirectory ".vpci-setup-$id.vhdx"
$partitionScript = Join-Path $diskDirectory ".vpci-setup-$id.txt"

# Preserve existing VMs and files
Import-Module Hyper-V

if (Get-VM -Name $vmName -ErrorAction SilentlyContinue) {
    throw "VM '$vmName' already exists. It will not be changed."
}

foreach ($path in $diskPath, $vmPath) {
    if (Test-Path -LiteralPath $path) {
        throw "Already exists: $path. It will not be changed."
    }
}

$efi = Build-TestEfi (Join-Path $root 'target/test/efi')

# Create the bootable EFI system partition without assigning a drive letter.
try {
    New-VHD -Path $staging -Dynamic -SizeBytes 256MB | Out-Null
    $image = Mount-VHD -Path $staging -NoDriveLetter -Passthru

    try {
        $disk = $image | Get-Disk
        $disk | Initialize-Disk -PartitionStyle GPT
        [IO.File]::WriteAllLines($partitionScript, @(
            "select disk $($disk.Number)"
            'create partition efi size=128'
            'format quick fs=fat32 unit=1024'
        ))
        & "$env:SystemRoot/System32/diskpart.exe" /s $partitionScript

        if ($LASTEXITCODE -ne 0) {
            throw "Cannot format the EFI system partition ($LASTEXITCODE)."
        }

        Install-TestEfi $image $efi
    } finally {
        Dismount-VHD -Path $staging
    }

    [IO.File]::Move($staging, $diskPath)
} finally {
    foreach ($temporaryPath in $partitionScript, $staging) {
        if ([IO.File]::Exists($temporaryPath)) {
            [IO.File]::Delete($temporaryPath)
        }
    }
}

# Create the test VM
$vm = New-VM -Name $vmName -Generation 2 -MemoryStartupBytes 512MB -NoVHD -Path $testDir
Set-VM -VM $vm -AutomaticCheckpointsEnabled $false -CheckpointType Disabled
Set-VMFirmware -VM $vm -EnableSecureBoot Off
Add-VMHardDiskDrive -VM $vm -Path $diskPath
$drive = Get-VMHardDiskDrive -VM $vm
Set-VMFirmware -VM $vm -FirstBootDevice $drive

Write-Output "Created $vmName and $diskPath. Run test/efi/verify.ps1 to build and run the test."
