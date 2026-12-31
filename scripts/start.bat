@echo off
setlocal
cd /d "%~dp0" || exit /b 1
if not exist "config.toml" (
  copy /-Y "config.example.toml" "config.toml" || (pause & exit /b 1)
)
start "" "%~dp0sichen.exe" tray
