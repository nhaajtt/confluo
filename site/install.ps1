# Installs Confluo for the current user. No administrator rights needed.
#
#   irm https://confluo.nhaajt.com/install.ps1 | iex
#
# Paste that line into PowerShell (Windows PowerShell 5.1 or PowerShell 7).
#
# What it does: downloads the installer over HTTPS into your temp folder, checks its SHA-256
# against the value below, runs it silently, deletes it, starts Confluo. The installer carries
# everything Confluo uses, puts an icon on the desktop and the command confluo on your PATH.
# Run it again to update.

& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'

    $base = 'https://confluo.nhaajt.com'
    $expected = '__SHA256__'

    if (-not [Environment]::Is64BitOperatingSystem) {
        throw 'Confluo needs 64-bit Windows 10 or 11.'
    }
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $setup = Join-Path ([IO.Path]::GetTempPath()) ("Confluo-setup-" + [Guid]::NewGuid().ToString('N') + '.exe')
    try {
        Write-Host 'Downloading Confluo...'
        Invoke-WebRequest -Uri "$base/download/Confluo-setup.exe" -OutFile $setup -UseBasicParsing

        # Plain .NET rather than Get-FileHash, which some PowerShell setups cannot load.
        $stream = [IO.File]::OpenRead($setup)
        try {
            $sha = [Security.Cryptography.SHA256]::Create()
            $actual = -join ($sha.ComputeHash($stream) | ForEach-Object { $_.ToString('x2') })
        }
        finally {
            $stream.Dispose()
        }
        if ($actual -ne $expected) {
            throw "The download does not match the published checksum (got $actual). Nothing was installed."
        }

        Write-Host 'Installing...'
        $run = Start-Process -FilePath $setup -ArgumentList '/S' -Wait -PassThru
        if ($run.ExitCode -ne 0) {
            throw "The installer stopped with code $($run.ExitCode)."
        }
    }
    finally {
        Remove-Item -Path $setup -Force -ErrorAction SilentlyContinue
    }

    # The installer writes down where it put the app (an earlier install's folder is kept).
    $key = Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Confluo' -ErrorAction SilentlyContinue
    $folder = if ($key.InstallLocation) { $key.InstallLocation.Trim('"') } else { Join-Path $env:LOCALAPPDATA 'Confluo' }
    $app = Join-Path $folder 'confluo-app.exe'
    if (-not (Test-Path $app)) {
        throw 'The installer finished but Confluo was not found. Please use the .exe download instead.'
    }
    # New terminals know the command already; tell this one too.
    if (($env:PATH -split ';') -notcontains $folder) { $env:PATH += ";$folder" }
    Start-Process -FilePath $app
    Write-Host 'Confluo is installed and running. Open it from the desktop or the Start menu, or type'
    Write-Host '  confluo               to open it from a terminal'
    Write-Host '  confluo get <link>    to download without the window'
}
