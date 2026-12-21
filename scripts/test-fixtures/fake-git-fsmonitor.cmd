@echo off
REM A stand-in for a git whose repository turns core.fsmonitor on and runs
REM no file-watching daemon. Each run appends its arguments to args.txt in
REM the working directory. A config listing answers with
REM fake-git-fsmonitor.answer, which holds the NUL-separated scope and
REM entry a batch file cannot echo. Where pings.txt names a packet size,
REM the daemon's start waits on a ping of that size. The ping stands in for
REM a start that outlasts the status deadline and ends by itself in about a
REM minute, and its size tells the test which ping is this run's.
>>args.txt echo %*
set "ARGS=%*"
REM Rust quotes an argument holding = for a batch file, and a quote left
REM in ARGS ends the quoted operand of the comparisons below early.
set "ARGS=%ARGS:"=%"
if not "%ARGS: config =%"=="%ARGS%" goto config
if not "%ARGS:fsmonitor--daemon status=%"=="%ARGS%" exit /b 1
if not "%ARGS:fsmonitor--daemon start=%"=="%ARGS%" goto start
exit /b 0
:config
type "%~dp0fake-git-fsmonitor.answer"
exit /b 0
:start
if not exist pings.txt exit /b 0
set /p PINGS=<pings.txt
ping -n 60 -l %PINGS% 127.0.0.1 >nul
exit /b 0
