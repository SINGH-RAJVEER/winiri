# Authenticode-sign Windows files for a Winiri release.
#
# One entry point for every signing path: the release workflow, the installer's
# SignTool hook (packaging/windows/winiri.iss) and local test builds.  The certificate
# comes from the environment, so callers never pass secrets on a command line:
#
#   WINIRI_SIGNING_PFX_BASE64     base64 of a PFX (code-signing certificate and key)
#   WINIRI_SIGNING_PFX_PASSWORD   its password
# or
#   WINIRI_SIGNING_THUMBPRINT     SHA-1 thumbprint of a certificate with its private key
#                                 in Cert:\CurrentUser\My (a hardware token, or the
#                                 self-signed certificate of a local test build)
#
#   WINIRI_SIGNING_TIMESTAMP_URL  RFC 3161 timestamp server (default: DigiCert's)
#   WINIRI_SIGNING_NO_TIMESTAMP=1 sign without a timestamp (offline local tests only)
#
# With none of the certificate variables set, Test-WiniriSigning reports $false and
# callers ship unsigned, as before.  Every signature is verified after signing: the
# file must carry a signature by exactly the configured certificate.  -RequireTrusted
# also demands that Windows trusts the chain (status Valid), as a release must.
[CmdletBinding(DefaultParameterSetName = 'Sign')]
param(
    [Parameter(ParameterSetName = 'Sign', Mandatory = $true, Position = 0, ValueFromRemainingArguments = $true)]
    [string[]]$Path,
    [Parameter(ParameterSetName = 'Sign')][switch]$RequireTrusted,
    [Parameter(ParameterSetName = 'Sign')][string]$Description = 'Winiri',
    # Print the signer subject and thumbprint when signing is configured, nothing otherwise.
    [Parameter(ParameterSetName = 'Query', Mandatory = $true)][switch]$Signer
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Get-SignTool {
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    $arch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { @('arm64', 'x64') } else { @('x64', 'x86') }
    foreach ($a in $arch) {
        $found = @(Get-ChildItem -Path (Join-Path $kits "*\$a\signtool.exe") -ErrorAction SilentlyContinue |
            Sort-Object { [version]($_.Directory.Parent.Name -replace '[^0-9.]', '') } -Descending)
        if ($found.Count) { return $found[0].FullName }
    }
    $command = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($command) { return $command.Source }
    throw 'signtool.exe not found: install the Windows 10/11 SDK signing tools.'
}

# The configured certificate: @{ Kind; Certificate; Pfx; Password }, or $null when signing is off.
function Get-SigningCertificate {
    if ($env:WINIRI_SIGNING_PFX_BASE64) {
        if ($env:WINIRI_SIGNING_THUMBPRINT) { throw 'Set either WINIRI_SIGNING_PFX_BASE64 or WINIRI_SIGNING_THUMBPRINT, not both.' }
        $bytes = [Convert]::FromBase64String($env:WINIRI_SIGNING_PFX_BASE64)
        $password = [string]$env:WINIRI_SIGNING_PFX_PASSWORD
        $flags = [Security.Cryptography.X509Certificates.X509KeyStorageFlags]::EphemeralKeySet
        $collection = [Security.Cryptography.X509Certificates.X509Certificate2Collection]::new()
        $collection.Import($bytes, $password, $flags)
        $withKey = @($collection | Where-Object HasPrivateKey)
        if ($withKey.Count -ne 1) { throw "The PFX must hold exactly one certificate with a private key (found $($withKey.Count))." }
        # signtool reads the PFX from a file; keep it only for the duration of this script.
        $pfx = Join-Path ([IO.Path]::GetTempPath()) ('winiri-sign-' + [Guid]::NewGuid().ToString('N') + '.pfx')
        [IO.File]::WriteAllBytes($pfx, $bytes)
        return @{ Kind = 'pfx'; Certificate = $withKey[0]; Pfx = $pfx; Password = $password }
    }
    if ($env:WINIRI_SIGNING_THUMBPRINT) {
        $thumbprint = ($env:WINIRI_SIGNING_THUMBPRINT -replace '[^0-9A-Fa-f]', '').ToUpperInvariant()
        if ($thumbprint.Length -ne 40) { throw 'WINIRI_SIGNING_THUMBPRINT must be a 40-hex-digit SHA-1 thumbprint.' }
        $certificate = Get-Item -LiteralPath "Cert:\CurrentUser\My\$thumbprint" -ErrorAction SilentlyContinue
        if (-not $certificate) { throw "No certificate $thumbprint in Cert:\CurrentUser\My." }
        if (-not $certificate.HasPrivateKey) { throw "Certificate $thumbprint has no private key here." }
        return @{ Kind = 'store'; Certificate = $certificate; Pfx = $null; Password = $null }
    }
    $null
}

function Test-CodeSigningUsage($Certificate) {
    $eku = @($Certificate.Extensions | Where-Object { $_ -is [Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension] })
    # No EKU extension means any usage; otherwise it must list Code Signing (1.3.6.1.5.5.7.3.3).
    (-not $eku.Count) -or @($eku[0].EnhancedKeyUsages | Where-Object Value -eq '1.3.6.1.5.5.7.3.3').Count -gt 0
}

$signing = Get-SigningCertificate
try {
    if ($Signer) {
        if ($signing) { "$($signing.Certificate.Subject) ($($signing.Certificate.Thumbprint))" }
        return
    }
    if (-not $signing) { throw 'Signing is not configured: set WINIRI_SIGNING_PFX_BASE64 or WINIRI_SIGNING_THUMBPRINT.' }
    $certificate = $signing.Certificate
    if (-not (Test-CodeSigningUsage $certificate)) { throw "Certificate $($certificate.Thumbprint) is not for code signing." }
    $now = Get-Date
    if ($now -lt $certificate.NotBefore -or $now -gt $certificate.NotAfter) { throw "Certificate $($certificate.Thumbprint) is not valid now." }

    $signtool = Get-SignTool
    $files = @($Path | ForEach-Object { (Get-Item -LiteralPath $_).FullName })
    $arguments = @('sign', '/fd', 'SHA256', '/d', $Description)
    if ($signing.Kind -eq 'pfx') {
        $arguments += @('/f', $signing.Pfx)
        if ($signing.Password) { $arguments += @('/p', $signing.Password) }
    } else {
        $arguments += @('/s', 'My', '/sha1', $certificate.Thumbprint)
    }
    if ($env:WINIRI_SIGNING_NO_TIMESTAMP -ne '1') {
        $timestamp = if ($env:WINIRI_SIGNING_TIMESTAMP_URL) { $env:WINIRI_SIGNING_TIMESTAMP_URL } else { 'http://timestamp.digicert.com' }
        $arguments += @('/tr', $timestamp, '/td', 'SHA256')
    }
    # Timestamp servers fail now and then; retry the whole call a few times.
    $output = $null
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        $output = & $signtool @arguments @files 2>&1
        if ($LASTEXITCODE -eq 0) { break }
        if ($attempt -lt 3) { Start-Sleep -Seconds (5 * $attempt) }
    }
    if ($LASTEXITCODE -ne 0) {
        # The password is never echoed: signtool does not print its arguments.
        throw "signtool failed ($LASTEXITCODE):`n$($output -join "`n")"
    }

    foreach ($file in $files) {
        $signature = Get-AuthenticodeSignature -LiteralPath $file
        if ($null -eq $signature.SignerCertificate -or $signature.SignerCertificate.Thumbprint -ne $certificate.Thumbprint) {
            throw "Not signed by $($certificate.Thumbprint): $file"
        }
        if ($RequireTrusted -and $signature.Status -ne 'Valid') {
            throw "Signature of $file is $($signature.Status): $($signature.StatusMessage)"
        }
        Write-Host "signed $([IO.Path]::GetFileName($file)) ($($signature.Status))"
    }
} finally {
    if ($signing -and $signing.Pfx) { Remove-Item -LiteralPath $signing.Pfx -Force -ErrorAction SilentlyContinue }
}
