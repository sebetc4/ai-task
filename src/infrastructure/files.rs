use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow, bail};

#[derive(Debug, Clone)]
pub struct Allowed {
    dirs: Vec<PathBuf>,
    /// By device and inode, so that a hard link is known too.
    never_touched: Vec<(u64, u64)>,
}

impl Allowed {
    pub fn new(working: &Path, configured: &[PathBuf], never_touched: &[&Path]) -> Result<Allowed> {
        let working = fs::canonicalize(working).with_context(|| {
            format!("cannot resolve the working directory {}", working.display())
        })?;
        let mut dirs = vec![working];
        dirs.extend(
            configured
                .iter()
                // A directory that does not exist holds nothing.
                .filter_map(|dir| fs::canonicalize(dir).ok()),
        );
        let never_touched = never_touched
            .iter()
            .filter_map(|file| fs::metadata(file).ok())
            .map(|meta| (meta.dev(), meta.ino()))
            .collect();
        Ok(Allowed {
            dirs,
            never_touched,
        })
    }

    /// Hidden files are those an agent's own rules deny it first: `.env`, `.git`, its harness's hooks.
    fn contains(&self, real: &Path) -> bool {
        self.dirs.iter().any(|dir| {
            real.strip_prefix(dir).is_ok_and(|under| {
                !under
                    .iter()
                    .any(|name| name.as_encoded_bytes().starts_with(b"."))
            })
        })
    }

    fn refuse(&self, what: &str, shown: &Path, real: &Path) -> anyhow::Error {
        let resolved = if real == shown {
            String::new()
        } else {
            format!(", {} once its links are resolved,", real.display())
        };
        let dirs: Vec<String> = self
            .dirs
            .iter()
            .map(|dir| dir.display().to_string())
            .collect();
        anyhow!(
            "{what} {}{resolved} lies outside the directories ai-task reads and writes under, {}, \
             hidden files and folders left out: the working directory and those `paths.allowed` \
             adds in the configuration",
            shown.display(),
            dirs.join(", ")
        )
    }
}

/// Leads to `opened` whatever its path has become since.
fn path_of_open(opened: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", opened.as_raw_fd()))
}

fn real_path(opened: &File, shown: &Path) -> Result<PathBuf> {
    fs::read_link(path_of_open(opened))
        .with_context(|| format!("cannot tell where {} lies", shown.display()))
}

/// Checked before the opening too, since opening a FIFO waits for its writer.
pub fn open_regular(path: &Path) -> io::Result<Option<(File, Metadata)>> {
    if !fs::metadata(path)?.is_file() {
        return Ok(None);
    }
    let file = File::open(path)?;
    let meta = file.metadata()?;
    Ok(meta.is_file().then_some((file, meta)))
}

pub fn read_within(file: File, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= limit).then_some(bytes))
}

pub fn read_input(path: &Path, allowed: &Allowed, limit: u64) -> Result<Vec<u8>> {
    let shown = path.display();
    let cannot_read = || format!("cannot read the input {shown}");
    let (file, meta) = match open_regular(path) {
        Ok(Some(opened)) => opened,
        Ok(None) => bail!("the input {shown} is not a regular file"),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            bail!("the input {shown} does not exist")
        }
        Err(err) => return Err(err).with_context(cannot_read),
    };
    let real = real_path(&file, path)?;
    if !allowed.contains(&real) {
        return Err(allowed.refuse("the input", path, &real));
    }
    if allowed.never_touched.contains(&(meta.dev(), meta.ino())) {
        bail!(
            "the input {shown} is the gateway's key file, ai-task's configuration or a file it names, \
             which no task reads"
        );
    }
    read_within(file, limit)
        .with_context(cannot_read)?
        .with_context(|| format!("the input {shown} holds more than {limit} bytes"))
}

