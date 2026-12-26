$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path "$PSScriptRoot\..\..").Path
$SdkRoot = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } elseif ($env:ANDROID_SDK_ROOT) { $env:ANDROID_SDK_ROOT } else { Join-Path $env:LOCALAPPDATA "Android\Sdk" }
$NdkDir = if ($env:ANDROID_NDK_HOME) {
    $env:ANDROID_NDK_HOME
} else {
    $Latest = Get-ChildItem (Join-Path $SdkRoot "ndk") -Directory | Sort-Object Name -Descending | Select-Object -First 1
    if (-not $Latest) { throw "No Android NDK found under $SdkRoot\ndk" }
    $Latest.FullName
}

$ToolchainBin = Join-Path $NdkDir "toolchains\llvm\prebuilt\windows-x86_64\bin"
if (-not (Test-Path $ToolchainBin)) { throw "NDK toolchain bin not found at $ToolchainBin" }

$env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = Join-Path $ToolchainBin "aarch64-linux-android26-clang.cmd"
$env:CC_aarch64_linux_android = Join-Path $ToolchainBin "aarch64-linux-android26-clang.cmd"
$env:AR_aarch64_linux_android = Join-Path $ToolchainBin "llvm-ar.exe"

$env:CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER = Join-Path $ToolchainBin "x86_64-linux-android26-clang.cmd"
$env:CC_x86_64_linux_android = Join-Path $ToolchainBin "x86_64-linux-android26-clang.cmd"
$env:AR_x86_64_linux_android = Join-Path $ToolchainBin "llvm-ar.exe"

# Ensure clang/ar are also discoverable for C/CMake sub-builds (aws-lc-sys, ring, blake3)
$env:PATH = "$ToolchainBin;$env:PATH"

Push-Location $RepoRoot
try {
    Write-Host "Building libquicshare_ffi.so for arm64-v8a (aarch64-linux-android)..."
    cargo build --release --offline -p quicshare-ffi --target aarch64-linux-android
    if ($LASTEXITCODE -ne 0) { throw "arm64-v8a build failed (exit $LASTEXITCODE)" }

    Write-Host "Building libquicshare_ffi.so for x86_64 (x86_64-linux-android)..."
    cargo build --release --offline -p quicshare-ffi --target x86_64-linux-android
    if ($LASTEXITCODE -ne 0) { throw "x86_64 build failed (exit $LASTEXITCODE)" }

    $ArmOut = Join-Path $RepoRoot "apps\android\app\src\main\jniLibs\arm64-v8a"
    $X86Out = Join-Path $RepoRoot "apps\android\app\src\main\jniLibs\x86_64"
    New-Item -ItemType Directory -Force -Path $ArmOut, $X86Out | Out-Null

    Copy-Item (Join-Path $RepoRoot "target\aarch64-linux-android\release\libquicshare_ffi.so") (Join-Path $ArmOut "libquicshare_ffi.so") -Force
    Copy-Item (Join-Path $RepoRoot "target\x86_64-linux-android\release\libquicshare_ffi.so") (Join-Path $X86Out "libquicshare_ffi.so") -Force

    $KotlinOut = Join-Path $RepoRoot "apps\android\app\src\main\java"
    New-Item -ItemType Directory -Force -Path $KotlinOut | Out-Null

    Write-Host "Generating Kotlin UniFFI bindings..."
    cargo run --offline -p quicshare-ffi --features bindgen-cli --bin uniffi-bindgen -- `
        generate `
        --library (Join-Path $ArmOut "libquicshare_ffi.so") `
        --language kotlin `
        --out-dir $KotlinOut
    if ($LASTEXITCODE -ne 0) { throw "uniffi-bindgen failed (exit $LASTEXITCODE)" }

    Write-Host "Done: .so libraries and Kotlin bindings generated."
} finally {
    Pop-Location
}
