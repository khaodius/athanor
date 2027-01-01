# Builds a release on this PC and publishes it: sets the version, builds, makes the setup program
# and the portable .zip, signs the update manifest, pushes the version to main and creates the
# GitHub release, which installed copies then update to. Run setup-release.ps1 once before.
#
#   powershell -ExecutionPolicy Bypass -File scripts\release.ps1 0.1.0
#   powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -BuildOnly     packages into dist, nothing published

param(
    [Parameter(Position = 0)][string]$Version,
    [switch]$BuildOnly
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'release-common.ps1')
Set-Location $Root

$manifestFile = Join-Path $Root 'Cargo.toml'
$changelogFile = Join-Path $Root 'CHANGELOG.md'
$versionLine = '(?m)^(version = ")([^"]+)(")'
$manifestText = [IO.File]::ReadAllText($manifestFile)
$current = [regex]::Match($manifestText, $versionLine).Groups[2].Value

$iscc = Find-Iscc
if (-not $iscc) { throw 'Inno Setup is missing. Run scripts\setup-release.ps1 first.' }

if ($BuildOnly) {
    if ($Version) { throw '-BuildOnly builds the version in Cargo.toml.' }
    $Version = $current
}
else {
    $Version = $Version -replace '^v', ''
    if ($Version -notmatch '^\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?$') { throw 'Give the version to publish, such as 0.1.0.' }
    if ((git branch --show-current) -ne 'main') { throw 'Switch to main first.' }
    if (git status --porcelain --untracked-files=no) { throw 'There are uncommitted changes. Commit or stash them first.' }
    Run git pull --quiet --ff-only origin main
    if (git rev-list 'origin/main..HEAD') { throw 'There are commits that are not pushed. Push them first.' }
    $manifestText = [IO.File]::ReadAllText($manifestFile)
    $public = (Get-Content $PublicKey -Raw) -replace '\s', ''
    if (-not $public) { throw 'There is no update key yet. Run scripts\setup-release.ps1 first.' }
    if (((Sign public-key) -replace '\s', '') -ne $public) { throw 'The key on this PC is not the one in packaging\update-key.pub.' }
    if (Test-Native { gh api "repos/$Repo/releases/tags/v$Version" --silent }) { throw "$Version is already released." }
}

$tag = "v$Version"
$name = "athanor-$Version-x64-windows"
$dist = Join-Path $Root 'dist'
$stage = Join-Path $dist $name
$edited = $false
$published = $false

try {
    if (-not $BuildOnly) {
        $changelog = [IO.File]::ReadAllText($changelogFile)
        $heading = '(?m)^## ' + [regex]::Escape($Version) + '(\s|$)'
        if ($changelog -notmatch $heading) {
            if ($changelog -notmatch '(?m)^## Unreleased[ \t]*\r?$') { throw "CHANGELOG.md has neither an Unreleased section nor one for $Version." }
            $changelog = [regex]::Replace($changelog, '(?m)^## Unreleased[ \t]*(\r?)$', "## $Version - $(Get-Date -Format 'yyyy-MM-dd')`$1")
        }
        $edited = $true
        Write-Text $changelogFile $changelog
        $manifestText = ([regex]$versionLine).Replace($manifestText, "`${1}$Version`${3}", 1)
        Write-Text $manifestFile $manifestText
        Run cargo update --quiet --workspace --offline
    }

    & (Join-Path $PSScriptRoot 'fetch-dlss.ps1')
    Run cargo build --release --locked -p athanor -p athanor-cli

    if (Test-Path $dist) { Remove-Item $dist -Recurse -Force }
    New-Item -ItemType Directory $stage | Out-Null
    $built = Join-Path $Root 'target\x86_64-pc-windows-msvc\release'
    foreach ($file in 'athanor.exe', 'ath.exe', 'nvngx_dlss.dll', 'nvngx_dlssd.dll', 'nvngx_dlssg.dll') {
        Copy-Item (Join-Path $built $file) $stage
    }
    Copy-Item crates\athanor-crypto\data\magic.dat $stage
    Copy-Item LICENSE (Join-Path $stage 'LICENSE.txt')
    Copy-Item vendor\dlss\LICENSE.txt (Join-Path $stage 'LICENSE-NVIDIA-DLSS.txt')
    Copy-Item assets\fonts\AdwaitaSans-OFL.txt, assets\fonts\Inter-OFL.txt, assets\fonts\GoMono-LICENSE.txt $stage

    Run $iscc /Qp "/DVersion=$Version" "/DSource=$stage" packaging\windows\athanor.iss
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $setup = Join-Path $dist "athanor-$Version-x64-setup.exe"
    $zip = Join-Path $dist "$name.zip"
    [IO.Compression.ZipFile]::CreateFromDirectory($stage, $zip, [IO.Compression.CompressionLevel]::Optimal, $true)
    $sums = foreach ($f in $setup, $zip) { "$((Get-FileHash $f -Algorithm SHA256).Hash.ToLower())  $(Split-Path $f -Leaf)`n" }
    Write-Text (Join-Path $dist 'SHA256SUMS.txt') ($sums -join '')

    if ($BuildOnly) {
        Write-Host "Packages are in $dist"
        return
    }

    $latest = Join-Path $dist 'latest.json'
    Sign manifest --version $Version --notes-url "https://github.com/$Repo/releases/tag/$tag" --base-url "https://github.com/$Repo/releases/download/$tag" --output $latest $setup $zip
    Sign sign $latest
    Sign verify $latest "$latest.sig" $PublicKey

    # The notes are this version's section of the changelog.
    $notes = [regex]::Match($changelog, '(?ms)' + $heading + '[^\n]*\n(.*?)(?=^## |\z)').Groups[2].Value.Trim()
    $notesFile = Join-Path $dist 'notes.md'
    Write-Text $notesFile "$notes`n"

    Write-Host ''
    Get-ChildItem $dist -File | ForEach-Object { '{0,9:N1} MB  {1}' -f ($_.Length / 1MB), $_.Name } | Write-Host
    if ((Read-Host "Publish Athanor $Version to ${Repo}? [y/N]") -notmatch '^y') { throw 'Nothing was published.' }

    if (git status --porcelain --untracked-files=no) {
        Run git add Cargo.toml Cargo.lock CHANGELOG.md
        Run git commit --quiet -m "Athanor $Version"
    }
    $edited = $false
    Run git push --quiet origin main
    Run gh release create $tag $setup $zip (Join-Path $dist 'SHA256SUMS.txt') $latest "$latest.sig" --repo $Repo --target (git rev-parse HEAD) --title "Athanor $Version" --notes-file $notesFile --latest
    $published = $true
}
finally {
    # A release that stopped before its commit leaves the files as they were.
    if ($edited) { git checkout --quiet -- Cargo.toml Cargo.lock CHANGELOG.md }
}
if ($published) { Write-Host "Published: https://github.com/$Repo/releases/tag/$tag" }
