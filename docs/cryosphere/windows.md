# Windows preview build

The pre-release is an unsigned x64 development build with no installer. It uses the regular desktop application, without the UI inspector feature. Keep the executable named **Cryosphere.exe** to opt into the theme for a fresh Windows profile. The normal preview profile is shared with Vibex Preview. Existing choices and onboarding are preserved.

## Local tools

The preview used the x86_64-pc-windows-gnu Rust 1.100.0 toolchain, MinGW-w64 UCRT GCC 16.2, Git, CMake, mingw32-make, the normal Vibex frontend build prerequisites and Windows 11. Keep the project lock file. The small [shader compiler](compile-hlsl.cpp) calls the Windows Direct3D compiler for the subset of FXC flags used by the pinned GPUI version. It is only needed at build time. The regular Microsoft toolchain can use its SDK compiler instead.

From the repository root, with the GNU toolchain first on the process PATH, use PowerShell 7. Select a short writable directory for build intermediates. The example uses a temporary build directory. No system-wide toolchain settings are changed.

```powershell
$ErrorActionPreference = 'Stop'
$base = Join-Path $env:TEMP 'cs-win'
New-Item -ItemType Directory -Force -Path $base | Out-Null
$env:CRYOSPHERE_PREVIEW = '1'
$env:CARGO_TARGET_DIR = "$base\b"
$env:CARGO_PROFILE_DEV_DEBUG = '0'
$env:CARGO_INCREMENTAL = '0'
$env:CARGO_BUILD_JOBS = '4'
$env:CMAKE_GENERATOR = 'MinGW Makefiles'
$env:GPUI_FXC_PATH = "$base\compile-hlsl.exe"
$env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER = (Get-Command gcc.exe).Source
$env:CFLAGS_x86_64_pc_windows_gnu = '-D_WIN32_WINNT=0x0A00'
g++.exe -std=c++17 -O2 -municode -static -o $env:GPUI_FXC_PATH docs/cryosphere/compile-hlsl.cpp -ld3dcompiler
if ($LASTEXITCODE -ne 0) { throw 'Shader helper build failed' }
```

This GCC installation normally adds a fallback application manifest. GPUI supplies the application's own manifest. Remove the fallback only for the final link using a local specs override. Leave the installed compiler and GPUI unchanged. If your compiler does not add this fallback, omit the specs override. Use the GNU objcopy tool to remove symbols and set the GUI subsystem for the packaged file.

```powershell
$specs = (gcc.exe -dumpspecs) -join "`n"
$end = [regex]::Match($specs, '(?m)^\*endfile:\n[^\n]+').Value
$fallback = '%{!shared:%:if-exists(default-manifest.o%s)}'
if (!$end.Contains($fallback)) { throw 'Check this compiler’s endfile specs before continuing' }
$specPath = "$base\preview.specs"
[IO.File]::WriteAllText($specPath, $end.Replace($fallback,'') + "`n`n", [Text.Encoding]::ASCII)
cargo.exe rustc --locked -p vibex-desktop --bin vibex-desktop --config 'profile.dev.package."*".opt-level=0' -- -C "link-arg=-specs=$specPath" -C link-arg=-mwindows -C link-arg=-s
if ($LASTEXITCODE -ne 0) { throw 'Desktop build failed' }
objcopy.exe --strip-all --subsystem windows "$base\b\debug\vibex-desktop.exe" "$base\Cryosphere.exe"
if ($LASTEXITCODE -ne 0) { throw 'Packaging failed' }
Get-FileHash "$base\Cryosphere.exe"
```

## Verification

The packaged binary was launched with a disposable database, fake agent and the built-in line-oriented UI driver. The first reported state had Cryosphere selected at 1280 × 820. At 1024 × 720 Settings opened, closed and the app switched to Vibex dark and back. It exited successfully. The PE header indicated x64 Windows GUI. The resource section contained one GPUI manifest with PerMonitorV2, asInvoker and uiAccess disabled. The executable hash after opening the ZIP matched the tested file.

These checks do not cover an OS-level installation, paid accounts, provider sign-in, all display configurations, or optional third-party tools. The package does not include an AI model or the test profile.
