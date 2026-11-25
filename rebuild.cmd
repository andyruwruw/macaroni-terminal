@rem Builds macaroni from source, installs it and starts it: see xtask/src/rebuild.rs.
@setlocal
@cd /d "%~dp0"
@cargo xtask rebuild %*
