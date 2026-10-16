@echo off
REM A stand-in for a client whose far side answers the editor handshake's first
REM request and then exits before the next one is answered, for the hosts
REM whose fixtures must be Windows programs. Same behaviour as its
REM shell-script sibling fake-ssh-answered-closed: the 30 bytes of the
REM smallest reply the handshake accepts, then exit 255.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0fake-ssh-answered-closed.ps1"
exit /b 255
