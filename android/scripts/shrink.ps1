# R8 as the release does it: shrinks classes.jar into <Output>/classes.dex and fails if a class or method the native
# libraries look up by name did not survive. build-windows.ps1 runs it for every release; a QA build that must match
# a release runs it too.
param(
    [Parameter(Mandatory)][string]$Manifest,
    [Parameter(Mandatory)][string]$ClassesJar,
    [Parameter(Mandatory)][string]$AndroidJar,
    [Parameter(Mandatory)][string]$BuildTools,
    [Parameter(Mandatory)][string]$JavaHome,
    [Parameter(Mandatory)][string]$Output,
    [Parameter(Mandatory)][string]$Map
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot/../..").Path
$app = "$repo/android/app/src/main/java/io/github/zakuro/android"

# names used from outside stay: manifest classes, native methods, and every method whose name is a string in the Rust bridges
function Get-RustText([string]$folder) { (Get-ChildItem "$repo/$folder" -Filter '*.rs' -Recurse | ForEach-Object { Get-Content -Raw -LiteralPath $_.FullName }) -join "`n" }
$engines = @{ Game = (Get-RustText 'crates/zakuro-android/src'); LowPowerGame = (Get-RustText 'lowpower/android/src') }
$native = [regex]::Matches($engines.Game, '"([a-z]\w+)"') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique
$java = Get-Content -Raw -LiteralPath "$app/Game.java"
$called = @($native | Where-Object { $java -match "\b$_\s*\(" })
$called = @($called + 'clipState' + 'gameDrawn' + 'videoState' | Sort-Object -Unique)   # the native side looks them up by name
if ($called -notcontains 'prepareSaves') { throw 'No native-called Game methods found for the R8 rules' }
$components = @([regex]::Matches((Get-Content -Raw -LiteralPath $Manifest), '<(?:activity|service|receiver|provider)\s[^>]*?android:name="(?:\.|io\.github\.zakuro\.android\.)(\w+)"') | ForEach-Object { $_.Groups[1].Value })
$rules = @($components | ForEach-Object { "-keep class io.github.zakuro.android.$_ { <init>(); }" }) +
    '-keepclasseswithmembers,includedescriptorclasses class * { native <methods>; }' +
    "-keepclassmembers class io.github.zakuro.android.Game { $(($called | ForEach-Object { "*** $_(...);" }) -join ' ') }" +
    '-keepclassmembers class io.github.zakuro.android.LowPowerGame { *** finishWith(...); *** refreshAt(...); *** keepScreenOn(...); }' +
    '-keepclassmembers class io.github.zakuro.android.LowPowerScreen { *** show(...); }' +
    '-keep class io.github.zakuro.android.SaveSafety { *** beforeNormalGame(...); }' +
    '-keepattributes LineNumberTable' + '-renamesourcefileattribute' + "-repackageclasses ''" + '-allowaccessmodification'
New-Item -ItemType Directory -Force $Output | Out-Null
Set-Content -LiteralPath "$Output/r8.pro" -Value $rules -Encoding utf8NoBOM
& "$JavaHome/bin/java.exe" -cp "$BuildTools/lib/d8.jar" com.android.tools.r8.R8 --release --min-api 30 --lib $AndroidJar --pg-conf "$Output/r8.pro" --pg-map-output $Map --output $Output $ClassesJar
if ($LASTEXITCODE -ne 0) { throw 'R8 failed' }

$kept = @{}; $class = $null
$dump = & "$BuildTools/dexdump.exe" "$Output/classes.dex"
if ($LASTEXITCODE -ne 0) { throw 'Cannot read the shrunk dex' }
foreach ($line in $dump) {
    if ($line -match "Class descriptor\s+: 'Lio/github/zakuro/android/([\w$]+);'") { $class = $Matches[1]; $kept[$class] = @{} }
    elseif ($line -match 'Class descriptor') { $class = $null }
    elseif ($class -and $line -match "^\s+name\s+: '(\w+)'") { $kept[$class][$Matches[1]] = $true }
}
if (!$kept.Count) { throw 'No app classes in the shrunk dex' }
$missing = @()
foreach ($engine in $engines.GetEnumerator()) {
    $loaded = @([regex]::Matches($engine.Value, '"io\.github\.zakuro\.android\.(\w+)"') | ForEach-Object { $_.Groups[1].Value })
    $strings = @([regex]::Matches($engine.Value, '"([a-z]\w+)"') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
    foreach ($name in @($engine.Key) + $loaded | Sort-Object -Unique) {
        if (!$kept.ContainsKey($name)) { $missing += $name; continue }
        $source = Get-Content -Raw -LiteralPath "$app/$name.java"
        $declared = @($strings | Where-Object { $source -cmatch "\b(?:void|boolean|int|long|float|double|String|[A-Z]\w*)(?:\[\])*\s+$_\s*\(" })
        $missing += @($declared | Where-Object { !$kept[$name].ContainsKey($_) } | ForEach-Object { "$name.$_" })
        "$name`: $($declared -join ' ')"
    }
}
if ($missing) { throw "R8 removed or renamed what native code looks up: $($missing -join ', '). Add a keep rule in android/scripts/shrink.ps1." }
"Shrunk: every name native code looks up is there."
