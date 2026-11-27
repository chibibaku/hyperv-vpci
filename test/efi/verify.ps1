[CmdletBinding()]
param(
    [ValidateSet('template', 'vgpu-test')][string]$Profile = 'template',
    [string]$HostExe,
    [switch]$DebugBuild,
    [string]$VMName = 'VirtualPCI EFI Test',
    [string]$DiskPath
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

# Paths
$root = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$workDir = Join-Path $root 'target/test'
$id = [guid]::NewGuid().ToString('N')
$configuration = if ($DebugBuild) { 'debug' } else { 'release' }
$outputName = "$Profile.$configuration"
$disk = Join-Path $workDir "$outputName-$id.vhdx"
$report = Join-Path $root "test/$outputName.RESULT.TXT"
$stdout = Join-Path $root "test/$outputName.host.log"
$stderr = Join-Path $root "test/$outputName.host.err.log"

# Select the host and test disk
if (-not $HostExe) {
    if ($Profile -eq 'vgpu-test') {
        throw 'Pass -HostExe with the path to vgpu-host.exe.'
    }

    $hostPath = if ($DebugBuild) { 'target/debug/vpci.exe' } else { 'dist/vpci.exe' }
    $HostExe = Join-Path $root $hostPath

    if (-not (Test-Path -LiteralPath $HostExe -PathType Leaf)) {
        $build = if ($DebugBuild) { 'dist/build.ps1 -DebugBuild' } else { 'dist/build.ps1' }
        throw "$configuration host not found. Run $build first."
    }
}

$testHost = (Resolve-Path -LiteralPath $HostExe).Path
$testDiskAttached = $false
Push-Location -LiteralPath $root

try {
    if (-not $DiskPath) {
        $DiskPath = 'test/VirtualPCI-EFI.vhdx'
    }

    # Check that the VM is safe to use for this test
    if (-not (Get-VM -Name $VMName -ErrorAction SilentlyContinue) -or -not (Test-Path -LiteralPath $DiskPath)) {
        throw 'The test VM or VHDX is missing. Run test/efi/setup.ps1 first.'
    }

    $vm = Get-VM -Name $VMName
    $base = (Resolve-Path -LiteralPath $DiskPath).Path
    $drive = @(Get-VMHardDiskDrive -VM $vm)

    if ($vm.State -ne 'Off' -or $vm.Generation -ne 2 -or $drive.Count -ne 1 -or $drive[0].Path -ne $base) {
        throw 'Expected a stopped disposable Gen2 VirtualPCI EFI Test VM with the project VHDX.'
    }

    if ($vm.AutomaticCheckpointsEnabled -or @(Get-VMSnapshot -VM $vm).Count -ne 0) {
        throw 'The test VM must have automatic checkpoints disabled and no existing checkpoints.'
    }

    $firmware = Get-VMFirmware -VM $vm
    if ($firmware.SecureBoot -ne 'Off') {
        throw 'The EFI test VM must have Secure Boot disabled.'
    }

    # Read the expected PCI ID
    $description = & $testHost check $Profile

    if ($LASTEXITCODE -ne 0 -or $description -notmatch '([0-9a-f]{4}):([0-9a-f]{4})$') {
        throw "Cannot read the expected ID from profile $Profile."
    }

    $ids = @("vendor_id=$($Matches[1].PadLeft(16,'0'))", "device_id=$($Matches[2].PadLeft(16,'0'))")
    $efi = Build-TestEfi (Join-Path $workDir 'efi')

    # Install the EFI application on a copy of the boot disk.
    [IO.File]::Copy($base, $disk)
    $image = Mount-VHD -Path $disk -NoDriveLetter -Passthru

    try {
        Install-TestEfi $image $efi
    } finally {
        Dismount-VHD -Path $disk
    }

    # Clear the previous result and logs before booting this configuration.
    foreach ($file in $report, $stdout, $stderr) {
        [IO.File]::Delete($file)
    }

    # Boot the VM from the copied VHDX and attach the device host.
    Set-VMHardDiskDrive -VMHardDiskDrive $drive[0] -Path $disk
    $testDiskAttached = $true
    $hostProcess = $null

    try {
        Set-VMFirmware -VM $vm -FirstBootDevice (Get-VMHardDiskDrive -VM $vm)
        Start-VM -VM $vm
        $hostProcess = Start-Process -FilePath $testHost -WorkingDirectory $root -ArgumentList "attach `"$VMName`" $Profile --log" -RedirectStandardOutput $stdout -RedirectStandardError $stderr -WindowStyle Hidden -PassThru

        if (-not $hostProcess.WaitForExit(60000)) {
            throw 'The EFI run did not finish within 60 seconds.'
        }

        if ($hostProcess.ExitCode) {
            Get-Content -LiteralPath $stdout,$stderr | Out-Host
            throw "The device host exited with code $($hostProcess.ExitCode)."
        }

        $deadline = (Get-Date).AddSeconds(10)

        while ((Get-VM -Id $vm.Id).State -ne 'Off' -and (Get-Date) -lt $deadline) {
            Start-Sleep -Milliseconds 250
        }

        if ((Get-VM -Id $vm.Id).State -ne 'Off') {
            throw 'The test VM did not shut down.'
        }
    } finally {
        if ((Get-VM -Id $vm.Id).State -ne 'Off') {
            Stop-VM -VM $vm -TurnOff -Force
        }

        if ($hostProcess -and -not $hostProcess.HasExited) {
            if (-not $hostProcess.WaitForExit(5000)) {
                Stop-Process -InputObject $hostProcess -Force
                $hostProcess.WaitForExit()
            }
        }

        Set-VMHardDiskDrive -VMHardDiskDrive (Get-VMHardDiskDrive -VM $vm) -Path $base
        $testDiskAttached = $false
        Set-VMFirmware -VM $vm -BootOrder $firmware.BootOrder
    }

    # Read the guest result without modifying the VHDX.
    $image = Mount-VHD -Path $disk -NoDriveLetter -ReadOnly -Passthru

    try {
        $esp = Get-TestEspPath $image
        [IO.File]::Copy(($esp + 'RESULT.TXT'), $report, $true)
    } finally {
        Dismount-VHD -Path $disk
    }

    Get-Content -LiteralPath $report

    if ($Profile -eq 'vgpu-test') {
        $result = 'result=PASS_APPLE_PVG_FIFO'
    } else {
        $result = 'result=PASS_CONFIG_MMIO_MESSAGE'
    }

    $lines = Get-Content -LiteralPath $report

    foreach ($expected in ($ids + $result)) {
        if ($expected -notin $lines) {
            throw "Guest result is missing $expected."
        }
    }

    if ($Profile -eq 'template' -and -not (Select-String -LiteralPath $stdout -SimpleMatch 'Guest: "Hello from EFI!"' -Quiet)) {
        throw 'The host did not receive the EFI mailbox message.'
    }

    Write-Output "Guest result: $report"
    Write-Output "Host stdout:  $stdout"
    Write-Output "Host stderr:  $stderr"
} finally {
    try {
        if (-not $testDiskAttached -and (Test-Path -LiteralPath $disk)) {
            Remove-Item -LiteralPath $disk
        }
    } finally {
        Pop-Location
    }
}
