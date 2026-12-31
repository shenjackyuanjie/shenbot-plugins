@echo off
python -B -X utf8 "%~dp0server.py"
if errorlevel 1 pause
