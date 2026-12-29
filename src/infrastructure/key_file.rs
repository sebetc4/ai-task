use std::fmt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::infrastructure::files::{open_regular, read_within};

const READ_BY_OTHERS: u32 = 0o044;

const LIMIT: u64 = 4 << 10;

pub struct Key(String);

impl Key {
    pub fn secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(…)")
    }
}

pub fn read(path: &Path) -> Result<Key> {
    let file = path.display();
    let cannot_read =
        || format!("cannot read the gateway's key file {file}, which `gateway.key_file` names");
    let Some((opened, meta)) = open_regular(path).with_context(cannot_read)? else {
        bail!("the gateway's key file {file} is not a regular file");
    };
    let mode = meta.permissions().mode();
    if mode & READ_BY_OTHERS != 0 {
        bail!(
            "the gateway's key file {file} can be read by another account (mode {:03o}): the key \
             may have leaked; restrict the file to its owner, `chmod 600`, and have the gateway's \
             manager replace the key",
            mode & 0o777
        );
    }
    let Some(bytes) = read_within(opened, LIMIT).with_context(cannot_read)? else {
        bail!("the gateway's key file {file} holds more than {LIMIT} bytes, more than a key");
    };
    let text = String::from_utf8_lossy(&bytes);
    let key = text.trim();
    if key.is_empty() {
        bail!("the gateway's key file {file} holds no key");
    }
    if !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        bail!("the gateway's key file {file} holds a key no HTTP header can carry");
    }
    Ok(Key(key.to_string()))
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    const KEY: &str = "sk-0123456789abcdef";

    fn key_file(text: &str, mode: u32) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("api-key");
        std::fs::write(&file, text).unwrap();
        std::fs::set_permissions(&file, Permissions::from_mode(mode)).unwrap();
        (dir, file)
    }

    fn err(path: &Path) -> String {
        format!("{:#}", read(path).unwrap_err())
    }

    #[test]
    fn the_key_is_read_without_its_line_end() {
        for text in [KEY.to_string(), format!("{KEY}\n"), format!("{KEY}\r\n")] {
            let (_dir, file) = key_file(&text, 0o600);

            assert_eq!(
                read(&file).ok().as_ref().map(Key::secret),
                Some(KEY),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_file_another_account_can_read_is_refused_without_the_key() {
        for mode in [0o640, 0o604, 0o644] {
            let (_dir, file) = key_file(KEY, mode);

            let err = err(&file);

            assert!(err.contains("another account"), "{mode:o}: {err}");
            assert!(err.contains(&file.display().to_string()), "{mode:o}: {err}");
            assert!(!err.contains(KEY), "{mode:o}: {err}");
        }
    }

    #[test]
    fn a_file_its_owner_alone_reads_is_accepted_whatever_its_other_bits() {
        for mode in [0o400, 0o600, 0o700, 0o620] {
            let (_dir, file) = key_file(KEY, mode);

            assert_eq!(
                read(&file).ok().as_ref().map(Key::secret),
                Some(KEY),
                "{mode:o}"
            );
        }
    }

    #[test]
    fn an_absent_file_is_refused_with_its_setting() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("api-key");

        let err = err(&file);

        assert!(err.contains(&file.display().to_string()), "{err}");
        assert!(err.contains("gateway.key_file"), "{err}");
    }

    #[test]
    fn a_key_a_header_cannot_carry_is_refused_without_it() {
        for text in ["", "\n", "sk-01 23", "sk-01\n23", "sk-0é1"] {
            let (_dir, file) = key_file(text, 0o600);

            let err = err(&file);

            assert!(err.contains("the gateway's key"), "{text:?}: {err}");
            assert!(
                text.trim().is_empty() || !err.contains(text.trim()),
                "{text:?}: {err}"
            );
        }
    }

    #[test]
    fn a_file_at_the_bound_is_read() {
        let text = "k".repeat(LIMIT as usize);
        let (_dir, file) = key_file(&text, 0o600);

        assert_eq!(
            read(&file).ok().as_ref().map(Key::secret),
            Some(text.as_str())
        );
    }

    #[test]
    fn a_file_larger_than_a_key_is_refused_without_its_content() {
        let text = "k".repeat(5000);
        let (_dir, file) = key_file(&text, 0o600);

        let err = err(&file);

        assert!(err.contains("more than"), "{err}");
        assert!(!err.contains("kkkk"), "{err}");
    }

    #[test]
    fn a_directory_is_no_key_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), Permissions::from_mode(0o700)).unwrap();

        let err = err(dir.path());

        assert!(err.contains("not a regular file"), "{err}");
    }

    #[test]
    fn a_fifo_is_no_key_file_and_is_refused_without_waiting_on_it() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("api-key");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        assert!(made.unwrap().success());

        let err = err(&fifo);

        assert!(err.contains("not a regular file"), "{err}");
    }

    #[test]
    fn the_key_never_shows_in_its_debug_form() {
        assert_eq!(format!("{:?}", Key(KEY.to_string())), "Key(…)");
    }
}
