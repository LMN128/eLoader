@echo off
rem Builds all bridge bitstreams. Requires Vivado 2026.1 in PATH
rem (or run settings64.bat from the Vivado installation first).
cd /d "%~dp0"
call vivado -mode batch -nojournal -log vivado.log -source build.tcl -tclargs all project
pause
