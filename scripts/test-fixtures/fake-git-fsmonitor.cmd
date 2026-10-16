@echo off
REM A stand-in for a git whose repository turns core.fsmonitor on and runs
REM no file-watching daemon. Each run appends its arguments to args.txt in
REM the working directory. Where pings.txt names a packet size, the
REM daemon's start waits on a ping of that size. The ping stands in for a
REM start that outlasts the status deadline and ends by itself in about a
REM minute, and its size tells the test which ping is this run's.
>>args.txt echo %*
if "%2"=="config" goto config
if "%2"=="fsmonitor--daemon" goto daemon
exit /b 0
:config
echo true
exit /b 0
:daemon
if "%3"=="status" exit /b 1
if not exist pings.txt exit /b 0
set /p PINGS=<pings.txt
ping -n 60 -l %PINGS% 127.0.0.1 >nul
exit /b 0
