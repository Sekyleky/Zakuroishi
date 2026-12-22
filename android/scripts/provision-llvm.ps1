param([Parameter(Mandatory)][string]$CacheDirectory)
$ErrorActionPreference = 'Stop'
$name = 'llvm-18.1.8-android.tar.zst'
$assetHash = '4231ACF7DA2A290502CF2296F16FB27BB45531BE0F692C9A91536A595B6B0116'
$asset = Join-Path $CacheDirectory $name
if ((Test-Path -LiteralPath $asset) -and (Get-FileHash $asset).Hash -eq $assetHash) { return $asset }
New-Item -ItemType Directory -Force $CacheDirectory | Out-Null
$work = Join-Path $CacheDirectory ([guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory $work | Out-Null
try {
    $apk = Join-Path $work 'pocket-native.apk'
    Invoke-WebRequest 'https://github.com/whovian64/pocket-native/releases/download/v0.7.1/pocket-native.apk' -OutFile $apk
    if ((Get-FileHash $apk).Hash -ne '73DEF4DF0766AC402C75CDEA2F16305421B3BDE6C1B99E08C01DB75480BFCA7B') { throw 'Pocket Native APK checksum mismatch' }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($apk)
    $packed = Join-Path $work $name
    try { [IO.Compression.ZipFileExtensions]::ExtractToFile($zip.GetEntry("assets/$name"), $packed) }
    finally { $zip.Dispose() }
    if ((Get-FileHash $packed).Hash -ne $assetHash) { throw 'LLVM archive checksum mismatch' }
    Move-Item -LiteralPath $packed -Destination $asset -Force
} finally { Remove-Item -LiteralPath $work -Recurse -Force }
return $asset
