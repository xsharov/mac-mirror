$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

Set-Location -LiteralPath (Join-Path $PSScriptRoot "..")
$env:RUSTUP_TOOLCHAIN = "stable-x86_64-pc-windows-msvc"

npm.cmd ci
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

npm.cmd run build -- --bundles nsis
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}
