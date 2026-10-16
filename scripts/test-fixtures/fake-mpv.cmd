@echo off
REM A stand-in for mpv for the hosts whose fixtures must be Windows
REM programs: it records its arguments NUL-separated to FAKE_MPV_ARGV, says
REM it is playing, waits for one line on its standard input, and exits with
REM the code FAKE_MPV_EXIT names. cmd splits arguments on `=`, so the raw
REM command line is split on whitespace instead, and an argument holding a
REM space is recorded as two.
if not defined FAKE_MPV_ARGV goto play
set "FAKE_MPV_RAW=%*"
powershell -NoProfile -NonInteractive -Command "[IO.File]::WriteAllText($env:FAKE_MPV_ARGV, -join (-split $env:FAKE_MPV_RAW | ForEach-Object { $_.Trim([char]34) + [char]0 }))"
:play
echo FAKE-MPV PLAYING
set /p _=
if "%FAKE_MPV_EXIT%"=="" exit /b 0
exit /b %FAKE_MPV_EXIT%
