# Installs or updates macaroni from its GitHub releases, for Windows:
#
#   irm https://raw.githubusercontent.com/andyruwruw/macaroni-terminal/main/install.ps1 | iex
#
# Downloads the newest release (pre-releases included; set MACARONI_VERSION to pick one, such
# as 0.1.0-alpha.4), checks it against the release's SHA256SUMS, and installs it to
# %LOCALAPPDATA%\Programs\macaroni, the same place `./rebuild` builds to, with a Start menu
# shortcut and the folder on your PATH for macaroni-cli. A running macaroni is closed as its
# close button would (so it saves its session) and started again. No admin rights needed;
# settings and data are never touched. MACARONI_UNINSTALL=1 removes it instead.

$install = {
    $ErrorActionPreference = 'Stop'
    # Invoke-WebRequest's progress bar slows downloads to a crawl on Windows PowerShell.
    $ProgressPreference = 'SilentlyContinue'
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

    $repo = 'andyruwruw/macaroni-terminal'
    $dest = Join-Path $env:LOCALAPPDATA 'Programs\macaroni'
    $link = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\macaroni.lnk'

    # The processes running from the install: the app and Chromium's helpers.
    function Get-Running {
        Get-Process | Where-Object { $_.Path -and $_.Path.StartsWith("$dest\", 'OrdinalIgnoreCase') }
    }

    # Closes the installed app and waits for it, killing what's left after 10 seconds.
    function Close-Macaroni {
        $running = @(Get-Running)
        if ($running.Count -eq 0) { return $false }
        Write-Host 'Closing macaroni...'
        # Without /F, taskkill posts WM_CLOSE, so the app saves its session.
        foreach ($p in $running) { taskkill /PID $p.Id 2>&1 | Out-Null }
        $deadline = (Get-Date).AddSeconds(10)
        while ((Get-Date) -lt $deadline -and @(Get-Running).Count -gt 0) { Start-Sleep -Milliseconds 250 }
        Get-Running | Stop-Process -Force -ErrorAction SilentlyContinue
        while (@(Get-Running).Count -gt 0) { Start-Sleep -Milliseconds 250 }
        return $true
    }

    # Adds or removes the install folder on the user's PATH.
    function Set-UserPath([bool]$add) {
        $path = [Environment]::GetEnvironmentVariable('Path', 'User')
        $parts = @($path -split ';' | Where-Object { $_ -and $_ -ne $dest })
        if ($add) { $parts += $dest }
        [Environment]::SetEnvironmentVariable('Path', ($parts -join ';'), 'User')
    }

    if ($env:MACARONI_UNINSTALL -eq '1') {
        Close-Macaroni | Out-Null
        Remove-Item $dest -Recurse -Force -ErrorAction SilentlyContinue
        Remove-Item $link -Force -ErrorAction SilentlyContinue
        Set-UserPath $false
        Write-Host "Removed $dest. Settings and data are kept."
        return
    }

    $api = "https://api.github.com/repos/$repo/releases"
    $release = if ($env:MACARONI_VERSION) {
        Invoke-RestMethod "$api/tags/v$($env:MACARONI_VERSION)"
    } else {
        # /releases/latest skips pre-releases; the list is newest first and includes them.
        @(Invoke-RestMethod "${api}?per_page=1")[0]
    }
    $asset = $release.assets | Where-Object { $_.name -like '*-windows-x64.zip' } | Select-Object -First 1
    $sums = $release.assets | Where-Object { $_.name -eq 'SHA256SUMS' } | Select-Object -First 1
    if (-not $asset) { throw "$($release.tag_name) has no Windows download" }
    if (-not $sums) { throw "$($release.tag_name) has no SHA256SUMS to check the download against" }

    $temp = Join-Path ([IO.Path]::GetTempPath()) "macaroni-install-$([Guid]::NewGuid())"
    New-Item -ItemType Directory $temp | Out-Null
    try {
        Write-Host "Downloading macaroni $($release.tag_name)..."
        $zip = Join-Path $temp $asset.name
        Invoke-WebRequest $asset.browser_download_url -OutFile $zip -UseBasicParsing
        $sumsFile = Join-Path $temp 'SHA256SUMS'
        Invoke-WebRequest $sums.browser_download_url -OutFile $sumsFile -UseBasicParsing
        $expected = $null
        foreach ($line in Get-Content $sumsFile) {
            if ($line -match "^([0-9a-f]{64})\s+\*?$([Regex]::Escape($asset.name))\s*$") { $expected = $Matches[1]; break }
        }
        $actual = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
        if (-not $expected -or $actual -ne $expected) { throw "$($asset.name) didn't match its SHA-256; nothing was installed" }

        Expand-Archive $zip -DestinationPath $temp
        $bundle = Join-Path $temp 'macaroni'
        if (-not (Test-Path (Join-Path $bundle 'macaroni.exe'))) { throw "$($asset.name) doesn't hold macaroni.exe" }

        $wasRunning = Close-Macaroni
        # robocopy /MIR leaves nothing from the previous version; codes below 8 mean success.
        robocopy $bundle $dest /MIR /NFL /NDL /NJH /NJS /NP | Out-Null
        if ($LASTEXITCODE -ge 8) { throw "copying to $dest failed (robocopy $LASTEXITCODE)" }

        $exe = Join-Path $dest 'macaroni.exe'
        $shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($link)
        $shortcut.TargetPath = $exe
        $shortcut.WorkingDirectory = $dest
        $shortcut.IconLocation = "$exe,0"
        $shortcut.Save()
        Set-UserPath $true

        Write-Host "Installed macaroni $($release.tag_name) to $dest."
        Write-Host 'macaroni-cli is on your PATH in new terminals.'
        # Through Explorer, so the app gets a clean environment and outlives this script.
        explorer.exe $exe
        if ($wasRunning) { Write-Host 'macaroni was restarted; your session is restored.' }
    } finally {
        Remove-Item $temp -Recurse -Force -ErrorAction SilentlyContinue
    }
}

if ($env:MACARONI_SOCKET -and -not $env:MACARONI_INSTALL_DETACHED) {
    # Inside a macaroni terminal, closing the app would end this script with it, so the
    # install runs in a console of its own.
    $file = Join-Path ([IO.Path]::GetTempPath()) 'macaroni-install.ps1'
    Set-Content $file $install.ToString() -Encoding UTF8
    $env:MACARONI_INSTALL_DETACHED = '1'
    Start-Process powershell -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-NoExit', '-File', "`"$file`""
    Write-Host 'Installing in a new window, since this terminal closes with macaroni.'
} else {
    & $install
}
