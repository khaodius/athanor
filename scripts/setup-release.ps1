# Gets this PC ready to publish releases: installs the GitHub CLI and Inno Setup when they are
# missing, signs in to GitHub, and makes the update key. Everything secret stays here: the GitHub
# sign-in in the GitHub CLI, the key encrypted for this Windows user in %APPDATA%\athanor-release.
# Safe to run again; it only does what is not done yet.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'release-common.ps1')
Set-Location $Root

function Install($name, $id) {
    Write-Host "Installing $name"
    Run winget install --id $id --exact --source winget --accept-package-agreements --accept-source-agreements
    $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
}

foreach ($tool in 'git', 'cargo') {
    if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) { throw "$tool is not installed." }
}
if (-not (Get-Command gh -ErrorAction SilentlyContinue)) { Install 'the GitHub CLI' 'GitHub.cli' }
if (-not (Find-Iscc)) { Install 'Inno Setup' 'JRSoftware.InnoSetup' }
if (-not (Find-Iscc)) { throw 'Inno Setup was installed, but ISCC.exe was not found.' }

if (-not (Test-Native { gh auth status --hostname github.com })) {
    Run gh auth login --hostname github.com --git-protocol https --web
}
if (-not (Test-Native { gh api "repos/$Repo" --silent })) {
    throw "The account signed in to the GitHub CLI cannot see $Repo. Run: gh auth login"
}

# The private half signs updates; installed copies trust only the public half compiled into them.
$public = (Get-Content $PublicKey -Raw -ErrorAction SilentlyContinue) -replace '\s', ''
if (Test-Path $PrivateKey) {
    $mine = (Sign public-key) -replace '\s', ''
    if (-not $public) { Write-Text $PublicKey "$mine`n" }
    elseif ($public -ne $mine) {
        throw "The key on this PC is not the one in packaging\update-key.pub. Restore the right one with: cargo run -p athanor-updater --bin athanor-sign -- import"
    }
}
elseif ($public) {
    throw "This PC does not have the update key. Restore it from your backup with: cargo run -p athanor-updater --bin athanor-sign -- import"
}
else { Sign keygen }

if (git status --porcelain -- packaging/update-key.pub) {
    if ((git branch --show-current) -ne 'main') { throw 'Switch to main first.' }
    Run git add packaging/update-key.pub
    Run git commit --quiet -m 'Update key: the public half' '--' packaging/update-key.pub
    Run git pull --quiet --rebase --autostash origin main
    Run git push --quiet origin main
    Write-Host 'The public key is on main.'
    Write-Host 'Back up the private key in a password manager. This prints it:'
    Write-Host '  cargo run -q -p athanor-updater --bin athanor-sign -- export'
}
Write-Host 'This PC is ready to publish. Next: scripts\release.ps1 <version>'
