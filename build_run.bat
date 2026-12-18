@echo off
setlocal
pushd "%~dp0"

set "PROFILE=debug"
set "CARGO_FLAGS="

if /I "%~1"=="release" (
    set "PROFILE=release"
    set "CARGO_FLAGS=--release"
)

echo [1/2] Compilando Entorno Virtual de Archivos (%PROFILE%)...
cargo build %CARGO_FLAGS%
if errorlevel 1 (
    echo.
    echo [ERROR] La compilacion fallo. Revisa los mensajes anteriores.
    popd
    pause
    exit /b 1
)

set "EXE_PATH=%~dp0target\%PROFILE%\entorno-virtual-archivos.exe"
if not exist "%EXE_PATH%" (
    echo.
    echo [ERROR] No se encontro el ejecutable en: "%EXE_PATH%"
    popd
    pause
    exit /b 1
)

echo [2/2] Iniciando la aplicacion...
start "" "%EXE_PATH%"

popd
endlocal
exit /b 0
