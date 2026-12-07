# freepi-proxy-rs setup for Windows (mirrors install.sh on Linux/macOS)
#   .\freepi-proxy.ps1            check + build, print what you still need to do
#   .\freepi-proxy.ps1 -Run       also start the proxy in a new window
# Run with: powershell -ExecutionPolicy Bypass -File .\freepi-proxy.ps1

param(
    [switch]$Run,
    [int]$Port = 8088,
    [string]$CompatKey = ""
)

$ErrorActionPreference = "Continue"
$fail = $false
function Step($t) { Write-Host "`n== $t" }
function Ok($t)   { Write-Host "   OK  $t" -ForegroundColor Green }
function Bad($t)  { Write-Host "   !!  $t" -ForegroundColor Red; $script:fail = $true }

Step "1. Rust toolchain (cargo)"
if (Get-Command cargo -ErrorAction SilentlyContinue) {
    Ok "cargo $((cargo --version 2>$null) -replace '^cargo ','')"
} else {
    Bad "install rustup: winget install Rustlang.Rustup (then open a new terminal)"
}

Step "2. Node.js + free-pi CLI (sign-in source)"
if (Get-Command node -ErrorAction SilentlyContinue) {
    Ok "node $((node --version 2>$null))"
} else {
    Bad "install Node.js 20+: winget install OpenJS.NodeJS.LTS"
}
if (Get-Command free-pi-cli -ErrorAction SilentlyContinue) {
    Ok "free-pi-cli found: $((Get-Command free-pi-cli).Source)"
} elseif (Get-Command node -ErrorAction SilentlyContinue) {
    Write-Host "   installing: npm install -g free-pi-cli@latest"
    npm install -g free-pi-cli@latest
    if ($LASTEXITCODE -eq 0) { Ok "installed" } else { Bad "npm install -g free-pi-cli@latest failed" }
}

Step "3. Sign-in token (%USERPROFILE%\.free-pi\agent\credentials.json)"
$credPath = Join-Path $env:USERPROFILE ".free-pi\agent\credentials.json"
if (Test-Path $credPath) {
    Ok "token present at $credPath"
} else {
    Bad "run 'free-pi-cli' once and sign in on freepi.ai (GitHub recommended), then re-run this script"
}

Step "4. Build (cargo build --release)"
if (Get-Command cargo -ErrorAction SilentlyContinue) {
    Push-Location $PSScriptRoot
    cargo build --release
    Pop-Location
    if ($LASTEXITCODE -eq 0 -and (Test-Path (Join-Path $PSScriptRoot "target\release\freepi-proxy.exe"))) {
        Ok "target\release\freepi-proxy.exe"
    } else {
        Bad "build failed - see output above"
    }
}

Step "5. Proxy files"
if ((Test-Path (Join-Path $PSScriptRoot "src\main.rs")) -and (Test-Path (Join-Path $PSScriptRoot "Cargo.toml"))) {
    Ok "Cargo.toml, src\main.rs present"
} else {
    Bad "missing proxy files - copy the whole freepi-proxy-rs folder"
}

Write-Host ""
if ($fail) {
    Write-Host "Fix the '!!' items above, then re-run .\freepi-proxy.ps1" -ForegroundColor Yellow
    return
}

Write-Host "All checks passed. Start it with:" -ForegroundColor Green
Write-Host "  `$env:PORT='$Port'"
if ($CompatKey -ne "") { Write-Host "  `$env:OPENAI_COMPAT_KEY='$CompatKey'" }
Write-Host "  .\target\release\freepi-proxy.exe"
Write-Host ""
Write-Host "Then from any machine on the LAN:"
Write-Host "  `$env:OPENAI_BASE_URL='http://<this-pc-ip>:$Port/v1'"
if ($CompatKey -ne "") { Write-Host "  `$env:OPENAI_API_KEY='$CompatKey'" } else { Write-Host "  (no key required)" }
Write-Host ""
Write-Host "Note: the first LAN bind triggers a Windows Defender firewall prompt -"
Write-Host "      allow port $Port for PRIVATE networks only."

if ($Run) {
    Write-Host "`n== starting in a new window =="
    $env:PORT = "$Port"
    if ($CompatKey -ne "") { $env:OPENAI_COMPAT_KEY = $CompatKey }
    Start-Process -FilePath (Join-Path $PSScriptRoot "target\release\freepi-proxy.exe") -WorkingDirectory $PSScriptRoot
    Start-Sleep -Seconds 2
    Write-Host "started - check its window for the URL and catalog line"
}
