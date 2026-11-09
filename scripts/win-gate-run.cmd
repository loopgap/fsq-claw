@echo off
rem win-gate-run.cmd - deterministic Windows gate runner for fsq-claw
rem Root cause notes (keep ASCII only: cmd.exe parses batch files as GBK and
rem UTF-8 comments can corrupt line breaks):
rem 1. VS 2026 Community lives on D: and is NOT registered with vswhere, so
rem    rustc cannot auto-detect MSVC. We set PATH/LIB/INCLUDE explicitly.
rem 2. Git Bash ships GNU coreutils "link.exe" which shadows MSVC link when
rem    PATH is not prepared. We prepend the MSVC bin dir and verify that the
rem    FIRST link.exe resolved by "where" is the MSVC one.
rem Usage: cmd /c scripts\win-gate-run.cmd
setlocal
set "MSVC_ROOT=D:\Program Files\Microsoft Visual Studio\18\Community\VC\Tools\MSVC\14.51.36231"
set "SDK_ROOT=C:\Program Files (x86)\Windows Kits\10"
set "SDK_VER=10.0.26100.0"
set "PATH=%MSVC_ROOT%\bin\Hostx64\x64;%SDK_ROOT%\bin\%SDK_VER%\x64;%PATH%"
set "LIB=%MSVC_ROOT%\lib\x64;%SDK_ROOT%\Lib\%SDK_VER%\um\x64;%SDK_ROOT%\Lib\%SDK_VER%\ucrt\x64"
set "INCLUDE=%MSVC_ROOT%\include;%SDK_ROOT%\Include\%SDK_VER%\um;%SDK_ROOT%\Include\%SDK_VER%\ucrt;%SDK_ROOT%\Include\%SDK_VER%\shared;%SDK_ROOT%\Include\%SDK_VER%\winrt"
set "FIRST_LINK="
for /f "delims=" %%i in ('where link.exe 2^>nul') do (
  if not defined FIRST_LINK set "FIRST_LINK=%%i"
)
echo %FIRST_LINK% | findstr /C:"MSVC" >nul || (echo ===NO_MSVC_LINK_FIRST=== & exit /b 99)
cd /d D:\Destop\test\fsq-claw
set GATE_FAIL=0
echo ===FMT===
cargo fmt --all -- --check
set FMT_EXIT=%ERRORLEVEL%
echo FMT_EXIT=%FMT_EXIT%
if not "%FMT_EXIT%"=="0" set GATE_FAIL=1
echo ===BUILD===
cargo test --locked --offline --workspace --no-run
set BUILD_EXIT=%ERRORLEVEL%
echo BUILD_EXIT=%BUILD_EXIT%
if not "%BUILD_EXIT%"=="0" set GATE_FAIL=1
echo ===TARGETED===
cargo test --locked --offline -p claw-runtime --lib facade::configured_model_tests -- --test-threads=1
set TARGETED_EXIT=%ERRORLEVEL%
echo TARGETED_EXIT=%TARGETED_EXIT%
if not "%TARGETED_EXIT%"=="0" set GATE_FAIL=1
echo ===FULL===
cargo test --locked --offline --workspace
set FULL_EXIT=%ERRORLEVEL%
echo FULL_EXIT=%FULL_EXIT%
if not "%FULL_EXIT%"=="0" set GATE_FAIL=1
echo ===CHECKALL===
cargo check --locked --workspace --all-targets
set CHECK_EXIT=%ERRORLEVEL%
echo CHECK_EXIT=%CHECK_EXIT%
if not "%CHECK_EXIT%"=="0" set GATE_FAIL=1
echo ===GATE_RESULT===
echo GATE_FAIL=%GATE_FAIL%
exit /b %GATE_FAIL%
