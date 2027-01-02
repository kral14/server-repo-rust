param([string]$PublishImageId)

$ErrorActionPreference = 'Stop'
function Invoke-ReleaseDocker {
    & docker @args
    if ($LASTEXITCODE -ne 0) { throw "Docker command failed: $($args[0])" }
}

$context = Join-Path (Split-Path -Parent $PSScriptRoot) 'MasterDeploy-rust'
$manifest = Get-Content -Raw -LiteralPath (Join-Path $context 'Cargo.toml')
$package = [regex]::Match($manifest, '(?ms)^\[package\]\s*(.*?)(?=^\[|\z)').Groups[1].Value
$version = [regex]::Match($package, '(?m)^version\s*=\s*"([0-9]+\.[0-9]+\.[0-9]+(?:[-.][a-zA-Z0-9.-]+)?)"').Groups[1].Value
if (!$version) { throw 'Could not read package version from Cargo.toml.' }

$registry = 'ghcr.io/kral14/server-repo-rust'
$versionTag = "${registry}:v$version"
$latestTag = "${registry}:latest"
if ($PublishImageId) {
    $localId = Invoke-ReleaseDocker image inspect --format '{{.Id}}' $versionTag
    if ($localId -cne $PublishImageId) { throw "Local image ID does not match the reviewed build." }
    Invoke-ReleaseDocker push $versionTag
    Invoke-ReleaseDocker tag $versionTag $latestTag
    Invoke-ReleaseDocker push $latestTag
} else {
    Invoke-ReleaseDocker build --platform linux/amd64 --tag $versionTag $context
    & python (Join-Path $PSScriptRoot 'release_checks.py') --image $versionTag
    if ($LASTEXITCODE -ne 0) { throw 'Release checks failed. See the local report above.' }
    Invoke-ReleaseDocker image inspect --format '{{.Id}}' $versionTag
}
Write-Host "Release image: $versionTag"
