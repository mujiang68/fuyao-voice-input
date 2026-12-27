param([ValidateSet("install", "uninstall")][string]$Action = "install")

# Manage the Startup-folder shortcut for Win+H voice input. ASCII-only file.

$startup = [Environment]::GetFolderPath("Startup")
$lnk = Join-Path $startup "VoiceInput.lnk"

if ($Action -eq "uninstall") {
    if (Test-Path -LiteralPath $lnk) {
        Remove-Item -LiteralPath $lnk -Force
        Write-Host "Autostart removed."
    } else {
        Write-Host "Autostart was not installed."
    }
    exit 0
}

$shell = New-Object -ComObject WScript.Shell
$s = $shell.CreateShortcut($lnk)

# Prefer the packaged exe next to this script (there is only one exe in this folder)
$exe = Get-ChildItem -LiteralPath $PSScriptRoot -Filter "*.exe" -ErrorAction SilentlyContinue | Select-Object -First 1
if ($exe) {
    $s.TargetPath = $exe.FullName
    $s.Arguments = ""
    $s.WorkingDirectory = $PSScriptRoot
    $s.WindowStyle = 7
    $s.Description = "Win+H Voice Input"
    $s.Save()
    Write-Host ("Autostart installed (exe): " + $lnk)
    exit 0
}

# Fallback: pythonw + main.py (source mode)
$pythonw = "C:\Users\borui\AppData\Local\Programs\Python\Python312\pythonw.exe"
if (-not (Test-Path -LiteralPath $pythonw)) {
    $cmd = Get-Command pythonw.exe -ErrorAction SilentlyContinue
    if ($cmd) { $pythonw = $cmd.Source }
}
if (-not (Test-Path -LiteralPath $pythonw)) {
    Write-Host "exe or pythonw.exe not found, cannot install autostart."
    exit 1
}

$s.TargetPath = $pythonw
$s.Arguments = '"' + (Join-Path $PSScriptRoot "main.py") + '"'
$s.WorkingDirectory = $PSScriptRoot
$s.WindowStyle = 7
$s.Description = "Win+H Voice Input"
$s.Save()
Write-Host ("Autostart installed (source): " + $lnk)