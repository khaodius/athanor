# Downloads NVIDIA's DLSS library and its three DLLs into vendor\dlss, where the next build finds
# them. NVIDIA's license (vendor\dlss\LICENSE.txt) covers them; it keeps them out of the repository.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$from = 'https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16'
$to = Join-Path $PSScriptRoot '..\vendor\dlss'
$files = [ordered]@{
    'lib/Windows_x86_64/x64/nvsdk_ngx_s.lib' = '7b9a5239c1145af5f645ab472aa066f9ea79db36ac819562312aae69d65f3765'
    'lib/Windows_x86_64/rel/nvngx_dlss.dll'  = 'd00b5b0ab29c3ca101b70c3a5ecb3a01b7ef33766a3383a28a18623083e6123e'
    'lib/Windows_x86_64/rel/nvngx_dlssd.dll' = 'b49435ae346f227feafe7bbe937d88277ea0ee7323975ec06488f377fdb46cee'
    'lib/Windows_x86_64/rel/nvngx_dlssg.dll' = '8d59d49b36410dd6b62fef2503a5871d347415bd85d943fa0848563a95dd50c7'
    'LICENSE.txt'                            = 'd4216e39ebef5f9b50a6712ebb37beeb5379862a67733a9999c651f21592aaf0'
}

New-Item -ItemType Directory -Force $to | Out-Null
foreach ($f in $files.GetEnumerator()) {
    $path = Join-Path $to (Split-Path $f.Key -Leaf)
    if ((Test-Path $path) -and (Get-FileHash $path -Algorithm SHA256).Hash -eq $f.Value) {
        Write-Host "$(Split-Path $path -Leaf) is there"
        continue
    }
    $tmp = "$path.tmp"
    Invoke-WebRequest "$from/$($f.Key)" -OutFile $tmp -UseBasicParsing
    $hash = (Get-FileHash $tmp -Algorithm SHA256).Hash
    if ($hash -ne $f.Value) {
        Remove-Item $tmp
        throw "$($f.Key) has SHA-256 $hash, not $($f.Value)"
    }
    Move-Item -Force $tmp $path
    Write-Host "$(Split-Path $path -Leaf) downloaded"
}
Write-Host 'Build again: cargo build --release'
