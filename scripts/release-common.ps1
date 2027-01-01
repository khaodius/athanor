# Shared by setup-release.ps1 and release.ps1.

$Repo = 'khaodius/athanor'
$Root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$PublicKey = Join-Path $Root 'packaging\update-key.pub'
$PrivateKey = Join-Path $env:APPDATA 'athanor-release\update-key.bin'

# Runs a program and stops when it fails; Windows PowerShell goes on by itself.
function Run {
    $program, $rest = $args
    & $program @rest
    if ($LASTEXITCODE -ne 0) { throw "$program $($rest -join ' ') failed with $LASTEXITCODE" }
}

# Whether a command succeeds, with its output dropped. Windows PowerShell turns redirected error
# output into errors, so they must not stop the script here.
function Test-Native([scriptblock]$command) {
    $ErrorActionPreference = 'Continue'
    & $command *> $null
    $LASTEXITCODE -eq 0
}

function Sign { Run cargo run --quiet -p athanor-updater --bin athanor-sign '--' @args }

# UTF-8 without the byte order mark Windows PowerShell adds.
function Write-Text($path, $text) {
    [IO.File]::WriteAllText($path, $text, (New-Object Text.UTF8Encoding $false))
}

function Find-Iscc {
    $found = Get-Command iscc -ErrorAction SilentlyContinue
    if ($found) { return $found.Source }
    foreach ($base in (Join-Path $env:LOCALAPPDATA 'Programs'), ${env:ProgramFiles(x86)}, $env:ProgramFiles) {
        if (-not $base) { continue }
        $exe = Get-ChildItem (Join-Path $base 'Inno Setup *\ISCC.exe') -ErrorAction SilentlyContinue |
            Sort-Object FullName | Select-Object -Last 1
        if ($exe) { return $exe.FullName }
    }
}
