param(
    [ValidateSet("check", "build", "run", "test")]
    [string]$Action = "run"
)

$ErrorActionPreference = "Stop"
$cargoArgs = @($Action, "--locked", "-p", "ash-desktop")
if ($args.Count -gt 0) {
    $cargoArgs += @("--") + $args
}

Push-Location (Join-Path $PSScriptRoot "..")
try {
    & cargo @cargoArgs
    $desktopExitCode = $LASTEXITCODE
} finally {
    Pop-Location
}
exit $desktopExitCode
