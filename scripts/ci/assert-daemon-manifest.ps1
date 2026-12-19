# Inspect the embedded RT_MANIFEST without launching the daemon.
[CmdletBinding()]
param(
    [Parameter(Mandatory, Position = 0)][string]$Path,
    [switch]$UiAccess
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$file = (Get-Item -LiteralPath $Path).FullName
$kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
$arch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } else { 'x64' }
$mt = Get-ChildItem -Path "$kits\*\$arch\mt.exe" -ErrorAction SilentlyContinue |
    Sort-Object { [version]$_.Directory.Parent.Name } -Descending | Select-Object -First 1
if (-not $mt) { throw "Cannot find Windows SDK mt.exe for $arch" }
$manifest = [IO.Path]::GetTempFileName()
try {
    & $mt.FullName -nologo "-inputresource:$file;#1" "-out:$manifest"
    if ($LASTEXITCODE -ne 0) { throw "Cannot extract the application manifest from $file" }
    $xml = [xml](Get-Content -LiteralPath $manifest -Raw)
    $levels = $xml.SelectNodes("//*[local-name()='requestedExecutionLevel']")
    $expected = $UiAccess.IsPresent.ToString().ToLowerInvariant()
    if ($levels.Count -ne 1 -or $levels[0].level -cne 'asInvoker' -or $levels[0].uiAccess -cne $expected) {
        throw "Expected asInvoker and uiAccess=$expected in $file"
    }
} finally {
    Remove-Item -LiteralPath $manifest -Force
}
