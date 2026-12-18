@echo off
rem Builds the bridge bitstreams with Vivado 2026.1.
rem   build_all.bat          all variants (+ .xpr projects for inspection)
rem   build_all.bat rcx      one variant
rem Vivado is taken from PATH, from VIVADO_DIR (folder containing settings64.bat)
rem or from the usual installation folders.
setlocal
cd /d "%~dp0"

where vivado >nul 2>nul && goto :build

set "SETTINGS="
if defined VIVADO_DIR if exist "%VIVADO_DIR%\settings64.bat" set "SETTINGS=%VIVADO_DIR%\settings64.bat"
for %%D in (C D E) do (
  if not defined SETTINGS if exist "%%D:\AMDDesignTools\2026.1\Vivado\settings64.bat" set "SETTINGS=%%D:\AMDDesignTools\2026.1\Vivado\settings64.bat"
  if not defined SETTINGS if exist "%%D:\Xilinx\2026.1\Vivado\settings64.bat" set "SETTINGS=%%D:\Xilinx\2026.1\Vivado\settings64.bat"
  if not defined SETTINGS if exist "%%D:\Xilinx\Vivado\2026.1\settings64.bat" set "SETTINGS=%%D:\Xilinx\Vivado\2026.1\settings64.bat"
  if not defined SETTINGS if exist "%%D:\AMD\2026.1\Vivado\settings64.bat" set "SETTINGS=%%D:\AMD\2026.1\Vivado\settings64.bat"
)
if not defined SETTINGS (
  echo Vivado 2026.1 not found. Set VIVADO_DIR to the folder with settings64.bat, e.g.
  echo   set VIVADO_DIR=C:\AMDDesignTools\2026.1\Vivado
  echo and run build_all.bat again from the same window.
  pause
  exit /b 1
)
echo Using %SETTINGS%
call "%SETTINGS%"

:build
if "%~1"=="" (
  call vivado -mode batch -nojournal -log vivado.log -source build.tcl -tclargs all project
) else (
  call vivado -mode batch -nojournal -log vivado.log -source build.tcl -tclargs %1
)
pause
