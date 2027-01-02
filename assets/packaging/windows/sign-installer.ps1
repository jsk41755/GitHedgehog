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

$tsaServers = @(
    "http://timestamp.digicert.com",
    "http://timestamp.sectigo.com",
    "http://timestamp.globalsign.com/tsa/r6advanced1"
)

$baseArgs = @(
    "sign",
    "/f", $env:WIN_CERT_PFX_PATH
)
if ($null -ne $env:WIN_CERT_PWD -and $env:WIN_CERT_PWD -ne "") {
    $baseArgs += @("/p", $env:WIN_CERT_PWD)
}
$baseArgs += @(
    "/d", "GitHedgehog",
    "/du", "https://github.com/jsk41755/GitHedgehog",
    "/fd", "SHA256",
    "/td", "SHA256"
)

$signed = $false
foreach ($tsa in $tsaServers) {
    for ($attempt = 1; $attempt -le 2; $attempt++) {
        $signArgs = $baseArgs + @("/tr", $tsa, $TargetFile)
        & $env:WIN_SIGNTOOL_PATH @signArgs
        if ($LASTEXITCODE -eq 0) {
            $signed = $true
            break
        }
        Write-Warning "signtool failed with TSA $tsa (attempt $attempt, exit=$LASTEXITCODE); retrying..."
        Start-Sleep -Seconds 2
    }
    if ($signed) { break }
}
if (-not $signed) {
    throw "Authenticode signing failed for $TargetFile across all configured TSA servers."
}
