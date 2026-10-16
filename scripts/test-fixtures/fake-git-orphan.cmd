@echo off
REM A stand-in for a git whose own child outlives it, for the hosts whose
REM fixtures must be Windows programs. The mode and the child's ping count
REM are read from mode.txt and pings.txt in the working directory; the
REM count is what tells the test which ping is this run's.
REM   console: the child writes to nul, and this script waits on a ping of
REM            its own with the same count, which never ends in time
REM   pipe:    the child writes to stdout, and this script waits on it
REM   exits:   a background child holds stdout, and this script exits
set /p MODE=<mode.txt
set /p PINGS=<pings.txt
if "%MODE%"=="pipe" goto pipe
if "%MODE%"=="exits" goto exits
start /b ping -n %PINGS% 127.0.0.1 >nul
ping -n %PINGS% 127.0.0.1 >nul
exit /b 0
:pipe
ping -n %PINGS% 127.0.0.1
exit /b 0
:exits
start /b ping -n %PINGS% 127.0.0.1
exit /b 0
