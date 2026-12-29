use std::fs::{File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::application::Place;
use crate::infrastructure::deadline::{Deadline, seconds};
use crate::infrastructure::state;

const FILE: &str = "session.lock";

/// Held by the session that waits, so that it goes before the tasks that come after it: a file of
/// requests leaves the place for a few milliseconds alone between two.
const NEXT: &str = "session.next";

const POLL: Duration = Duration::from_millis(100);

/// The place of the one model a session keeps: held alone by a session, shared by the tasks, given
/// back by the kernel however its holder ends.
#[derive(Debug)]
pub struct SessionPlace {
    file: File,
    holder: Holder,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    /// Drawn at random, given to the commands of the session as `AI_TASK_SESSION`.
    pub number: String,
    /// Known once the gateway has been asked.
    pub model: Option<String>,
    pub label: Option<String>,
}

impl SessionPlace {
    /// `inside` is the number of the session this one is begun in, if any.
    pub fn take(
        dir: &Path,
        inside: Option<&str>,
        holder: Holder,
        deadline: Deadline,
    ) -> Result<SessionPlace> {
        let cannot = || format!("cannot take the place of {}", dir.join(FILE).display());
        let next = state::open_to_append(dir, NEXT).with_context(cannot)?;
        let file = state::open_to_append(dir, FILE).with_context(cannot)?;
        for lock in [&next, &file] {
            while !lock
                .try_lock()
                .map(|()| true)
                .or_else(taken)
                .with_context(cannot)?
            {
                let session = holding_session(&file, dir).with_context(cannot)?;
                if session
                    .as_ref()
                    .is_some_and(|session| inside == Some(session.number.as_str()))
                {
                    bail!(
                        "this session would begin inside another, which holds the one place there \
                         is: run the command in the session it is in"
                    );
                }
                let left = deadline.left();
                if left.is_zero() {
                    bail!(
                        "{} when the `gateway.timeout` of {} ran out: one session runs at a time, \
                         once the tasks at work have ended",
                        session.map_or("tasks at work held the place".to_owned(), |session| {
                            session.described()
                        }),
                        seconds(deadline.budget())
                    );
                }
                std::thread::sleep(left.min(POLL));
            }
        }
        let mut place = SessionPlace { file, holder };
        place.write()?;
        Ok(place)
    }

    pub fn names_model(&mut self, model: &str) -> Result<()> {
        self.holder.model = Some(model.to_owned());
        self.write()
    }

    fn write(&mut self) -> Result<()> {
        let holder = serde_json::to_vec(&self.holder)?;
        self.file
            .set_len(0)
            .and_then(|()| self.file.write_all(&holder))
            .context("cannot write who holds the place of sessions")
    }
}

impl Holder {
    fn described(&self) -> String {
        let named = |name: &Option<String>, what: &str, without: &str| match name {
            Some(name) => format!("{what} `{name}`"),
            None => without.to_owned(),
        };
        format!(
            "a session of `ai-task run`, {}, held the place {}",
            named(&self.label, "labelled", "without a label"),
            named(&self.model, "of model", "before it chose its model")
        )
    }
}

/// `false` for a lock another holds, once `Ok(true)` stands for one taken.
fn taken(refused: TryLockError) -> std::io::Result<bool> {
    match refused {
        TryLockError::WouldBlock => Ok(false),
        TryLockError::Error(cause) => Err(cause),
    }
}

/// `None` when tasks hold the place, or no one: the file then tells of a session that ended.
fn holding_session(file: &File, dir: &Path) -> std::io::Result<Option<Holder>> {
    match file.try_lock_shared().map(|()| true).or_else(taken)? {
        true => file.unlock().map(|()| None),
        false => Ok(Some(read_holder(dir))),
    }
}

/// Without a name when the session is just writing its own.
fn read_holder(dir: &Path) -> Holder {
    std::fs::read(dir.join(FILE))
        .ok()
        .and_then(|holder| serde_json::from_slice(&holder).ok())
        .unwrap_or_default()
}

/// Read alone where it cannot be written, as in a sandbox: a shared lock asks no more.
fn open_shared(dir: &Path) -> Option<File> {
    state::open_to_append(dir, FILE)
        .or_else(|_| File::open(dir.join(FILE)))
        .ok()
}

/// A task's side of the place.
pub struct Share {
    pub dir: Result<PathBuf>,
    /// The number of the session the task was started in, if any.
    pub inside: Option<String>,
    pub deadline: Deadline,
}

impl Place for Share {
    /// `None` when the task takes nothing from the session, or no place can be made.
    type Held = Option<File>;

    fn share(&self, model: &str, would_load: impl Fn() -> Result<bool>) -> Result<Option<File>> {
        let Some((dir, file)) = self
            .dir
            .as_ref()
            .ok()
            .and_then(|dir| Some((dir, open_shared(dir)?)))
        else {
            return Ok(None);
        };
        let mut takes_the_place = false;
        loop {
            let Ok(free) = file.try_lock_shared().map(|()| true).or_else(taken) else {
                return Ok(None);
            };
            let before = if free {
                if !a_session_waits(dir) {
                    return Ok(Some(file));
                }
                let _ = file.unlock();
                "a session of `ai-task run` waits for the place, before this task,".to_owned()
            } else {
                let session = read_holder(dir);
                let own = self.inside.as_deref() == Some(session.number.as_str())
                    || session.model.as_deref() == Some(model);
                takes_the_place = takes_the_place || (!own && would_load()?);
                if own || !takes_the_place {
                    return Ok(None);
                }
                session.described()
            };
            let left = self.deadline.left();
            if left.is_zero() {
                bail!(
                    "{before} when the `gateway.timeout` of {} ran out, and `{model}` would take \
                     its model's place: run the command again once the session has ended",
                    seconds(self.deadline.budget())
                );
            }
            std::thread::sleep(left.min(POLL));
        }
    }
}

fn a_session_waits(dir: &Path) -> bool {
    File::open(dir.join(NEXT)).is_ok_and(|next| {
        matches!(
            next.try_lock_shared().map(|()| true).or_else(taken),
            Ok(false)
        )
    })
}

/// Keeps a session from beginning until what it returns is dropped.
pub fn refuse_under_a_session(dir: &Path) -> Result<Option<File>> {
    let Some(file) = open_shared(dir) else {
        return Ok(None);
    };
    match file.try_lock_shared().map(|()| true).or_else(taken) {
        Ok(true) => Ok(Some(file)),
        Err(_) => Ok(None),
        Ok(false) => bail!(
            "the gateway was left running: {}, and its next request would find no gateway; run \
             the command again once it has ended",
            read_holder(dir).described()
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    const LONG: Duration = Duration::from_secs(60);
    const NONE: Duration = Duration::ZERO;

    fn within(time: Duration) -> Deadline {
        Deadline::starting_now(time)
    }

    fn holder(number: &str) -> Holder {
        Holder {
            number: number.to_owned(),
            model: None,
            label: Some("thermostat".to_owned()),
        }
    }

    fn session(dir: &Path, number: &str, time: Duration) -> Result<SessionPlace> {
        let mut place = SessionPlace::take(dir, None, holder(number), within(time))?;
        place.names_model("qwen")?;
        Ok(place)
    }

    fn share(dir: &Path, inside: Option<&str>, time: Duration) -> Share {
        Share {
            dir: Ok(dir.to_owned()),
            inside: inside.map(str::to_owned),
            deadline: within(time),
        }
    }

    fn err<T>(result: Result<T>) -> String {
        format!("{:#}", result.err().expect("refused"))
    }

    #[test]
    fn one_session_holds_the_place_and_a_second_is_told_who_does() {
        let dir = tempfile::tempdir().unwrap();
        let first = session(dir.path(), "1", NONE).unwrap();

        let told = err(session(dir.path(), "2", NONE));

        assert!(told.contains("`thermostat`"), "{told}");
        assert!(told.contains("`qwen`"), "{told}");
        assert!(told.contains("`gateway.timeout`"), "{told}");
        drop(first);
        session(dir.path(), "2", NONE).unwrap();
    }

    #[test]
    fn a_session_waits_for_the_one_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let first = session(dir.path(), "1", NONE).unwrap();
        let ending = std::thread::spawn(move || {
            std::thread::sleep(POLL);
            drop(first);
        });

        session(dir.path(), "2", LONG).unwrap();

        ending.join().unwrap();
    }

    #[test]
    fn a_session_that_waits_goes_before_the_tasks_that_come_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        let at_work = share(&root, None, NONE).share("flux", || Ok(true)).unwrap();
        let waiting = std::thread::spawn({
            let root = root.clone();
            move || session(&root, "1", LONG).unwrap()
        });

        // A task that comes finds the session before it as soon as that one waits.
        let told = loop {
            match share(&root, None, NONE).share("flux", || Ok(true)) {
                Ok(held) => drop(held),
                Err(cause) => break format!("{cause:#}"),
            }
        };

        assert!(told.contains("waits"), "{told}");
        drop(at_work);
        let session = waiting.join().unwrap();
        drop(session);
        assert!(
            share(&root, None, NONE)
                .share("flux", || Ok(true))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn a_task_inside_the_session_goes_at_once_even_when_another_session_waits() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        let first = session(&root, "1", NONE).unwrap();
        let waiting = std::thread::spawn({
            let root = root.clone();
            move || session(&root, "2", LONG).unwrap()
        });

        for _ in 0..100 {
            let inside = share(&root, Some("1"), NONE).share("flux", || Ok(true));
            assert!(inside.unwrap().is_none());
        }

        drop(first);
        waiting.join().unwrap();
    }

    #[test]
    fn a_session_begun_inside_another_is_refused_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let _outer = session(dir.path(), "1", NONE).unwrap();
        let begun = |inside| SessionPlace::take(dir.path(), inside, holder("2"), within(NONE));

        let told = err(SessionPlace::take(
            dir.path(),
            Some("1"),
            holder("2"),
            within(LONG),
        ));

        assert!(told.contains("inside"), "{told}");
        assert!(!err(begun(Some("7"))).contains("inside"));
    }

    #[test]
    fn a_number_left_by_a_session_that_ended_keeps_no_new_one_from_beginning() {
        let dir = tempfile::tempdir().unwrap();
        drop(session(dir.path(), "1", NONE).unwrap());

        SessionPlace::take(dir.path(), Some("1"), holder("2"), within(NONE)).unwrap();
    }

    #[test]
    fn tasks_share_the_place_and_a_session_waits_for_them() {
        let dir = tempfile::tempdir().unwrap();
        let never = || panic!("no session holds the place");
        let one = share(dir.path(), None, NONE).share("flux", never).unwrap();
        let two = share(dir.path(), None, NONE).share("qwen", never).unwrap();
        assert!(one.is_some() && two.is_some());

        let told = err(session(dir.path(), "1", NONE));

        assert!(told.contains("tasks at work"), "{told}");
        assert!(!told.contains("thermostat"), "{told}");
        drop(one);
        assert!(session(dir.path(), "1", NONE).is_err());
        drop(two);
        session(dir.path(), "1", NONE).unwrap();
    }

    #[test]
    fn under_a_session_a_task_that_would_load_its_model_waits_then_says_who_holds_the_place() {
        let dir = tempfile::tempdir().unwrap();
        let session = session(dir.path(), "1", NONE).unwrap();

        let told = err(share(dir.path(), None, NONE).share("flux", || Ok(true)));

        assert!(told.contains("`flux`"), "{told}");
        assert!(
            told.contains("`thermostat`") && told.contains("`qwen`"),
            "{told}"
        );
        assert!(told.contains("`gateway.timeout`"), "{told}");
        let ending = std::thread::spawn(move || {
            std::thread::sleep(POLL);
            drop(session);
        });
        let held = share(dir.path(), None, LONG).share("flux", || Ok(true));
        assert!(held.unwrap().is_some());
        ending.join().unwrap();
    }

    #[test]
    fn under_a_session_a_task_on_its_model_or_on_a_loaded_one_goes_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let _session = session(dir.path(), "1", NONE).unwrap();
        let never = || panic!("the session's own model costs it nothing");

        assert!(
            share(dir.path(), None, NONE)
                .share("qwen", never)
                .unwrap()
                .is_none()
        );
        let asked = Cell::new(0);
        let loaded = || {
            asked.set(asked.get() + 1);
            Ok(false)
        };
        assert!(
            share(dir.path(), None, NONE)
                .share("whisper", loaded)
                .unwrap()
                .is_none()
        );
        assert_eq!(asked.get(), 1);
    }

    #[test]
    fn a_task_inside_the_session_goes_at_once_and_one_with_another_number_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let _session = session(dir.path(), "1", NONE).unwrap();

        let inside = share(dir.path(), Some("1"), NONE).share("flux", || Ok(true));
        let another = share(dir.path(), Some("7"), NONE).share("flux", || Ok(true));

        assert!(inside.unwrap().is_none());
        assert!(another.is_err());
    }

    #[test]
    fn a_session_whose_model_is_not_known_yet_holds_the_place_too() {
        let dir = tempfile::tempdir().unwrap();
        let _session = SessionPlace::take(dir.path(), None, holder("1"), within(NONE)).unwrap();

        let told = err(share(dir.path(), None, NONE).share("qwen", || Ok(true)));

        assert!(told.contains("`thermostat`"), "{told}");
    }

    #[test]
    fn a_task_that_cannot_write_the_state_directory_still_sees_the_session() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let session = session(dir.path(), "1", NONE).unwrap();
        let file = dir.path().join(FILE);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)).unwrap();

        assert!(
            share(dir.path(), None, NONE)
                .share("flux", || Ok(true))
                .is_err()
        );
        drop(session);
        let held = share(dir.path(), None, NONE).share("flux", || Ok(true));
        assert!(held.unwrap().is_some());
    }

    #[test]
    fn a_task_goes_on_where_no_place_can_be_made() {
        let dir = tempfile::tempdir().unwrap();
        let no_directory = dir.path().join("a file");
        std::fs::write(&no_directory, "").unwrap();
        let without_home = Share {
            dir: Err(anyhow::anyhow!("HOME is not an absolute path")),
            ..share(dir.path(), None, NONE)
        };

        for share in [share(&no_directory, None, NONE), without_home] {
            assert!(share.share("flux", || Ok(true)).unwrap().is_none());
        }
    }

    #[test]
    fn a_stop_is_refused_under_a_session_and_keeps_one_from_beginning_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let running = session(dir.path(), "1", NONE).unwrap();

        let told = err(refuse_under_a_session(dir.path()));

        assert!(
            told.contains("`thermostat`") && told.contains("`qwen`"),
            "{told}"
        );
        drop(running);
        let stopping = refuse_under_a_session(dir.path()).unwrap();
        assert!(stopping.is_some());
        assert!(session(dir.path(), "2", NONE).is_err());
    }

    #[test]
    fn a_task_at_work_refuses_no_stop_by_itself() {
        let dir = tempfile::tempdir().unwrap();
        let _task = share(dir.path(), None, NONE)
            .share("flux", || Ok(true))
            .unwrap();

        assert!(refuse_under_a_session(dir.path()).unwrap().is_some());
    }
}
