# Installs hsn, the Hesson command, on Windows:
#
#   irm https://clayhill.github.io/hesson/install.ps1 | iex
#
# It goes to .hesson\bin in your home directory, which is added to your PATH. Set
# $env:HESSON_HOME for another directory, or $env:HESSON_VERSION for another version.
& {
  $ErrorActionPreference = 'Stop'
  $ProgressPreference = 'SilentlyContinue'
  [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

  $root = if ($env:HESSON_HOME) { $env:HESSON_HOME } else { Join-Path $HOME '.hesson' }
  $site = if ($env:HESSON_RELEASES) { $env:HESSON_RELEASES } else { 'https://github.com/clayhill/hesson/releases' }
  $from = if ($env:HESSON_VERSION) { "$site/download/$env:HESSON_VERSION" } else { "$site/latest/download" }
  $file = 'hsn-x86_64-pc-windows-msvc.zip'
  $bin = Join-Path $root 'bin'
  $tmp = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid())
  New-Item -ItemType Directory $tmp | Out-Null
  try {
    Write-Host "Downloading $from/$file"
    Invoke-WebRequest -UseBasicParsing "$from/$file" -OutFile "$tmp\$file"
    Invoke-WebRequest -UseBasicParsing "$from/SHA256SUMS" -OutFile "$tmp\SHA256SUMS"
    $line = Get-Content "$tmp\SHA256SUMS" | Where-Object { ($_ -split '\s+\*?')[1] -eq $file }
    $want = if ($line) { ($line -split '\s+')[0] } else { '' }
    $got = (Get-FileHash "$tmp\$file" -Algorithm SHA256).Hash
    if ($got -ne $want) { throw "the download is damaged: its checksum is $got and should be $want" }
    Expand-Archive "$tmp\$file" -DestinationPath $tmp
    New-Item -ItemType Directory -Force $bin | Out-Null
    Copy-Item "$tmp\hsn.exe" "$bin\hsn.exe" -Force
  } finally {
    Remove-Item -Recurse -Force $tmp
  }
  Write-Host "Installed $(& "$bin\hsn.exe" --version) in $bin"

  $path = [Environment]::GetEnvironmentVariable('Path', 'User')
  if (($path -split ';') -notcontains $bin) {
    [Environment]::SetEnvironmentVariable('Path', "$bin;$path", 'User')
    Write-Host 'Added it to your PATH. Terminals that you open from now on will find it.'
  }
  $env:Path = "$bin;$env:Path"
  & "$bin\hsn.exe" setup
}
