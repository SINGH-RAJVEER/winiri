# Test scripts/sign-windows.ps1 with a throwaway self-signed certificate.
# No administrator rights, no network (no timestamp), and the certificate is removed again.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$sign = Join-Path $PSScriptRoot '..\sign-windows.ps1'
$work = Join-Path ([IO.Path]::GetTempPath()) ('winiri-sign-test-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work | Out-Null
$saved = @{}
foreach ($name in 'WINIRI_SIGNING_PFX_BASE64', 'WINIRI_SIGNING_PFX_PASSWORD', 'WINIRI_SIGNING_THUMBPRINT', 'WINIRI_SIGNING_NO_TIMESTAMP') {
    $saved[$name] = [Environment]::GetEnvironmentVariable($name)
    [Environment]::SetEnvironmentVariable($name, $null)
}
$certificate = $null
$failures = 0
function Check([string]$Name, [scriptblock]$Test) {
    try { & $Test; Write-Host "PASS  $Name" }
    catch { $script:failures++; Write-Host "FAIL  $Name`n      $($_.Exception.Message)" }
}
function Expect-Error([scriptblock]$Action, [string]$Pattern) {
    try { & $Action | Out-Null } catch {
        if ($_.Exception.Message -notmatch $Pattern) { throw "wrong error: $($_.Exception.Message)" }
        return
    }
    throw "expected an error matching '$Pattern'"
}
function New-Target([string]$Name) {
    # A copy of a system PE whose COFF timestamp is changed: Windows lists the original in
    # a security catalog, and the catalog (keyed on a hash that ignores embedded signatures)
    # would otherwise be reported instead of the signature under test.
    $path = Join-Path $work $Name
    $bytes = [IO.File]::ReadAllBytes((Join-Path $env:WINDIR 'System32\whoami.exe'))
    $pe = [BitConverter]::ToInt32($bytes, 0x3c)
    [BitConverter]::GetBytes([int]0x5EED5EED).CopyTo($bytes, $pe + 8)
    [IO.File]::WriteAllBytes($path, $bytes)
    if ((Get-AuthenticodeSignature -LiteralPath $path).Status -ne 'NotSigned') { throw "test file is still signed: $path" }
    $path
}
try {
    Check 'unconfigured: -Signer prints nothing' {
        if (& $sign -Signer) { throw 'expected no signer' }
    }
    Check 'unconfigured: signing refuses' {
        Expect-Error { & $sign (New-Target 'unconfigured.exe') } 'not configured'
    }

    $certificate = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=Winiri signing test' `
        -CertStoreLocation Cert:\CurrentUser\My -KeyExportPolicy Exportable -NotAfter (Get-Date).AddDays(1)
    $env:WINIRI_SIGNING_NO_TIMESTAMP = '1'

    Check 'store thumbprint: signs and verifies the signer' {
        $env:WINIRI_SIGNING_THUMBPRINT = $certificate.Thumbprint
        $files = @((New-Target 'a b.exe'), (New-Target 'c.exe'))
        & $sign @files | Out-Null
        foreach ($file in $files) {
            if ((Get-AuthenticodeSignature -LiteralPath $file).SignerCertificate.Thumbprint -ne $certificate.Thumbprint) { throw "not signed: $file" }
        }
        if ((& $sign -Signer) -notmatch [regex]::Escape($certificate.Thumbprint)) { throw '-Signer does not name the certificate' }
    }
    Check 'store thumbprint: -RequireTrusted rejects an untrusted certificate' {
        Expect-Error { & $sign -RequireTrusted (New-Target 'trusted.exe') } 'UnknownError|NotTrusted|not trusted|Status'
    }
    Check 'store thumbprint: an unknown thumbprint is refused' {
        $env:WINIRI_SIGNING_THUMBPRINT = '00' * 20
        Expect-Error { & $sign (New-Target 'unknown.exe') } 'No certificate'
    }

    Check 'pfx: signs with the certificate from the environment' {
        $env:WINIRI_SIGNING_THUMBPRINT = $null
        $password = [Guid]::NewGuid().ToString('N')
        $pfx = Join-Path $work 'test.pfx'
        Export-PfxCertificate -Cert $certificate -FilePath $pfx -Password (ConvertTo-SecureString $password -AsPlainText -Force) | Out-Null
        $env:WINIRI_SIGNING_PFX_BASE64 = [Convert]::ToBase64String([IO.File]::ReadAllBytes($pfx))
        $env:WINIRI_SIGNING_PFX_PASSWORD = $password
        $file = New-Target 'pfx.exe'
        & $sign $file | Out-Null
        if ((Get-AuthenticodeSignature -LiteralPath $file).SignerCertificate.Thumbprint -ne $certificate.Thumbprint) { throw 'not signed' }
        $left = @(Get-ChildItem -LiteralPath ([IO.Path]::GetTempPath()) -Filter 'winiri-sign-*.pfx' -ErrorAction SilentlyContinue)
        if ($left.Count) { throw "temporary PFX left behind: $($left.Name -join ', ')" }
    }
    Check 'pfx and thumbprint together are refused' {
        $env:WINIRI_SIGNING_THUMBPRINT = $certificate.Thumbprint
        Expect-Error { & $sign -Signer } 'not both'
    }
} finally {
    foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name, $saved[$name]) }
    if ($certificate) { Remove-Item -LiteralPath "Cert:\CurrentUser\My\$($certificate.Thumbprint)" -Force -ErrorAction SilentlyContinue }
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
if ($failures) { throw "$failures signing test(s) failed" }
Write-Host 'All signing tests passed.'
