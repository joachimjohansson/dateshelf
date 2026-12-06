# Downloads the current Windows ExifTool (version from exiftool.org, file from SourceForge) into the folder given as argument.
# Used by the Dateshelf installer; exit code 0 = ok, anything else = failed.
param([Parameter(Mandatory = $true)][string]$Target)
$ErrorActionPreference = 'Stop'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
try {
    $version = (Invoke-WebRequest -UseBasicParsing 'https://exiftool.org/ver.txt').Content.Trim()
    if ($version -notmatch '^\d+\.\d+$') { throw "Unexpected version string: $version" }
    $work = Join-Path ([IO.Path]::GetTempPath()) ('dateshelf-exiftool-' + [guid]::NewGuid())
    New-Item -ItemType Directory -Path $work | Out-Null
    $zip = Join-Path $work 'exiftool.zip'
    Invoke-WebRequest -UseBasicParsing "https://sourceforge.net/projects/exiftool/files/exiftool-${version}_64.zip/download" -UserAgent 'curl/8.0' -OutFile $zip
    Expand-Archive -Path $zip -DestinationPath $work
    $root = Get-ChildItem $work -Directory | Select-Object -First 1
    $exe = Get-ChildItem $root.FullName -Filter 'exiftool*.exe' | Select-Object -First 1
    if (-not $exe -or -not (Test-Path (Join-Path $root.FullName 'exiftool_files'))) { throw 'Unexpected ExifTool archive layout.' }
    New-Item -ItemType Directory -Force -Path $Target | Out-Null
    Copy-Item (Join-Path $root.FullName 'exiftool_files') $Target -Recurse -Force
    Copy-Item $exe.FullName (Join-Path $Target 'exiftool.exe') -Force
    Remove-Item $work -Recurse -Force
} catch {
    Write-Error $_
    exit 1
}
