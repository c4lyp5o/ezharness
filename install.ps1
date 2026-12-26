# Install ezharness on Windows, or go back to the copy before. Run it through install.cmd.
# With -Dir, the programs go there, and your PATH is yours to change.
param([ValidateSet('install', 'rollback')][string]$Action = 'install', [string]$Dir)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$programs = 'ezharness', 'ezharness-matrix'
$place = if ($Dir) { [IO.Path]::GetFullPath($Dir) } else { Join-Path $env:LOCALAPPDATA 'Programs\ezharness' }
$previous = Join-Path $place 'previous'

function Fail($message) {
    Write-Host "ezharness install: $message" -ForegroundColor Red
    exit 1
}

# Copy into place, or say which program holds the old copy open.
function Put($from, $to) {
    try { Copy-Item -LiteralPath $from -Destination $to -Force }
    catch { Fail "can't replace $to. Close ezharness everywhere it runs, then try again." }
}

function Add-ToPath {
    if ($Dir) { return }
    $user = [Environment]::GetEnvironmentVariable('Path', 'User')
    $parts = @($user -split ';' | Where-Object { $_ })
    if ($parts -notcontains $place) {
        [Environment]::SetEnvironmentVariable('Path', (($parts + $place) -join ';'), 'User')
        Write-Host "Added $place to your PATH. Open a new terminal to use it."
    }
}

if ($Action -eq 'rollback') {
    if (-not (Test-Path (Join-Path $previous 'ezharness.exe'))) { Fail 'there is no previous copy to go back to.' }
    foreach ($p in $programs) {
        $old = Join-Path $previous "$p.exe"
        if (Test-Path $old) { Put $old (Join-Path $place "$p.exe") }
    }
    Remove-Item -Recurse -Force $previous
    Write-Host "Went back to $(& (Join-Path $place 'ezharness.exe') --version)."
    exit 0
}

Set-Location $PSScriptRoot
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { Fail 'ezharness needs Rust. Get it from https://rustup.rs, open a new terminal, and run install.cmd again.' }
if (-not (Get-Command git -ErrorAction SilentlyContinue)) { Fail 'ezharness needs Git for Windows. Get it from https://git-scm.com/download/win, open a new terminal, and run install.cmd again.' }
$rust = [regex]::Match((cargo --version), '(\d+)\.(\d+)')
if ([int]$rust.Groups[1].Value -lt 1 -or ([int]$rust.Groups[1].Value -eq 1 -and [int]$rust.Groups[2].Value -lt 96)) {
    Fail "ezharness needs Rust 1.96 or newer, and this is $($rust.Value). Run: rustup update"
}

Write-Host 'Building. The first build takes a few minutes.'
cargo build --locked --release --workspace --bins
if ($LASTEXITCODE -ne 0) { Fail 'the build failed: see above.' }

New-Item -ItemType Directory -Force $place | Out-Null
$built = Join-Path $PSScriptRoot 'target\release'
$same = $true
foreach ($p in $programs) {
    $new = Join-Path $built "$p.exe"
    $now = Join-Path $place "$p.exe"
    if (-not (Test-Path $new)) { Fail "the build made no $p.exe." }
    if (-not (Test-Path $now) -or (Get-FileHash $new).Hash -ne (Get-FileHash $now).Hash) { $same = $false }
}
if ($same) {
    Add-ToPath
    Write-Host "Already installed: $(& (Join-Path $place 'ezharness.exe') --version), in $place"
    exit 0
}
if (Test-Path (Join-Path $place 'ezharness.exe')) {
    New-Item -ItemType Directory -Force $previous | Out-Null
    foreach ($p in $programs) {
        $now = Join-Path $place "$p.exe"
        if (Test-Path $now) { Put $now (Join-Path $previous "$p.exe") }
    }
}
foreach ($p in $programs) { Put (Join-Path $built "$p.exe") (Join-Path $place "$p.exe") }
Add-ToPath
Write-Host "Installed $(& (Join-Path $place 'ezharness.exe') --version) in $place"
