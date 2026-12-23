@echo off
setlocal
pushd "%~dp0" || exit /b 1
cargo build --release
set "BUILD_STATUS=%ERRORLEVEL%"
popd
exit /b %BUILD_STATUS%
