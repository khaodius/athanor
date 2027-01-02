# Compiles the ray tracing shaders into crates\athanor-render\src\rt\shaders\bin, which is what the
# build embeds. Run it after changing one: a test compares the hash it writes with the sources.
param(
    # dxc.exe; the newest Windows SDK's when not given.
    [string]$Dxc
)
$ErrorActionPreference = 'Stop'

if (-not $Dxc) {
    $Dxc = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\dxc.exe" |
        Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1 -ExpandProperty FullName
    if (-not $Dxc) { throw 'dxc.exe is not in a Windows SDK: pass -Dxc' }
}
$src = Join-Path $PSScriptRoot '..\crates\athanor-render\src\rt\shaders'
$bin = Join-Path $src 'bin'
$shaders = @(
    @('pathtrace', 'main', 'pathtrace'),
    @('filters', 'cs_temporal', 'temporal'),
    @('filters', 'cs_atrous', 'atrous'),
    @('filters', 'cs_compose', 'compose'),
    @('filters', 'cs_accumulate', 'accumulate'),
    @('filters', 'cs_taa', 'taa'),
    @('filters', 'cs_motion', 'motion'),
    @('filters', 'cs_copy', 'copy'),
    @('geometry', 'cs_grass', 'grass'),
    @('geometry', 'cs_cards', 'cards')
)
foreach ($s in $shaders) {
    & $Dxc -nologo -T cs_6_5 -E $s[1] -O3 -HV 2021 -Qstrip_debug -Qstrip_reflect -WX `
        (Join-Path $src "$($s[0]).hlsl") -Fo (Join-Path $bin "$($s[2]).dxil")
    if ($LASTEXITCODE) { throw "$($s[2]) did not compile" }
}

$all = New-Object IO.MemoryStream
$sources = @('..\..\shaders\frame.hlsl', '..\..\shaders\storm.hlsl', 'scene.hlsl', 'light.hlsl', 'pathtrace.hlsl', 'filters.hlsl', 'geometry.hlsl')
foreach ($f in $sources) {
    $bytes = [IO.File]::ReadAllBytes((Resolve-Path (Join-Path $src $f)))
    foreach ($b in $bytes) { if ($b -ne 13) { $all.WriteByte($b) } }
}
$sha = [Security.Cryptography.SHA1]::Create().ComputeHash($all.ToArray())
$hex = -join ($sha | ForEach-Object { $_.ToString('x2') })
[IO.File]::WriteAllText((Join-Path (Resolve-Path $bin) 'source.sha1'), "$hex`n")
Write-Host "$($shaders.Count) shaders built"
