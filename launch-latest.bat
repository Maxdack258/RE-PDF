@echo off
setlocal
set "ROOT=%~dp0"
set "EXE=%ROOT%target\release\re-pdf.exe"
set "DLL=%ROOT%target\release\pdfium.dll"
set "VENDOR_DLL=%ROOT%vendor\pdfium\pdfium.dll"

if not exist "%EXE%" (
    echo [RE PDF] Release executable not found at:
    echo   %EXE%
    echo Run "cargo build --release --workspace" first.
    pause
    exit /b 1
)

if not exist "%DLL%" if exist "%VENDOR_DLL%" (
    copy /Y "%VENDOR_DLL%" "%DLL%" >nul
)

start "" /D "%ROOT%target\release" "%EXE%" %*
endlocal
