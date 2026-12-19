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
#             whether the running winiri.exe has it (from its process token over IPC).
#   -Remove   (elevated) deletes the dev install and every copy of the certificate.
#
# Build first, with uiAccess requested in winiri.exe's manifest (see docs/ELEVATION.md):
#
#   $env:WINIRI_UIACCESS = '1'; cargo build --release --bins; Remove-Item Env:\WINIRI_UIACCESS
#   cargo build --release --manifest-path shell/Cargo.toml -p winiri-shell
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
    # winiri-settings.exe. The shell normally builds in its own workspace.
    [Parameter(ParameterSetName = 'Install')][string]$Bin = (Join-Path $PSScriptRoot '..\target\release'),
    [Parameter(ParameterSetName = 'Install')][string]$ShellBin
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
# The running daemon's identity (pid, executable) over IPC, or $null. A normal process
# can't read the image path of a uiAccess process, so the daemon is asked instead.
function Get-RunningDaemon {
    $ctl = Join-Path $installDir 'winiri-ctl.exe'
    if (-not (Test-Path -LiteralPath $ctl -PathType Leaf)) { return $null }
    $answer = '{"type":"settings_status"}' | & $ctl --timeout 2 raw-request - 2>$null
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
        if (-not $ShellBin) {
            $ShellBin = if (Test-Path -LiteralPath (Join-Path $Bin 'winiri-shell.exe') -PathType Leaf) {
                $Bin
            } else { Join-Path $PSScriptRoot '..\shell\target\release' }
        }
        $sources = foreach ($name in $executables) {
            $dir = if ($name -eq 'winiri-shell.exe') { $ShellBin } else { $Bin }
            $source = Join-Path $dir $name
            if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "Missing $source." }
            $source
        }
        & (Join-Path $PSScriptRoot 'ci\assert-daemon-manifest.ps1') (Join-Path $Bin 'winiri.exe') -UiAccess
        if ((Test-Path -LiteralPath $installDir) -and -not (Test-Path -LiteralPath $marker -PathType Leaf)) {
            throw "$installDir was not created by this script; it is left alone."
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
            foreach ($source in $sources) {
                Copy-Item -LiteralPath $source -Destination $stage
                $files += Join-Path $stage (Split-Path $source -Leaf)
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
            & (Join-Path $PSScriptRoot 'ci\assert-daemon-manifest.ps1') $daemon -UiAccess
            foreach ($name in $executables) {
                $path = Join-Path $installDir $name
                if (Test-Path -LiteralPath $path -PathType Leaf) {
                    $signature = Get-AuthenticodeSignature -LiteralPath $path
                    Report "$name signature" ($signature.Status -eq 'Valid') "$($signature.Status)"
                } else { Report "$name installed" $false 'missing' }
            }
        }
        # A normal process can't read the image path of a uiAccess one: ask the daemon.
        $running = Get-RunningDaemon
        $fromDev = $null -ne $running -and $running.executable -eq $daemon
        Report 'winiri.exe running from the dev install' $fromDev $(if ($running) { "pid $($running.pid) $($running.executable)" } else { 'no response from the dev client' })
        if ($fromDev) {
            $flag = $running.PSObject.Properties['ui_access']
            Report 'daemon token has UI access' ($null -ne $flag -and $flag.Value -is [bool] -and $flag.Value) $(if (-not $flag) { 'rebuild the dev daemon' } else { '' })
        }
        if (-not $ok) { exit 1 }
    }
}
