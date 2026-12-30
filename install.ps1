# Imbo installer for Windows 10 and 11: irm https://imbo.dev/install.ps1 | iex
# Downloads the Imbo programs for this computer, checks them, puts them in
# %USERPROFILE%\.local\bin, adds that to your PATH and runs `imbo setup`.
# Arguments go to setup:
#   $env:IMBO_SETUP_ARGS = '--server https://imbo.example.com'; irm https://imbo.dev/install.ps1 | iex
# Don't pass them through `[scriptblock]::Create((irm ...))`: Windows Defender
# takes downloaded script blocks for VirTool:PowerShell/MaleficAms.
# Only plain ASCII here: Windows PowerShell takes a download for Latin-1.
$setup = if ($args) { $args } else { @($env:IMBO_SETUP_ARGS -split ' ' | Where-Object { $_ }) }
& {
  $ErrorActionPreference = 'Stop'
  $PSNativeCommandUseErrorActionPreference = $false
  $base = if ($env:IMBO_DOWNLOAD_BASE) { $env:IMBO_DOWNLOAD_BASE } else { 'https://github.com/imbo-dev/imbo/releases/latest/download' }
  $bin = if ($env:IMBO_BIN_DIR) { $env:IMBO_BIN_DIR } else { Join-Path $env:USERPROFILE '.local\bin' }
  # Windows' own: others by these names may come first in PATH.
  $curl = Join-Path $env:SystemRoot 'System32\curl.exe'
  $tar = Join-Path $env:SystemRoot 'System32\tar.exe'

  function Ok($text) { Write-Host ([char]0x2713) -ForegroundColor Green -NoNewline; Write-Host " $text" }
  function Dim($text) { Write-Host $text -ForegroundColor DarkGray }

  # A download that breaks off goes on from there, and is given up when 3 more
  # tries, 2 to 10 seconds apart, bring nothing new: connections to GitHub
  # sometimes drop mid-way, or for a while.
  function Fetch($url, $file) {
    # curl doesn't go by the proxy set in Windows itself.
    $proxy = [Net.WebRequest]::GetSystemWebProxy().GetProxy($url)
    $via = if ($proxy -and $proxy.AbsoluteUri -ne ([Uri]$url).AbsoluteUri) { '-x', $proxy.AbsoluteUri }
    $tried = 0; $most = 0
    while ($true) {
      & $curl -fL '-#' @via -C - -o $file $url
      $code = $LASTEXITCODE
      if ($code -eq 0) { return }
      if ($code -eq 23) { throw "the disk is full: couldn't write $file" }
      $have = if (Test-Path -LiteralPath $file) { (Get-Item -LiteralPath $file).Length } else { 0 }
      if ($have -gt $most) { $most = $have; $tried = 0 }
      elseif ($have -gt 0 -and $code -in 22, 33, 36) {
        # The server can't go on from there.
        Remove-Item -LiteralPath $file
        continue
      }
      if ($tried -eq 3) { throw "download failed: $url" }
      Start-Sleep -Seconds (2, 5, 10)[$tried]
      $tried++
    }
  }

  $tmp = Join-Path ([IO.Path]::GetTempPath()) "imbo-install.$([guid]::NewGuid().ToString('N'))"
  $new = Join-Path $bin ".imbo-update-$([guid]::NewGuid().ToString('N')).new"
  try {
    Write-Host 'imbo ' -NoNewline; Dim 'installer'
    Write-Host 'Windows preview: not tried yet on Windows 10.'
    # What the computer is, not what this PowerShell was built for.
    $chip = (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment').PROCESSOR_ARCHITECTURE
    $arch = switch ($chip) { 'AMD64' { 'x86_64' } 'ARM64' { 'aarch64' } default { throw "Imbo doesn't run on this computer ($chip)" } }
    if (-not ((Test-Path $curl) -and (Test-Path $tar))) { throw 'Imbo needs Windows 10 version 1809 or newer' }
    Ok "platform windows-$arch"

    $pkg = "imbo-windows-$arch.tar.gz"
    $null = New-Item -ItemType Directory $tmp
    Dim "downloading $base/$pkg"
    foreach ($round in 1, 2) {
      Fetch "$base/$pkg" "$tmp\$pkg"
      Fetch "$base/checksums.txt" "$tmp\checksums.txt"
      $line = Get-Content "$tmp\checksums.txt" | Where-Object { $_.EndsWith(" $pkg") } | Select-Object -First 1
      if (-not $line) { throw "checksum mismatch: $pkg is not listed in checksums.txt" }
      $want = $line.Split(' ')[0]
      $got = (Get-FileHash "$tmp\$pkg" -Algorithm SHA256).Hash
      if ($want -eq $got) { break }
      if ($round -eq 2) { throw "checksum mismatch for $pkg (expected $want, got $got); nothing was installed" }
      # Once more, all of it: a newer version may have come out between two
      # parts of the download.
      Remove-Item "$tmp\$pkg", "$tmp\checksums.txt"
    }
    Ok 'checksum ok'

    # Tried before they replace ones that work, and next to them: the folder for
    # temporary files may let nothing run.
    $null = New-Item -ItemType Directory -Force "$new\alone"
    & $tar -xzf "$tmp\$pkg" -C $new
    if ($LASTEXITCODE -ne 0) { throw 'the package could not be unpacked' }
    # With no imbo.exe next to it, this one ends at once.
    Move-Item -LiteralPath "$new\imbo-background.exe" "$new\alone"
    # Smart App Control and some antivirus programs let no program run that
    # they don't know, and look at each by itself. Smart App Control says 4551,
    # or one of the others when it asked how well known the program is.
    try {
      $program = 'imbo.exe'
      $version = & "$new\$program" --version
      $code = $LASTEXITCODE
      $program = 'imbo-background.exe'
      & "$new\alone\$program" | Out-Null
    } catch {
      $why = $_.Exception
      while ($why -and $why -isnot [ComponentModel.Win32Exception]) { $why = $why.InnerException }
      if ($why -and $why.NativeErrorCode -in 4551, 4556, 4557, 4558, 4559, 4580, 4581) {
        throw "Smart App Control in Windows blocked $program. Downloading it again won't help."
      }
      throw "Windows didn't let $program run: $_"
    }
    if ($code -ne 0) { throw "imbo.exe doesn't run on this computer (exit code $code)" }
    Move-Item -LiteralPath "$new\alone\imbo-background.exe" $new
    foreach ($program in 'imbo-background.exe', 'imbo.exe') {
      $target = Join-Path $bin $program
      # A program that runs can't be replaced, but it can be renamed. Imbo
      # clears these away.
      if (Test-Path -LiteralPath $target) {
        Rename-Item -LiteralPath $target ".imbo-update-$([guid]::NewGuid().ToString('N')).old"
      }
      Move-Item -LiteralPath "$new\$program" $target
    }
    $imbo = Join-Path $bin 'imbo.exe'
    Ok "installed $imbo ($version)"

    # Read and written as it is: other entries may name variables.
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    $path = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
    $known = $path.Split(';') | ForEach-Object { [Environment]::ExpandEnvironmentVariables($_).TrimEnd('\') }
    if ($known -notcontains $bin.TrimEnd('\')) {
      $key.SetValue('Path', (@($path.TrimEnd(';'), $bin) -ne '' -join ';'), 'ExpandString')
      # Tells open programs that the environment changed.
      [Environment]::SetEnvironmentVariable('IMBO_INSTALL', $null, 'User')
      Ok "added $bin to your PATH; terminals that are open now don't have it yet"
    }
    $key.Close()
    if ($env:Path.Split(';') -notcontains $bin) { $env:Path += ";$bin" }
  } catch {
    Write-Host ([char]0x2717) -ForegroundColor Red -NoNewline; Write-Host " $_"
    return
  } finally {
    Remove-Item -Recurse -Force $tmp, $new -ErrorAction SilentlyContinue
  }

  Write-Host ''
  if ([Console]::IsInputRedirected) {
    Write-Host 'Next: run `imbo setup` in a terminal to sign in and connect your AI coding tools.'
  } else {
    & $imbo setup @setup
  }
}