fn parent_of(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// One path for every name that leads to a file through its folders, the file there or not.
pub fn resolved(path: &Path) -> PathBuf {
    match (fs::canonicalize(parent_of(path)), path.file_name()) {
        (Ok(parent), Some(name)) => parent.join(name),
        _ => path.to_owned(),
    }
}

pub fn refuse_inputs_as_outputs(inputs: &[&Path], outputs: &[&Path]) -> Result<()> {
    let inode = |path: &&Path| fs::metadata(path).ok().map(|meta| (meta.dev(), meta.ino()));
    let read: HashSet<(u64, u64)> = inputs.iter().filter_map(inode).collect();
    // An input that is not there yet would be read once a request before it has written it.
    let read_later: HashSet<PathBuf> = inputs.iter().map(|input| resolved(input)).collect();
    let written_over = |output: &&&Path| {
        inode(output).is_some_and(|output| read.contains(&output))
            || read_later.contains(&resolved(output))
    };
    if let Some(output) = outputs.iter().find(written_over) {
        bail!(
            "the output {} is the run's own input, which it would replace: name another path",
            output.display()
        );
    }
    Ok(())
}

#[derive(Debug)]
pub struct Output {
    /// Held open from the check to the write, so that a directory replaced by a link meanwhile
    /// moves nothing.
    dir: File,
    name: OsString,
    shown: PathBuf,
    force: bool,
}

impl Output {
    pub fn open(path: &Path, allowed: &Allowed, force: bool) -> Result<Output> {
        let shown = path.display();
        let Some(name) = path.file_name() else {
            bail!("the output {shown} names no file");
        };
        let parent = parent_of(path);
        let dir = match File::open(parent) {
            Ok(dir) => dir,
            Err(err) if err.kind() == ErrorKind::NotFound => bail!(
                "the directory of the output {shown} does not exist: create it first, ai-task \
                 makes none"
            ),
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("cannot open the directory of the output {shown}"));
            }
        };
        let meta = dir
            .metadata()
            .with_context(|| format!("cannot open the directory of the output {shown}"))?;
        if !meta.is_dir() {
            bail!(
                "the output {shown} lies under {}, not a directory",
                parent.display()
            );
        }
        let real = real_path(&dir, parent)?.join(name);
        if !allowed.contains(&real) {
            return Err(allowed.refuse("the output", path, &real));
        }
        let output = Output {
            dir,
            name: name.to_owned(),
            shown: path.to_owned(),
            force,
        };
        output.check_name(allowed)?;
        Ok(output)
    }

    fn path_in_dir(&self, name: &OsStr) -> PathBuf {
        path_of_open(&self.dir).join(name)
    }

    fn check_name(&self, allowed: &Allowed) -> Result<()> {
        let shown = self.shown.display();
        match fs::symlink_metadata(self.path_in_dir(&self.name)) {
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err).with_context(|| format!("cannot check the output {shown}")),
            Ok(meta) if meta.file_type().is_symlink() => bail!(
                "the output {shown} is a link: ai-task writes through none; remove it or name \
                 another path"
            ),
            Ok(meta) if !meta.is_file() => bail!("the output {shown} is not a regular file"),
            Ok(meta) if allowed.never_touched.contains(&(meta.dev(), meta.ino())) => bail!(
                "the output {shown} is the gateway's key file, ai-task's configuration or a file it names, \
                 which no task writes, `--force` or not"
            ),
            Ok(_) if !self.force => {
                bail!("the output {shown} exists: ai-task keeps it unless `--force` is given")
            }
            Ok(_) => Ok(()),
        }
    }

    pub fn write(self, bytes: &[u8]) -> Result<()> {
        self.write_with(|file| io::Write::write_all(file, bytes))
    }

    pub fn write_with(self, fill: impl FnOnce(&mut File) -> io::Result<()>) -> Result<()> {
        let shown = self.shown.display();
        let (mut file, mut temporary) = self.temporary()?;
        let path = temporary.path();
        let target = self.path_in_dir(&self.name);
        fs::metadata(&target)
            .map_or(Ok(()), |replaced| {
                file.set_permissions(replaced.permissions())
            })
            .and_then(|()| fill(&mut file))
            .and_then(|()| file.sync_all())
            .with_context(|| format!("cannot write the output {shown}"))?;
        drop(file);
        if self.force {
            fs::rename(&path, &target)
                .with_context(|| format!("cannot write the output {shown}"))?;
            temporary.renamed = true;
            return Ok(());
        }
        // A rename would replace a file written there meanwhile, where a link fails on it.
        match fs::hard_link(&path, &target) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => bail!(
                "the output {shown} was written by another program meanwhile: ai-task keeps it \
                 unless `--force` is given"
            ),
            Err(err) => Err(err).with_context(|| format!("cannot write the output {shown}")),
        }
    }

    fn temporary(&self) -> Result<(File, Temporary<'_>)> {
        loop {
            let name = format!(
                ".ai-task-{}-{}.tmp",
                std::process::id(),
                NEXT_TEMPORARY.fetch_add(1, Ordering::Relaxed)
            );
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(self.path_in_dir(OsStr::new(&name)))
            {
                Ok(file) => {
                    let temporary = Temporary {
                        dir: &self.dir,
                        name,
                        renamed: false,
                    };
                    return Ok((file, temporary));
                }
                // Left by an earlier process of the same PID.
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!(
                            "cannot write a temporary file beside the output {}",
                            self.shown.display()
                        )
                    });
                }
            }
        }
    }
}

