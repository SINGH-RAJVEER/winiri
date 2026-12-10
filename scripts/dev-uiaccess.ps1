# Try a uiAccess build of Winiri on this PC, before releases are signed (#4).
#
# Windows grants uiAccess only to an executable that is signed with a certificate the
# machine trusts and installed in a secure location. This script makes both true for a
# local build, on this PC only:
#
#   -Install  (elevated) creates a self-signed code-signing certificate, trusts it
#             machine-wide (Trusted Root and Trusted Publishers of this PC), signs the
#             build with scripts/sign-windows.ps1 and copies it to
#             "%ProgramFiles%\Winiri uiAccess dev". It never touches an installed Winiri.
#   -Check    (not elevated) reports whether the dev install would get UI access, and
#             whether the running winiri.exe has it (from its startup log line).
#   -Remove   (elevated) deletes the dev install and every copy of the certificate.
#
# Build first, with uiAccess requested in winiri.exe's manifest (see docs/ELEVATION.md):
#
#   $env:WINIRI_UIACCESS = '1'; cargo build --release --bins; Remove-Item Env:\WINIRI_UIACCESS
#
# Then start it through the shell (Start menu, Explorer, Start-Process), never by a plain
# CreateProcess: `Start-Process "$env:ProgramFiles\Winiri uiAccess dev\winiri.exe"`.
#
# Trusting a self-signed root certificate machine-wide lets anything signed with its key run
# as trusted on this PC. The key stays in your certificate store only; remove it all with
# -Remove when you are done. Use this on a development machine, never on someone else's.
[CmdletBinding(DefaultParameterSetName = 'Check')]
param(
    [Parameter(ParameterSetName = 'Install', Mandatory = $true)][switch]$Install,
    [Parameter(ParameterSetName = 'Remove', Mandatory = $true)][switch]$Remove,
    [Parameter(ParameterSetName = 'Check')][switch]$Check,
    # The build to install: the directory holding winiri.exe, winiri-ctl.exe and
    # winiri-settings.exe (and winiri-shell.exe, when built).
    [Parameter(ParameterSetName = 'Install')][string]$Bin = (Join-Path $PSScriptRoot '..\target\release')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$friendlyName = 'Winiri uiAccess dev (this PC only)'
$installDir = Join-Path $env:ProgramFiles 'Winiri uiAccess dev'
$marker = Join-Path $installDir '.winiri-uiaccess-dev'
$executables = @('winiri.exe', 'winiri-ctl.exe', 'winiri-settings.exe', 'winiri-shell.exe')

function Assert-Elevated {
    $principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Run this from an elevated PowerShell (Run as administrator): it writes to Program Files and the machine certificate stores.'
    }
}
$subject = 'CN=Winiri uiAccess dev (this PC only)'
function Get-DevCertificates([string]$Store) {
    @(Get-ChildItem -Path $Store -ErrorAction SilentlyContinue | Where-Object { $_.FriendlyName -eq $friendlyName -or $_.Subject -eq $subject })
}
function Test-AsksForUiAccess([string]$Path) {
    # The manifest is embedded as UTF-8 text.
    $bytes = [IO.File]::ReadAllBytes($Path)
    [Text.Encoding]::UTF8.GetString($bytes).Contains('uiAccess="true"')
}
# The running daemon's identity (pid, executable) over IPC, or $null. A normal process
# can't read the image path of a uiAccess process, so the daemon is asked instead.
function Get-RunningDaemon {
    $ctl = Join-Path $installDir 'winiri-ctl.exe'
    if (-not (Test-Path -LiteralPath $ctl)) { $ctl = (Get-Command winiri-ctl.exe -ErrorAction SilentlyContinue).Source }
    if (-not $ctl) { return $null }
    $answer = & $ctl --timeout 2 raw-request '{"type":"settings_status"}' 2>$null
    if ($LASTEXITCODE -ne 0 -or -not $answer) { return $null }
    $json = ($answer -join "`n") | ConvertFrom-Json
    if ($json.success) { $json.result } else { $null }
}
function Stop-IfRunningFromDevInstall {
    $running = Get-RunningDaemon
    if ($running -and $running.executable.StartsWith($installDir + '\', [StringComparison]::OrdinalIgnoreCase)) {
        throw "Quit Winiri first (winiri-ctl quit): process $($running.pid) runs from $installDir."
    }
}

switch ($PSCmdlet.ParameterSetName) {
    'Install' {
        Assert-Elevated
        $Bin = (Get-Item -LiteralPath $Bin).FullName
        foreach ($name in $executables[0..2]) {
            if (-not (Test-Path -LiteralPath (Join-Path $Bin $name) -PathType Leaf)) { throw "Missing $name in $Bin." }
        }
        if (-not (Test-AsksForUiAccess (Join-Path $Bin 'winiri.exe'))) {
            throw "winiri.exe in $Bin does not ask for uiAccess. Build it with WINIRI_UIACCESS=1 (see the top of this script)."
        }
        Stop-IfRunningFromDevInstall

        # One certificate, created once and reused by later installs.
        $certificate = Get-DevCertificates 'Cert:\CurrentUser\My' | Where-Object { $_.HasPrivateKey -and $_.NotAfter -gt (Get-Date).AddDays(7) } | Select-Object -First 1
        if (-not $certificate) {
            $certificate = New-SelfSignedCertificate -Type CodeSigningCert -Subject $subject `
                -FriendlyName $friendlyName -CertStoreLocation 'Cert:\CurrentUser\My' -KeyExportPolicy NonExportable -NotAfter (Get-Date).AddYears(1)
            Write-Host "Created certificate $($certificate.Thumbprint)."
        }
        $cer = Join-Path ([IO.Path]::GetTempPath()) ("winiri-uiaccess-dev-" + $certificate.Thumbprint + '.cer')
        try {
            Export-Certificate -Cert $certificate -FilePath $cer | Out-Null
            foreach ($store in 'Cert:\LocalMachine\Root', 'Cert:\LocalMachine\TrustedPublisher') {
                if (-not (Test-Path -LiteralPath (Join-Path $store $certificate.Thumbprint))) {
                    $imported = Import-Certificate -FilePath $cer -CertStoreLocation $store
                    $imported.FriendlyName = $friendlyName
                    Write-Host "Trusted it in $store."
                }
            }
        } finally { Remove-Item -LiteralPath $cer -Force -ErrorAction SilentlyContinue }

        # Sign copies, then put them in place: the build directory keeps unsigned bytes.
        $stage = Join-Path ([IO.Path]::GetTempPath()) ('winiri-uiaccess-dev-' + [Guid]::NewGuid().ToString('N'))
        New-Item -ItemType Directory -Path $stage | Out-Null
        try {
            $files = @()
            foreach ($name in $executables) {
                $source = Join-Path $Bin $name
                if (Test-Path -LiteralPath $source -PathType Leaf) {
                    Copy-Item -LiteralPath $source -Destination $stage
                    $files += Join-Path $stage $name
                }
            }
            $env:WINIRI_SIGNING_THUMBPRINT = $certificate.Thumbprint
            $env:WINIRI_SIGNING_NO_TIMESTAMP = '1'
            & (Join-Path $PSScriptRoot 'sign-windows.ps1') -RequireTrusted -Description 'Winiri (uiAccess dev build)' @files
            New-Item -ItemType Directory -Path $installDir -Force | Out-Null
            Set-Content -LiteralPath $marker -Value "Installed by scripts/dev-uiaccess.ps1 from $Bin on $(Get-Date -Format s)."
            foreach ($file in $files) { Copy-Item -LiteralPath $file -Destination $installDir -Force }
        } finally {
            Remove-Item Env:\WINIRI_SIGNING_THUMBPRINT, Env:\WINIRI_SIGNING_NO_TIMESTAMP -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
        }
        Write-Host "Installed to $installDir."
        Write-Host "Start it through the shell: Start-Process `"$installDir\winiri.exe`""
    }

    'Remove' {
        Assert-Elevated
        Stop-IfRunningFromDevInstall
        if (Test-Path -LiteralPath $installDir) {
            if (-not (Test-Path -LiteralPath $marker -PathType Leaf)) { throw "$installDir was not created by this script; it is left alone." }
            Remove-Item -LiteralPath $installDir -Recurse -Force
            Write-Host "Removed $installDir."
        }
        foreach ($store in 'Cert:\LocalMachine\Root', 'Cert:\LocalMachine\TrustedPublisher', 'Cert:\CurrentUser\My') {
            foreach ($certificate in (Get-DevCertificates $store)) {
                Remove-Item -LiteralPath (Join-Path $store $certificate.Thumbprint) -Force
                Write-Host "Removed certificate $($certificate.Thumbprint) from $store."
            }
        }
    }

    'Check' {
        $ok = $true
        function Report([string]$What, [bool]$Pass, [string]$Detail) {
            Write-Host ("{0}  {1}  {2}" -f $(if ($Pass) { 'OK  ' } else { 'NO  ' }), $What, $Detail)
            if (-not $Pass) { $script:ok = $false }
        }
        $daemon = Join-Path $installDir 'winiri.exe'
        Report 'dev install' (Test-Path -LiteralPath $daemon) $installDir
        if (Test-Path -LiteralPath $daemon) {
            Report 'winiri.exe asks for uiAccess' (Test-AsksForUiAccess $daemon) ''
            foreach ($name in $executables) {
                $path = Join-Path $installDir $name
                if (Test-Path -LiteralPath $path) {
                    $signature = Get-AuthenticodeSignature -LiteralPath $path
                    Report "$name signature" ($signature.Status -eq 'Valid') "$($signature.Status) $($signature.SignerCertificate.Subject)"
                }
            }
        }
        # A normal process can't read the image path of a uiAccess one: ask the daemon.
        $running = Get-RunningDaemon
        $fromDev = @($running | Where-Object { $_.executable.StartsWith($installDir + '\', [StringComparison]::OrdinalIgnoreCase) })
        Report 'winiri.exe running from the dev install' ($fromDev.Count -gt 0) $(if ($running) { "pid $($running.pid) $($running.executable)" } else { 'no Winiri answers over IPC' })
        $log = Join-Path $env:LOCALAPPDATA 'winiri\winiri.log'
        if ($fromDev.Count -and (Test-Path -LiteralPath $log)) {
            $line = Select-String -LiteralPath $log -Pattern 'UI access: |running as administrator - ' | Select-Object -Last 1
            Report 'it has UI access (log)' ($null -ne $line -and $line.Line -match 'UI access: on') $(if ($line) { $line.Line.Trim() } else { 'no startup line in the log' })
        }
        if (-not $ok) { exit 1 }
    }
}
