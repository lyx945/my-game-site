@echo off
chcp 65001 >nul
setlocal
set "DEST=%ProgramFiles%\ClassRecorder"
if not exist "%DEST%" mkdir "%DEST%" 2>nul
if not exist "%DEST%" set "DEST=%USERPROFILE%\ClassRecorder"
if not exist "%DEST%" mkdir "%DEST%" 2>nul
copy /Y "%~dp0class-recorder.exe" "%DEST%\class-recorder.exe" >nul
copy /Y "%~dp0ffmpeg.exe" "%DEST%\ffmpeg.exe" >nul
copy /Y "%~dp0sherpa-onnx-c-api.dll" "%DEST%\" >nul 2>nul
copy /Y "%~dp0onnxruntime.dll" "%DEST%\" >nul 2>nul
copy /Y "%~dp0onnxruntime_providers_shared.dll" "%DEST%\" >nul 2>nul
if exist "%~dp0kws" xcopy /E /I /Y "%~dp0kws" "%DEST%\kws" >nul 2>nul
if not exist "%APPDATA%\ClassRecorder" mkdir "%APPDATA%\ClassRecorder" 2>nul
powershell.exe -NoProfile -Command "$s=New-Object -ComObject WScript.Shell; $sc=$s.CreateShortcut([Environment]::GetFolderPath('Startup')+'\ClassRecorder.lnk'); $sc.TargetPath='%DEST%\class-recorder.exe'; $sc.WorkingDirectory='%DEST%'; $sc.Save()" >nul 2>&1
start "" "%DEST%\class-recorder.exe"
endlocal
exit /b 0
