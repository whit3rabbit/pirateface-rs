# Install pf (and its other name, pirateface) from a GitHub release, on Windows.
#
#   irm https://raw.githubusercontent.com/whit3rabbit/pirateface-rs/master/install.ps1 | iex
#
# Settings (environment):
#   PF_INSTALL_VERSION  release to install, such as 0.2.0 (default: the latest release)
#   PF_INSTALL_DIR      where to put the binaries (default: %LOCALAPPDATA%\Programs\pirateface)
#
# The archive is checked against the release's SHA256SUMS before anything is installed.
# Runs as a script block, so an error stops the install without closing the caller's shell.
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'  # Invoke-WebRequest is many times slower with the bar.
    # Windows PowerShell 5.1 may default to TLS 1.0, which GitHub refuses.
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $Repo = 'whit3rabbit/pirateface-rs'
    $InstallDir = if ($env:PF_INSTALL_DIR) { $env:PF_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\pirateface' }

    # x64 build only. Windows on ARM runs it under emulation.
    if (-not [Environment]::Is64BitOperatingSystem) {
        throw 'pf needs 64-bit Windows.'
    }
    $Target = 'x86_64-pc-windows-msvc'

    $Version = "$env:PF_INSTALL_VERSION".TrimStart('v')
    if (-not $Version) {
        $release = Invoke-RestMethod -UseBasicParsing -Headers @{ 'User-Agent' = 'pirateface-installer' } `
            -Uri "https://api.github.com/repos/$Repo/releases/latest"
        $Version = "$($release.tag_name)".TrimStart('v')
        if (-not $Version) { throw 'Could not find the latest release. Set PF_INSTALL_VERSION and try again.' }
    }
    if ($Version -notmatch '^[0-9A-Za-z.+-]+$') { throw "Not a version: $Version" }

    $Asset = "pirateface-$Version-$Target.zip"
    $Base = "https://github.com/$Repo/releases/download/v$Version"
    $Tmp = Join-Path ([IO.Path]::GetTempPath()) ("pirateface-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $Tmp | Out-Null
    try {
        Write-Host "Downloading pf $Version for $Target..."
        Invoke-WebRequest -UseBasicParsing -Uri "$Base/$Asset" -OutFile (Join-Path $Tmp $Asset)
        Invoke-WebRequest -UseBasicParsing -Uri "$Base/SHA256SUMS" -OutFile (Join-Path $Tmp 'SHA256SUMS')

        $expected = $null
        foreach ($line in Get-Content (Join-Path $Tmp 'SHA256SUMS')) {
            $parts = $line -split '\s+', 2
            if ($parts.Count -eq 2 -and $parts[1].TrimStart('*') -eq $Asset) { $expected = $parts[0].ToLower(); break }
        }
        if (-not $expected) { throw "SHA256SUMS has no entry for $Asset" }
        $actual = (Get-FileHash -Algorithm SHA256 -Path (Join-Path $Tmp $Asset)).Hash.ToLower()
        if ($expected -ne $actual) {
            throw "Checksum mismatch for ${Asset}: expected $expected, got $actual. Nothing was installed."
        }

        $Extract = Join-Path $Tmp 'x'
        Expand-Archive -Path (Join-Path $Tmp $Asset) -DestinationPath $Extract
        foreach ($b in 'pf.exe', 'pirateface.exe') {
            if (-not (Test-Path (Join-Path $Extract $b))) { throw "The archive has no $b" }
        }

        New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
        foreach ($b in 'pf.exe', 'pirateface.exe') {
            Copy-Item -Force (Join-Path $Extract $b) (Join-Path $InstallDir $b)
        }
    } finally {
        Remove-Item -Recurse -Force $Tmp -ErrorAction SilentlyContinue
    }

    Write-Host "Installed pf and pirateface $Version to $InstallDir"

    # Add the folder to the user's PATH once, comparing full paths so a trailing slash is not a new entry.
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $entries = @(if ($userPath) { $userPath -split ';' | Where-Object { $_.Trim() } })
    $want = [IO.Path]::GetFullPath($InstallDir).TrimEnd('\')
    $present = $entries | Where-Object {
        try { [IO.Path]::GetFullPath($_.Trim()).TrimEnd('\') -ieq $want } catch { $false }
    }
    if (-not $present) {
        [Environment]::SetEnvironmentVariable('Path', (($entries + $InstallDir) -join ';'), 'User')
        Write-Host "Added $InstallDir to your PATH. Open a new terminal to use pf."
    }
}
