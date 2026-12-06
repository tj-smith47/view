@echo off
REM A stand-in for an editor that is slow to start, for the hosts whose
REM fixtures must be Windows programs: a few pings of the loopback hold
REM the start back, and then the editor VIEW_TEST_REAL_NVIM names runs
REM with the arguments this was given.
ping -n 3 127.0.0.1 >nul
"%VIEW_TEST_REAL_NVIM%" %*
