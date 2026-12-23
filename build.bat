@echo off
chcp 65001 >nul
cd /d "%~dp0"
if not exist mx10.py (
    echo Положите mx10.py в эту папку: %~dp0
    pause & exit /b 1
)
py -3 -m pip install bleak pillow || python -m pip install bleak pillow || goto fail
cargo build --release || goto fail
copy /y target\release\mx10-gui.exe mx10-gui.exe >nul || goto fail
start "" mx10-gui.exe
exit /b 0

:fail
echo.
echo Сборка не удалась. Пришлите текст ошибки выше.
pause
exit /b 1
