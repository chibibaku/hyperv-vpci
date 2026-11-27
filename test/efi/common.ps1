# Resolve the ESP on the mounted test VHDX.
function Get-TestEspPath($Image) {
    $espType = '{c12a7328-f81f-11d2-ba4b-00a0c93ec93b}'
    $partition = @($Image | Get-Disk | Get-Partition | Where-Object GptType -eq $espType)

    if ($partition.Count -ne 1) {
        throw 'Expected one EFI system partition in the test VHDX.'
    }

    $volume = Get-Volume -Partition $partition[0]

    if ($volume.FileSystem -ne 'FAT32' -or -not $volume.Path) {
        throw 'Cannot access the FAT32 EFI system partition in the test VHDX.'
    }

    return $volume.Path.TrimEnd('\') + '\'
}

# Build the EFI application
function Build-TestEfi([string]$OutputDirectory) {
    $vswhere = "${env:ProgramFiles(x86)}/Microsoft Visual Studio/Installer/vswhere.exe"
    $vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath

    if (-not $vs) {
        throw 'Visual Studio C++ x64 tools are required.'
    }

    $tools = Get-ChildItem -LiteralPath "$vs/VC/Tools/MSVC" -Directory | Sort-Object Name -Descending | Select-Object -First 1
    $bin = Join-Path $tools.FullName 'bin/Hostx64/x64'
    $object = Join-Path $OutputDirectory 'main.obj'
    $efi = Join-Path $OutputDirectory 'BOOTX64.EFI'

    New-Item -ItemType Directory -Force -Path $OutputDirectory | Out-Null
    & "$bin/cl.exe" /nologo /c /std:c17 /W4 /WX /O1 /Oi /GS- /Zl "/Fo$object" "$PSScriptRoot/main.c" | Out-Host

    if ($LASTEXITCODE -ne 0) {
        throw "EFI compilation failed ($LASTEXITCODE)."
    }

    & "$bin/link.exe" /nologo /subsystem:efi_application /entry:efi_main /nodefaultlib /machine:x64 /incremental:no /opt:ref /opt:icf "/out:$efi" $object | Out-Host

    if ($LASTEXITCODE -ne 0) {
        throw "EFI link failed ($LASTEXITCODE)."
    }

    Remove-Item -LiteralPath $object
    return $efi
}

function Install-TestEfi($Image, [string]$EfiPath) {
    $esp = Get-TestEspPath $Image
    [IO.Directory]::CreateDirectory(($esp + 'EFI\BOOT')) | Out-Null
    [IO.File]::Copy($EfiPath, ($esp + 'EFI\BOOT\BOOTX64.EFI'), $true)
    [IO.File]::Delete(($esp + 'RESULT.TXT'))
}
