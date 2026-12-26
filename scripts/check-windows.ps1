# Unpacks a Windows archive and runs the real terrula.exe the way people will:
# from PowerShell, from cmd, with non-ASCII paths, and as an MCP server.
param([Parameter(Mandatory)][string]$Archive)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

$sums = Get-Content (Join-Path (Split-Path $Archive) 'SHA256SUMS')
$want = ($sums | Where-Object { $_ -like "*$(Split-Path $Archive -Leaf)" }).Split(' ')[0]
if ((Get-FileHash $Archive -Algorithm SHA256).Hash -ne $want) { throw 'checksum mismatch' }

$work = Join-Path ([IO.Path]::GetTempPath()) "terrula check $PID Карта"
New-Item -ItemType Directory $work | Out-Null
Expand-Archive $Archive $work
$exe = (Get-ChildItem $work -Recurse -Filter terrula.exe).FullName
Set-Location $work
[Console]::OutputEncoding = [Text.UTF8Encoding]::new()
$OutputEncoding = [Text.UTF8Encoding]::new()

function Check([string]$what, [bool]$ok, $got) {
    if (-not $ok) { throw "FAILED: $what`n$($got | Out-String)" }
    Write-Host "ok: $what"
}

$out = & $exe --version
Check 'version' ($LASTEXITCODE -eq 0 -and $out -like 'terrula *') $out

"name,lon,lat`nБишкек,74.59,42.87`nОш,72.8,40.53" | Set-Content 'города.csv' -Encoding utf8NoBOM
$out = & $exe info 'города.csv' 2>&1
Check 'info on a non-ASCII path' ($LASTEXITCODE -eq 0 -and "$out" -like '*2 features (2 Point)*Бишкек*') $out

# A 50 km circle is 7854 square kilometres; the 128-sided outline is a little smaller.
$pipe = 'города.csv | buffer 50km | assert $area > 7820 and $area < 7860 | save zone.geojson | render map.png color=name width=400'
$out = & $exe run $pipe 2>&1
Check 'buffer, save and render' ($LASTEXITCODE -eq 0 -and "$out" -like '*assert ok*saved zone.geojson*rendered map.png*') $out
$png = [IO.File]::ReadAllBytes((Join-Path $work 'map.png'))
Check 'map.png is a PNG' ($png[1] -eq 80 -and $png[2] -eq 78 -and $png[3] -eq 71) $png.Length

Copy-Item 'города.csv' 'cities.csv'
$out = cmd /c "`"$exe`" run `"cities.csv | filter lon == 1 or name ~ 'nothing' | show`"" 2>&1
Check 'unknown field is explained from cmd' ($LASTEXITCODE -eq 1 -and "$out" -like '*unknown field*lon*') $out
$out = cmd /c "`"$exe`" run `"cities.csv | filter `$lat < 41 | assert `$count == 1`"" 2>&1
Check 'pipeline from cmd' ($LASTEXITCODE -eq 0 -and "$out" -like '*filter 2 -> 1*') $out
$out = & $exe run 'cities.csv | save cities.csv' 2>&1
Check 'input is never overwritten' ($LASTEXITCODE -eq 1 -and "$out" -like '*input of this run*') $out

$ask = @(
    '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}'
    '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"gis_info","arguments":{"path":"cities.csv"}}}'
    '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"gis_info","arguments":{"path":"C:\\Windows\\win.ini"}}}'
    '{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"gis_info","arguments":{"path":"..\\..\\secret.csv"}}}'
)
$out = $ask | & $exe mcp . | ForEach-Object { $_ | ConvertFrom-Json }
Check 'MCP handshake' ($out[0].result.serverInfo.name -eq 'terrula') $out
Check 'MCP reads inside the folder' ($out[1].result.isError -eq $false) $out[1].result.content
Check 'MCP refuses files outside the folder' ($out[2].result.isError -and $out[2].result.content[0].text -like '*outside the allowed folder*') $out[2].result.content
Check 'MCP refuses to climb up' ($out[3].result.isError -eq $true) $out[3].result.content

Set-Location ([IO.Path]::GetTempPath())
Remove-Item $work -Recurse -Force
Write-Host 'Windows archive works'
