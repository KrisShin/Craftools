param(
    [string]$Filter = "",
    [switch]$Mirror
)
# Run the full workspace test suite.
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    # Optional per-command rsproxy mirror (nothing is written to cargo config files).
    $mirrorArgs = @()
    if ($Mirror) {
        $mirrorArgs = @(
            '--config', "source.crates-io.replace-with='rsproxy-sparse'",
            '--config', "source.rsproxy-sparse.registry='sparse+https://rsproxy.cn/index/'"
        )
    }
    if ($Filter -ne "") {
        & cargo @mirrorArgs test --workspace $Filter
    } else {
        & cargo @mirrorArgs test --workspace
    }
    if ($LASTEXITCODE -ne 0) { throw "tests failed ($LASTEXITCODE)" }
}
finally {
    Pop-Location
}
