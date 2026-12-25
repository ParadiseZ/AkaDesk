param([ValidateSet('debug', 'release')][string]$Profile = 'release')
$ErrorActionPreference = 'Stop'
$desktopRoot = Split-Path $PSScriptRoot -Parent
$runtimeDir = Join-Path $desktopRoot 'src-tauri/resources/host'
Push-Location (Join-Path $desktopRoot 'host')
try {
    if ($Profile -eq 'release') { cargo build --locked --release -p host-runtime }
    else { cargo build --locked -p host-runtime }
    if ($LASTEXITCODE -ne 0) { throw 'Host runtime build failed' }
} finally { Pop-Location }
New-Item -ItemType Directory -Path $runtimeDir -Force | Out-Null
# Remove any legacy FFmpeg DLLs left behind from earlier builds.
Get-ChildItem -LiteralPath $runtimeDir -Filter '*.dll' -File -ErrorAction SilentlyContinue | Remove-Item -Force
Copy-Item -LiteralPath (Join-Path $desktopRoot "host/target/$Profile/host-runtime.exe") -Destination $runtimeDir -Force
Write-Output "Host runtime prepared in $runtimeDir (zero FFmpeg DLLs)"
