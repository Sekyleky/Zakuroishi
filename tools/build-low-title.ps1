# Builds a game's code for low-performance mode with Pocket Native's recompiler: ARM64 written directly, C for the rest.
#   pwsh tools/build-low-title.ps1 <decrypted-rom> <new-output-directory> [ndk-directory]
param([Parameter(Mandatory)][string]$Rom, [Parameter(Mandatory)][string]$Out, [string]$Ndk = "$PSScriptRoot/../build/toolchain/android-ndk-r27c")
$ErrorActionPreference = 'Stop'
$Rom = (Resolve-Path -LiteralPath $Rom).Path
$folder = if ($IsMacOS) { 'darwin-x86_64' } elseif ($IsLinux) { 'linux-x86_64' } else { 'windows-x86_64' }
$exe = if ($folder -eq 'windows-x86_64') { '.exe' } else { '' }
$clang = (Resolve-Path -LiteralPath "$Ndk/toolchains/llvm/prebuilt/$folder/bin/clang$exe").Path
if (Test-Path -LiteralPath $Out) { throw "Choose an output folder that does not exist: $Out" }
$Out = (New-Item -ItemType Directory $Out).FullName
$names = 'CC','RECOMP_A64','RECOMP_TARGET','RECOMP_CFLAGS'
$before = @{}; foreach ($name in $names) { $before[$name] = [Environment]::GetEnvironmentVariable($name) }
try {
    # cargo builds the tool first, with this machine's own compiler
    & cargo +1.95.0 build --release --locked --manifest-path "$PSScriptRoot/../lowpower/Cargo.toml" -p recomp3ds --bin 3dsrecomp
    if ($LASTEXITCODE) { throw 'The recompiler did not build' }
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "$PSScriptRoot/../lowpower/target" }
    $env:CC = $clang; $env:RECOMP_A64 = '1'; $env:RECOMP_TARGET = 'aarch64-linux-android30'
    $env:RECOMP_CFLAGS = '-DRECOMP_FASTMEM'
    & "$target/release/3dsrecomp$exe" build $Rom "$Out/generated"
    if ($LASTEXITCODE) { throw 'The game did not build' }
    $made = @(Get-ChildItem "$Out/generated" -File | Where-Object { $_.Name -match '^[0-9A-F]{16}\.so$' })
    if ($made.Count -ne 1) { throw 'No game code was written' }
    Copy-Item -LiteralPath $made[0].FullName -Destination "$Out/title.so"
    Write-Host "Game code: $Out/title.so"
    Write-Host "In Zakuroishi: game settings > Add or replace native game code, then turn on Low-performance mode."
} finally { foreach ($name in $names) { [Environment]::SetEnvironmentVariable($name, $before[$name]) } }
