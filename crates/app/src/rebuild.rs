//! Rebuilding macaroni from the checkout it was built from, without leaving it.
//!
//! `cargo xtask rebuild` (`./rebuild`) builds the app with `MACARONI_SOURCE` set to the
//! checkout, so only such builds know a [`source`]; release downloads and `cargo xtask dev`
//! builds don't, and never offer this. [`build`] runs `cargo xtask rebuild --build-only` there,
//! at a lower priority so the user's other work stays responsive, with its output in
//! [`log_path`]; the running app is untouched. [`install`] then hands over to `cargo xtask
//! rebuild --no-build --after <pid>`, which outlives the app: it waits for this process to quit
//! (saving the session as usual), installs the new bundle and starts it.
//!
//! The UI side (the status, the restart dialog) is `view/rebuild.rs`.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The checkout this build came from, while it's still there; `None` for builds made without
/// `cargo xtask rebuild`.
pub fn source() -> Option<&'static Path> {
    option_env!("MACARONI_SOURCE")
        .map(Path::new)
        .filter(|dir| dir.join("Cargo.toml").is_file())
}

/// Whether this build was made from a local checkout: by `cargo xtask rebuild` (which knows the
/// checkout even if it has moved since) or as a debug build. Dev mode defaults to it.
pub fn local_build() -> bool {
    option_env!("MACARONI_SOURCE").is_some() || cfg!(debug_assertions)
}

/// Where the last build's output goes, in the local data folder.
pub fn log_path() -> PathBuf {
    crate::browser::local_data("rebuild.log")
}

/// `cargo`: from `PATH`, else rustup's folder (`CARGO_HOME`, or `~/.cargo`). Apps opened from
/// the Finder get launchd's short `PATH`, without rustup's.
fn cargo() -> PathBuf {
    let file = format!("cargo{}", std::env::consts::EXE_SUFFIX);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
            Some(PathBuf::from(home).join(".cargo"))
        });
    std::env::split_paths(&path)
        .chain(home.map(|h| h.join("bin")))
        .map(|dir| dir.join(&file))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| file.into())
}

/// `cargo xtask rebuild` in `source` with `args`, writing to the log (replacing it when
/// `fresh`), at a lower priority, without a window, and without the terminal variables a tab's
/// shell would have.
fn xtask(source: &Path, args: &[&str], fresh: bool) -> io::Result<Command> {
    let log = File::options()
        .create(true)
        .write(true)
        .truncate(fresh)
        .append(!fresh)
        .open(log_path())?;
    let cargo = cargo();
    let mut command = if cfg!(windows) {
        Command::new(&cargo)
    } else {
        let mut nice = Command::new("nice");
        nice.args(["-n", "10"]).arg(&cargo);
        nice
    };
    command
        .current_dir(source)
        .args(["xtask", "rebuild"])
        .args(args)
        .env_remove("MACARONI_SOCKET")
        .env_remove("MACARONI_TAB_ID")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    // cargo's own tools (rustc, the CMake it may download) are found beside it.
    if let Some(bin) = cargo.parent().filter(|b| !b.as_os_str().is_empty()) {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let paths = std::iter::once(bin.to_path_buf()).chain(std::env::split_paths(&path));
        if let Ok(joined) = std::env::join_paths(paths) {
            command.env("PATH", joined);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        /// `CREATE_NO_WINDOW`.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        /// `BELOW_NORMAL_PRIORITY_CLASS`, which cargo, rustc and the linker inherit.
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        command.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    Ok(command)
}

/// Builds the bundle from [`source`] and waits for it. Blocking: run it off the UI thread.
///
/// # Errors
///
/// When there's no source, cargo can't start, or the build fails; the log has the details.
pub fn build() -> Result<(), String> {
    let source = source().ok_or("this build doesn't know its source folder")?;
    let status = xtask(source, &["--build-only"], true)
        .and_then(|mut command| command.status())
        .map_err(|e| format!("couldn't run cargo: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("the build failed ({status})"))
    }
}

/// Starts the install of the last build, which waits for this process to quit; the caller
/// quits next.
///
/// # Errors
///
/// When there's no source or cargo can't start; nothing has changed then.
pub fn install() -> Result<(), String> {
    let source = source().ok_or("this build doesn't know its source folder")?;
    let pid = std::process::id().to_string();
    let mut command = xtask(source, &["--no-build", "--after", &pid], false)
        .map_err(|e| format!("couldn't open {}: {e}", log_path().display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group, so nothing sent to the app's reaches it as the app quits.
        command.process_group(0);
    }
    command
        .spawn()
        .map(drop)
        .map_err(|e| format!("couldn't run cargo: {e}"))
}
