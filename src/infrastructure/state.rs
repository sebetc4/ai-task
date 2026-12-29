use std::ffi::OsString;
use std::fs::{DirBuilder, File, OpenOptions, TryLockError};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::infrastructure::deadline::{Deadline, seconds};
use crate::infrastructure::xdg;

const LOCK: &str = "gateway.lock";

const LOCK_POLL: Duration = Duration::from_millis(50);

pub fn dir(var: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf> {
    let Some(state) = xdg::base(var, "XDG_STATE_HOME", ".local/state") else {
        bail!("HOME is not an absolute path: ai-task cannot find its state directory");
    };
    Ok(state.join("ai-task"))
}

pub fn open_to_append(dir: &Path, name: &str) -> std::io::Result<File> {
    open(dir, name, OpenOptions::new().append(true))
}

pub fn open_to_write(dir: &Path, name: &str) -> std::io::Result<File> {
    open(dir, name, OpenOptions::new().write(true))
}

fn open(dir: &Path, name: &str, options: &mut OpenOptions) -> std::io::Result<File> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    options.create(true).mode(0o600).open(dir.join(name))
}

/// Held until the file returned is dropped.
pub fn lock(dir: &Path, deadline: Deadline) -> Result<File> {
    let cannot = || format!("cannot lock {}", dir.join(LOCK).display());
    let file = open_to_append(dir, LOCK).with_context(cannot)?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::Error(err)) => return Err(err).with_context(cannot),
            Err(TryLockError::WouldBlock) => {}
        }
        let left = deadline.left();
        if left.is_zero() {
            bail!(
                "another run of ai-task was still starting or stopping the gateway when the run's \
                 `gateway.timeout` of {} ran out",
                seconds(deadline.budget())
            );
        }
        std::thread::sleep(left.min(LOCK_POLL));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::xdg::env;

    const HOME: &str = "/home/someone";

    #[test]
    fn the_state_directory_lives_under_xdg_state_home_when_it_is_absolute() {
        let dir = dir(env(&[("XDG_STATE_HOME", "/state"), ("HOME", HOME)])).unwrap();

        assert_eq!(dir, PathBuf::from("/state/ai-task"));
    }

    #[test]
    fn the_state_directory_falls_back_to_home_without_an_absolute_xdg_state_home() {
        for pairs in [
            &[("HOME", HOME)][..],
            &[("XDG_STATE_HOME", "state"), ("HOME", HOME)][..],
        ] {
            let dir = dir(env(pairs)).unwrap();

            assert_eq!(
                dir,
                PathBuf::from("/home/someone/.local/state/ai-task"),
                "{pairs:?}"
            );
        }
    }

    #[test]
    fn no_state_directory_is_found_without_home() {
        let err = format!("{:#}", dir(env(&[])).unwrap_err());

        assert!(err.contains("HOME"), "{err}");
    }
}
