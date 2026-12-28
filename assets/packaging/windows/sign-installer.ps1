# Signs a target executable with signtool.exe using credentials supplied strictly via
# environment variables so Inno Setup's SignTool command-line expansion ($f, $p, $q, $$)
# can never corrupt or expose the PFX password.
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$TargetFile
)

$ErrorActionPreference = "Stop"

if (-not $env:WIN_CERT_PFX_PATH -or -not (Test-Path -LiteralPath $env:WIN_CERT_PFX_PATH)) {
    throw "WIN_CERT_PFX_PATH is not set or does not exist."
}
if (-not $env:WIN_SIGNTOOL_PATH -or -not (Test-Path -LiteralPath $env:WIN_SIGNTOOL_PATH)) {
    throw "WIN_SIGNTOOL_PATH is not set or does not exist."
}
if (-not (Test-Path -LiteralPath $TargetFile)) {
    throw "Target file to sign does not exist: $TargetFile"
}

$signArgs = @(
    "sign",
    "/f", $env:WIN_CERT_PFX_PATH
)
if ($null -ne $env:WIN_CERT_PWD -and $env:WIN_CERT_PWD -ne "") {
    $signArgs += @("/p", $env:WIN_CERT_PWD)
}
$signArgs += @(
    "/fd", "SHA256",
    "/tr", "http://timestamp.digicert.com",
    "/td", "SHA256",
    $TargetFile
)

& $env:WIN_SIGNTOOL_PATH @signArgs
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}