static NEXT_TEMPORARY: AtomicU64 = AtomicU64::new(0);

struct Temporary<'a> {
    dir: &'a File,
    name: String,
    renamed: bool,
}

impl Temporary<'_> {
    fn path(&self) -> PathBuf {
        path_of_open(self.dir).join(&self.name)
    }
}

impl Drop for Temporary<'_> {
    fn drop(&mut self) {
        if !self.renamed {
            let _ = fs::remove_file(self.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::io::Write;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::Command;

    use super::*;

    struct Tree {
        root: tempfile::TempDir,
    }

    impl Tree {
        fn new() -> Tree {
            let root = tempfile::tempdir().unwrap();
            std::fs::create_dir(root.path().join("allowed")).unwrap();
            std::fs::create_dir(root.path().join("outside")).unwrap();
            Tree { root }
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.root.path().join(relative)
        }

        fn allowed(&self) -> Allowed {
            Allowed::new(&self.path("allowed"), &[], &[]).unwrap()
        }

        fn write(&self, relative: &str, text: &str) -> PathBuf {
            let path = self.path(relative);
            std::fs::write(&path, text).unwrap();
            path
        }

        fn read(&self, relative: &str) -> String {
            std::fs::read_to_string(self.path(relative)).unwrap()
        }

        fn entries(&self, relative: &str) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.path(relative))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }

        fn output(&self, relative: &str, force: bool) -> Result<Output> {
            Output::open(&self.path(relative), &self.allowed(), force)
        }
    }

    fn err<T: std::fmt::Debug>(result: Result<T>) -> String {
        format!("{:#}", result.unwrap_err())
    }

    fn real(path: &Path) -> String {
        std::fs::canonicalize(path).unwrap().display().to_string()
    }

    #[test]
    fn an_input_under_the_working_directory_is_read_whole() {
        let tree = Tree::new();
        let input = tree.write("allowed/brief.md", "a brief");

        assert_eq!(
            read_input(&input, &tree.allowed(), 1024).unwrap(),
            b"a brief"
        );
    }

    #[test]
    fn an_input_under_a_configured_directory_named_through_a_link_is_read() {
        let tree = Tree::new();
        std::fs::create_dir(tree.path("library")).unwrap();
        symlink(tree.path("library"), tree.path("outside/library")).unwrap();
        let input = tree.write("library/notes.md", "notes");
        let allowed =
            Allowed::new(&tree.path("allowed"), &[tree.path("outside/library")], &[]).unwrap();

        assert_eq!(read_input(&input, &allowed, 1024).unwrap(), b"notes");
    }

    #[test]
    fn a_configured_directory_that_does_not_exist_is_left_out() {
        let tree = Tree::new();
        let input = tree.write("allowed/brief.md", "a brief");

        let allowed = Allowed::new(&tree.path("allowed"), &[tree.path("missing")], &[]).unwrap();

        assert_eq!(read_input(&input, &allowed, 1024).unwrap(), b"a brief");
    }

    #[test]
    fn a_working_directory_that_cannot_be_resolved_is_refused() {
        let tree = Tree::new();

        let err = err(Allowed::new(&tree.path("missing"), &[], &[]));

        assert!(err.contains("working directory"), "{err}");
    }

    #[test]
    fn an_input_outside_the_allowed_directories_is_refused_with_them_named() {
        let tree = Tree::new();
        let input = tree.write("outside/notes.md", "notes");

        let err = err(read_input(&input, &tree.allowed(), 1024));

        assert!(err.contains(&input.display().to_string()), "{err}");
        assert!(err.contains("outside the directories"), "{err}");
        assert!(err.contains(&real(&tree.path("allowed"))), "{err}");
        assert!(err.contains("`paths.allowed`"), "{err}");
    }

    #[test]
    fn an_input_whose_link_leads_outside_is_refused_with_where_it_leads() {
        let tree = Tree::new();
        let target = tree.write("outside/notes.md", "notes");
        symlink(&target, tree.path("allowed/brief.md")).unwrap();

        let err = err(read_input(
            &tree.path("allowed/brief.md"),
            &tree.allowed(),
            1024,
        ));

        assert!(err.contains("outside the directories"), "{err}");
        assert!(err.contains(&real(&target)), "{err}");
    }

    #[test]
    fn an_input_reached_through_a_link_from_outside_is_read_where_it_lies() {
        let tree = Tree::new();
        let input = tree.write("allowed/brief.md", "a brief");
        symlink(&input, tree.path("outside/brief.md")).unwrap();

        let read = read_input(&tree.path("outside/brief.md"), &tree.allowed(), 1024);

        assert_eq!(read.unwrap(), b"a brief");
    }

    #[test]
    fn a_hidden_file_or_folder_under_an_allowed_directory_is_neither_read_nor_written() {
        let tree = Tree::new();
        std::fs::create_dir_all(tree.path("allowed/project/.git")).unwrap();
        for relative in ["allowed/.env", "allowed/project/.git/config"] {
            let hidden = tree.write(relative, "kept");

            let read = err(read_input(&hidden, &tree.allowed(), 1024));
            let written = err(tree.output(relative, true));

            assert!(read.contains("hidden"), "{relative}: {read}");
            assert!(written.contains("hidden"), "{relative}: {written}");
        }
    }

    #[test]
    fn a_hidden_directory_allowed_by_its_own_path_is_read_and_written() {
        let tree = Tree::new();
        std::fs::create_dir(tree.path("allowed/.runs")).unwrap();
        let input = tree.write("allowed/.runs/brief.md", "a brief");
        let allowed = Allowed::new(&tree.path("allowed/.runs"), &[], &[]).unwrap();

        assert_eq!(read_input(&input, &allowed, 1024).unwrap(), b"a brief");
        assert!(Output::open(&tree.path("allowed/.runs/image.png"), &allowed, false).is_ok());
    }

    #[test]
    fn an_input_that_is_no_regular_file_is_refused_without_waiting_on_it() {
        let tree = Tree::new();
        std::fs::create_dir(tree.path("allowed/folder")).unwrap();
        let fifo = tree.path("allowed/fifo");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );

        for input in [tree.path("allowed/folder"), fifo] {
            let err = err(read_input(&input, &tree.allowed(), 1024));

            assert!(err.contains("not a regular file"), "{err}");
        }
    }

    #[test]
    fn a_missing_input_is_refused_with_its_path() {
        let tree = Tree::new();
        let input = tree.path("allowed/brief.md");

        let err = err(read_input(&input, &tree.allowed(), 1024));

        assert!(err.contains(&input.display().to_string()), "{err}");
        assert!(err.contains("does not exist"), "{err}");
    }

    #[test]
    fn an_input_at_its_bound_is_read_and_one_past_it_refused() {
        let tree = Tree::new();
        let input = tree.write("allowed/brief.md", "12345");

        assert_eq!(read_input(&input, &tree.allowed(), 5).unwrap(), b"12345");
        let err = err(read_input(&input, &tree.allowed(), 4));
        assert!(err.contains("more than 4 bytes"), "{err}");
    }

    #[test]
    fn the_key_file_and_the_configuration_are_never_read_even_through_a_hard_link() {
        let tree = Tree::new();
        let key = tree.write("allowed/api-key", "sk-0123456789abcdef\n");
        let config = tree.write("allowed/config.toml", "[gateway]\n");
        std::fs::hard_link(&key, tree.path("allowed/brief.md")).unwrap();
        let allowed = Allowed::new(&tree.path("allowed"), &[], &[&key, &config]).unwrap();

        for input in [key, config, tree.path("allowed/brief.md")] {
            let err = err(read_input(&input, &allowed, 1024));

            assert!(err.contains("key file"), "{err}");
            assert!(!err.contains("sk-0123456789abcdef"), "{err}");
        }
    }

    #[test]
    fn an_output_is_written_whole_and_leaves_no_temporary_file() {
        let tree = Tree::new();

        tree.output("allowed/image.png", false)
            .unwrap()
            .write(b"PNG")
            .unwrap();

        assert_eq!(tree.read("allowed/image.png"), "PNG");
        assert_eq!(tree.entries("allowed"), ["image.png"]);
    }

    #[test]
    fn an_existing_file_is_kept_without_force() {
        let tree = Tree::new();
        tree.write("allowed/image.png", "old");

        let err = err(tree.output("allowed/image.png", false));

        assert!(err.contains("exists"), "{err}");
        assert!(err.contains("`--force`"), "{err}");
        assert_eq!(tree.read("allowed/image.png"), "old");
    }

    #[test]
    fn an_existing_file_is_replaced_with_force() {
        let tree = Tree::new();
        tree.write("allowed/image.png", "old");

        tree.output("allowed/image.png", true)
            .unwrap()
            .write(b"new")
            .unwrap();

        assert_eq!(tree.read("allowed/image.png"), "new");
        assert_eq!(tree.entries("allowed"), ["image.png"]);
    }

    #[test]
    fn a_file_replaced_with_force_keeps_who_may_read_it() {
        let tree = Tree::new();
        let private = tree.write("allowed/image.png", "old");
        std::fs::set_permissions(&private, Permissions::from_mode(0o600)).unwrap();

        tree.output("allowed/image.png", true)
            .unwrap()
            .write(b"new")
            .unwrap();

        let mode = std::fs::metadata(&private).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_file_written_meanwhile_is_kept_without_force() {
        let tree = Tree::new();
        let output = tree.output("allowed/image.png", false).unwrap();
        let path = tree.path("allowed/image.png");

        let err = err(output.write_with(|file| {
            std::fs::write(&path, "another's")?;
            file.write_all(b"ours")
        }));

        assert!(err.contains("`--force`"), "{err}");
        assert_eq!(tree.read("allowed/image.png"), "another's");
        assert_eq!(tree.entries("allowed"), ["image.png"]);
    }

    #[test]
    fn a_failed_write_leaves_no_partial_file() {
        let tree = Tree::new();
        let output = tree.output("allowed/image.png", false).unwrap();

        let err = err(output.write_with(|file| {
            file.write_all(b"half")?;
            Err(std::io::Error::other("disk full"))
        }));

        assert!(err.contains("disk full"), "{err}");
        assert!(tree.entries("allowed").is_empty());
    }

    #[test]
    fn a_failed_write_over_an_existing_file_leaves_it_whole() {
        let tree = Tree::new();
        tree.write("allowed/image.png", "old");
        let output = tree.output("allowed/image.png", true).unwrap();

        let err = err(output.write_with(|file| {
            file.write_all(b"half")?;
            Err(std::io::Error::other("disk full"))
        }));

        assert!(err.contains("disk full"), "{err}");
        assert_eq!(tree.read("allowed/image.png"), "old");
        assert_eq!(tree.entries("allowed"), ["image.png"]);
    }

    #[test]
    fn the_key_file_and_the_configuration_are_never_written_even_forced_or_hard_linked() {
        let tree = Tree::new();
        let key = tree.write("allowed/api-key", "sk-0123456789abcdef\n");
        let config = tree.write("allowed/config.toml", "[gateway]\n");
        std::fs::hard_link(&key, tree.path("allowed/image.png")).unwrap();
        let allowed = Allowed::new(&tree.path("allowed"), &[], &[&key, &config]).unwrap();

        for output in [key, config, tree.path("allowed/image.png")] {
            let err = err(Output::open(&output, &allowed, true));

            assert!(err.contains("key file"), "{err}");
        }
        assert_eq!(tree.read("allowed/api-key"), "sk-0123456789abcdef\n");
        assert_eq!(tree.read("allowed/config.toml"), "[gateway]\n");
    }

    #[test]
    fn an_output_whose_directory_is_missing_is_refused() {
        let tree = Tree::new();

        let err = err(tree.output("allowed/images/image.png", false));

        assert!(err.contains("does not exist"), "{err}");
        assert!(tree.entries("allowed").is_empty());
    }

    #[test]
    fn an_output_whose_parent_is_a_file_is_refused() {
        let tree = Tree::new();
        tree.write("allowed/images", "a file");

        let err = err(tree.output("allowed/images/image.png", false));

        assert!(err.contains("not a directory"), "{err}");
    }

    #[test]
    fn an_output_outside_the_allowed_directories_is_refused_even_through_a_link() {
        let tree = Tree::new();
        symlink(tree.path("outside"), tree.path("allowed/escape")).unwrap();

        for relative in [
            "outside/image.png",
            "allowed/../outside/image.png",
            "allowed/escape/image.png",
        ] {
            let err = err(tree.output(relative, true));

            assert!(err.contains("outside the directories"), "{relative}: {err}");
            assert!(
                err.contains(&real(&tree.path("outside"))),
                "{relative}: {err}"
            );
        }
        assert!(tree.entries("outside").is_empty());
    }

    #[test]
    fn a_bare_name_is_an_output_in_the_working_directory() {
        let tree = Tree::new();

        // The tests run in the crate's folder, which the tree does not allow.
        let err = err(Output::open(Path::new("image.png"), &tree.allowed(), false));

        assert!(err.contains("outside the directories"), "{err}");
    }

    #[test]
    fn an_output_that_is_a_link_is_refused_even_with_force() {
        let tree = Tree::new();
        let target = tree.write("outside/kept.png", "kept");
        symlink(&target, tree.path("allowed/image.png")).unwrap();
        symlink(
            tree.path("outside/none.png"),
            tree.path("allowed/dangling.png"),
        )
        .unwrap();

        for (relative, force) in [
            ("allowed/image.png", false),
            ("allowed/image.png", true),
            ("allowed/dangling.png", true),
        ] {
            let err = err(tree.output(relative, force));

            assert!(err.contains("a link"), "{relative}: {err}");
        }
        assert_eq!(tree.read("outside/kept.png"), "kept");
        assert_eq!(tree.entries("outside"), ["kept.png"]);
    }

    #[test]
    fn an_output_that_is_a_directory_is_refused_even_with_force() {
        let tree = Tree::new();
        std::fs::create_dir(tree.path("allowed/image.png")).unwrap();

        let err = err(tree.output("allowed/image.png", true));

        assert!(err.contains("not a regular file"), "{err}");
    }

    #[test]
    fn an_output_naming_no_file_is_refused() {
        let tree = Tree::new();

        for path in [PathBuf::from("/"), tree.path("allowed/..")] {
            let err = err(Output::open(&path, &tree.allowed(), true));

            assert!(err.contains("names no file"), "{}: {err}", path.display());
        }
    }

    #[test]
    fn the_output_lands_in_the_directory_checked_when_its_path_changes_after() {
        let tree = Tree::new();
        std::fs::create_dir(tree.path("allowed/images")).unwrap();
        let output = tree.output("allowed/images/image.png", false).unwrap();
        std::fs::rename(tree.path("allowed/images"), tree.path("allowed/moved")).unwrap();
        symlink(tree.path("outside"), tree.path("allowed/images")).unwrap();

        output.write(b"PNG").unwrap();

        assert_eq!(tree.read("allowed/moved/image.png"), "PNG");
        assert!(tree.entries("outside").is_empty());
    }

    #[test]
    fn an_input_that_cannot_be_reached_is_told_with_its_cause_not_as_missing() {
        let tree = Tree::new();
        tree.write("allowed/brief.md", "a brief");

        let err = err(read_input(
            &tree.path("allowed/brief.md/notes.md"),
            &tree.allowed(),
            1024,
        ));

        assert!(err.contains("cannot read the input"), "{err}");
        assert!(!err.contains("does not exist"), "{err}");
    }

    #[test]
    fn an_output_whose_directory_cannot_be_reached_is_told_with_its_cause_not_as_missing() {
        let tree = Tree::new();
        tree.write("allowed/brief.md", "a brief");

        let err = err(tree.output("allowed/brief.md/images/image.png", false));

        assert!(err.contains("cannot open the directory"), "{err}");
        assert!(!err.contains("does not exist"), "{err}");
    }

    #[test]
    fn an_output_whose_name_cannot_be_checked_is_refused_with_its_cause() {
        let tree = Tree::new();
        let name = format!("allowed/{}.png", "x".repeat(300));

        let err = err(tree.output(&name, false));

        assert!(err.contains("cannot check the output"), "{err}");
    }

    #[test]
    fn a_temporary_file_that_vanished_is_a_failed_write_not_another_programs_file() {
        let tree = Tree::new();
        let output = tree.output("allowed/image.png", false).unwrap();
        let dir = tree.path("allowed");

        let err = err(output.write_with(|file| {
            file.write_all(b"PNG")?;
            for entry in std::fs::read_dir(&dir)? {
                std::fs::remove_file(entry?.path())?;
            }
            Ok(())
        }));

        assert!(err.contains("cannot write the output"), "{err}");
        assert!(!err.contains("meanwhile"), "{err}");
        assert!(tree.entries("allowed").is_empty());
    }

    #[test]
    fn a_temporary_name_an_earlier_process_left_is_passed_over_and_kept() {
        let tree = Tree::new();
        let output = tree.output("allowed/image.png", false).unwrap();
        // The names this process gives next, past those the other tests may take meanwhile.
        let next = NEXT_TEMPORARY.load(Ordering::Relaxed);
        let left: Vec<String> = (next..next + 256)
            .map(|n| format!(".ai-task-{}-{n}.tmp", std::process::id()))
            .collect();
        for name in &left {
            tree.write(&format!("allowed/{name}"), "left");
        }

        output.write(b"PNG").unwrap();

        assert_eq!(tree.read("allowed/image.png"), "PNG");
        let mut expected = left;
        expected.push("image.png".to_owned());
        expected.sort();
        assert_eq!(tree.entries("allowed"), expected);
    }

    #[test]
    fn an_output_whose_directory_was_removed_before_the_write_is_refused_with_its_cause() {
        let tree = Tree::new();
        std::fs::create_dir(tree.path("allowed/images")).unwrap();
        let output = tree.output("allowed/images/image.png", false).unwrap();
        std::fs::remove_dir(tree.path("allowed/images")).unwrap();

        let err = err(output.write(b"PNG"));

        assert!(err.contains("cannot write a temporary file"), "{err}");
    }
}
