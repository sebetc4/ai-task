use std::fs::{File, TryLockError};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Result, bail};
use serde::Serialize;

use crate::application::Turns;
use crate::domain::model::Model;
use crate::domain::queue::{Begun, Demand, InPlace, Level, Queue, State, elapsed};
use crate::infrastructure::deadline::{Deadline, seconds};
use crate::infrastructure::gateway::Gateway;
use crate::infrastructure::relay::random_hexadecimal;
use crate::infrastructure::state;

const FOLDER: &str = "queue";

/// Locked by whoever reads the queue or changes it; holds the model in place and since when.
const LOCK: &str = "lock";

/// Past it, the next request of a session refused is another, and waits as such.
const ASKED_AGAIN_WITHIN: Duration = Duration::from_secs(60);

pub const LOOK: Duration = Duration::from_millis(100);

/// A demand in the queue until it is dropped, or its process ends.
#[derive(Debug)]
pub struct Ticket {
    folder: PathBuf,
    /// Kept locked, which tells the others that the demand still stands. `None` where it cannot be
    /// written, as in a sandbox: the demand waits for the others, and is not seen.
    file: Option<File>,
    demand: Demand,
    refused: Option<Refused>,
}

/// A request of a session, which its client is to ask again.
#[derive(Debug, Clone, Copy)]
struct Refused {
    asked: SystemTime,
    at: SystemTime,
}

impl Ticket {
    /// Its turn on the gateway, with the time it was waited for, none when it came at once. The gateway
    /// may have stopped or restarted meanwhile: it is found again, or started.
    pub fn at_its_turn(
        dir: &Path,
        demand: Demand,
        gateway: &Gateway,
    ) -> Result<(Ticket, Duration)> {
        let start = Instant::now();
        let mut ticket = Ticket::enter(dir, demand);
        ticket.wait(gateway.deadline())?;
        if ticket.demand.level == Level::Background {
            gateway.renew_deadline();
        }
        let waited = waited_since(start);
        if !waited.is_zero() {
            gateway.find_again(|| Ok(dir.to_owned()))?;
        }
        Ok((ticket, waited))
    }

    pub fn enter(dir: &Path, demand: Demand) -> Ticket {
        let folder = dir.join(FOLDER);
        let _whole = lock(&folder);
        let file = state::open_to_write(&folder, &demand.number)
            .and_then(|file| {
                file.try_lock()?;
                write(&file, &demand)?;
                Ok(file)
            })
            .ok();
        Ticket {
            folder,
            file,
            demand,
            refused: None,
        }
    }

    /// Whether the others wait for it as it waits for them.
    pub fn is_seen(&self) -> bool {
        self.file.is_some()
    }

    /// A request of a session at rest, asked at `asked`, or since the first try of one refused.
    pub fn ask(&mut self, asked: SystemTime, now: SystemTime) {
        if self.demand.state == State::Waiting {
            return;
        }
        let _whole = lock(&self.folder);
        let again = self
            .refused
            .filter(|refused| elapsed(refused.at, now) < ASKED_AGAIN_WITHIN);
        self.demand.state = State::Waiting;
        self.demand.since = again.map_or(asked, |refused| refused.asked);
        self.write();
    }

    /// `None` once the turn is taken, else whom it waits for.
    pub fn take(&mut self, now: SystemTime) -> Option<Demand> {
        let whole = lock(&self.folder)?;
        let queue = read_locked(&self.folder);
        if let Some(before) = queue.before(&self.demand, now) {
            return Some(before.clone());
        }
        self.refused = None;
        self.demand.state = State::Running;
        self.demand.since = now;
        if self.demand.is_session() && self.demand.begun.is_none() {
            self.demand.begun = Some(Begun { at: now, tokens: 0 });
        }
        self.write();
        let in_place = queue.in_place.map(|in_place| in_place.model);
        if self.demand.takes_the_place && in_place.as_ref() != Some(&self.demand.model) {
            let in_place = InPlace {
                model: self.demand.model.clone(),
                since: now,
            };
            // Where it cannot be written, the others go by the one before it.
            let _ = write(&whole, &in_place);
        }
        None
    }

    /// A background demand waits for as long as it takes.
    fn wait(&mut self, deadline: Deadline) -> Result<()> {
        let bounded = self.demand.level > Level::Background;
        while let Some(before) = self.take(SystemTime::now()) {
            let left = deadline.left();
            if bounded && left.is_zero() {
                bail!(
                    "{} went before this {} when the `gateway.timeout` of {} ran out: `ai-task \
                     queue` tells what runs and what waits; run the command again later, or with \
                     `--priority background` to have it wait as long as it takes",
                    described(&before),
                    self.demand.task,
                    seconds(deadline.budget())
                );
            }
            std::thread::sleep(if bounded { left.min(LOOK) } else { LOOK });
        }
        Ok(())
    }

    /// Between two turns of a session, `tokens` being those its last answer counts, when it does. The
    /// most are kept: a client also asks small requests beside its conversation.
    pub fn rest(&mut self, tokens: Option<u64>) {
        let _whole = lock(&self.folder);
        self.demand.state = State::Resting;
        if let (Some(begun), Some(tokens)) = (&mut self.demand.begun, tokens) {
            begun.tokens = begun.tokens.max(tokens);
        }
        self.write();
    }

    /// A session's request no longer waits; `asked_again` when its client is to ask it again.
    pub fn withdraw(&mut self, now: SystemTime, asked_again: bool) {
        self.refused = asked_again.then_some(Refused {
            asked: self.demand.since,
            at: now,
        });
        self.rest(None);
    }

    /// One that cannot be written keeps what it last told the others.
    fn write(&self) {
        if let Some(file) = &self.file {
            let _ = write(file, &self.demand);
        }
    }
}

impl Drop for Ticket {
    /// Closing it is not enough: a program being started holds a copy of it until it runs.
    fn drop(&mut self) {
        if let Some(file) = &self.file {
            let _ = file.unlock();
        }
    }
}

/// None for a turn that came at once.
pub fn waited_since(start: Instant) -> Duration {
    Some(start.elapsed())
        .filter(|waited| *waited >= LOOK)
        .unwrap_or_default()
}

/// Over what it holds, cut after: a full disk leaves that as it was.
fn write(file: &File, content: &impl Serialize) -> std::io::Result<()> {
    let content = serde_json::to_vec(content)?;
    file.write_all_at(&content, 0)?;
    file.set_len(content.len() as u64)
}

/// `None` where there is no queue, and none can be made. Opened to be read alone where it cannot be
/// written: a lock asks no more.
fn lock(folder: &Path) -> Option<File> {
    let whole = state::open_to_write(folder, LOCK)
        .or_else(|_| File::open(folder.join(LOCK)))
        .ok()?;
    whole.lock().ok()?;
    Some(whole)
}

pub fn read(dir: &Path) -> Queue {
    let folder = dir.join(FOLDER);
    let _whole = lock(&folder);
    read_locked(&folder)
}

/// The session of this number, once begun and until it ends.
pub fn session(dir: &Path, number: &str) -> Option<Demand> {
    let mut demands = read(dir).demands.into_iter();
    demands.find(|demand| demand.begun.is_some() && demand.number == number)
}

fn read_locked(folder: &Path) -> Queue {
    let in_place = std::fs::read(folder.join(LOCK)).ok();
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    Queue {
        demands: files
            .filter(|file| file.file_name() != LOCK)
            .filter_map(|file| read_demand(&file.path()))
            .collect(),
        in_place: in_place.and_then(|in_place| serde_json::from_slice(&in_place).ok()),
    }
}

/// `None` for the file of a demand that ended, which is removed.
fn read_demand(path: &Path) -> Option<Demand> {
    match File::open(path).ok()?.try_lock_shared() {
        Err(TryLockError::WouldBlock) => serde_json::from_slice(&std::fs::read(path).ok()?).ok(),
        Err(TryLockError::Error(_)) => None,
        Ok(()) => {
            let _ = std::fs::remove_file(path);
            None
        }
    }
}

/// What the demands of one command are, but for the model of each.
#[derive(Debug, Clone)]
pub struct Asking {
    pub task: &'static str,
    pub level: Level,
    pub label: Option<String>,
    /// The number of the session it was started in.
    pub inside: Option<String>,
}

impl Asking {
    pub fn of(&self, model: &Model) -> Result<Demand> {
        Ok(Demand {
            number: random_hexadecimal::<8>()?,
            pid: std::process::id(),
            task: self.task.to_owned(),
            level: self.level,
            model: model.id.clone(),
            takes_the_place: model.takes_the_place(),
            label: self.label.clone(),
            inside: self.inside.clone(),
            state: State::Waiting,
            since: SystemTime::now(),
            begun: None,
        })
    }
}

/// A task's side of the queue.
pub struct TaskTurns<'a> {
    pub dir: Option<PathBuf>,
    pub asking: Asking,
    pub gateway: &'a Gateway<'a>,
}

impl Turns for TaskTurns<'_> {
    /// `None` without a directory for the queue.
    type Turn = Option<Ticket>;

    fn wait(&self, model: &Model) -> Result<(Option<Ticket>, Duration)> {
        let Some(dir) = &self.dir else {
            return Ok((None, Duration::ZERO));
        };
        let (ticket, waited) = Ticket::at_its_turn(dir, self.asking.of(model)?, self.gateway)?;
        Ok((Some(ticket), waited))
    }
}

/// Keeps the queue empty until what it returns is dropped.
pub fn close(dir: &Path) -> Result<Option<File>> {
    let folder = dir.join(FOLDER);
    let whole = lock(&folder);
    if let Some(demand) = read_locked(&folder).in_order(SystemTime::now()).first() {
        bail!(
            "the gateway was left running: {} is in the queue, and would find no gateway; run the \
             command again once `ai-task queue` tells it has ended",
            described(demand)
        );
    }
    Ok(whole)
}

fn described(demand: &Demand) -> String {
    let label = demand.label.as_ref();
    let labelled = label.filter(|_| demand.is_session());
    let labelled = labelled.map_or(String::new(), |label| format!(" labelled `{label}`"));
    format!(
        "the {}{labelled} of model `{}`, of PID {},",
        demand.task, demand.model, demand.pid
    )
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    /// Waiting since the second its number tells.
    fn image(number: u64) -> Demand {
        Demand {
            number: number.to_string(),
            pid: 4242,
            task: "image".to_owned(),
            level: Level::Normal,
            model: "flux".to_owned(),
            takes_the_place: true,
            label: None,
            inside: None,
            state: State::Waiting,
            since: at(number),
            begun: None,
        }
    }

    fn session(number: u64) -> Demand {
        Demand {
            task: "session".to_owned(),
            model: "qwen".to_owned(),
            label: Some("thermostat".to_owned()),
            ..image(number)
        }
    }

    fn enter(dir: &Path, demand: Demand) -> Ticket {
        Ticket::enter(dir, demand)
    }

    /// The number of the one it waits for.
    fn waits_for(ticket: &mut Ticket, now: u64) -> Option<String> {
        ticket.take(at(now)).map(|before| before.number)
    }

    fn numbers(dir: &Path) -> Vec<String> {
        let mut numbers: Vec<String> = read(dir)
            .demands
            .into_iter()
            .map(|demand| demand.number)
            .collect();
        numbers.sort();
        numbers
    }

    fn files(dir: &Path) -> usize {
        std::fs::read_dir(dir.join(FOLDER)).unwrap().count()
    }

    fn told<T>(result: Result<T>) -> String {
        format!("{:#}", result.err().expect("refused"))
    }

    #[test]
    fn a_demand_goes_once_the_one_before_it_is_dropped_whose_file_is_then_removed() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = enter(dir.path(), image(1));
        let mut second = enter(dir.path(), image(2));

        assert_eq!(waits_for(&mut second, 3), Some("1".to_owned()));
        assert_eq!(waits_for(&mut first, 3), None);
        assert_eq!(waits_for(&mut second, 3), Some("1".to_owned()));
        assert_eq!(numbers(dir.path()), ["1", "2"]);
        assert_eq!(files(dir.path()), 3);

        drop(first);

        assert_eq!(waits_for(&mut second, 3), None);
        assert_eq!(files(dir.path()), 2);
        drop(second);
        assert_eq!(numbers(dir.path()), [""; 0]);
    }

    #[test]
    fn a_demand_dropped_is_gone_even_while_a_program_being_started_holds_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let ticket = enter(dir.path(), image(1));
        let as_a_child_before_it_runs = ticket.file.as_ref().unwrap().try_clone().unwrap();

        drop(ticket);

        assert_eq!(numbers(dir.path()), [""; 0]);
        drop(as_a_child_before_it_runs);
    }

    #[test]
    fn the_queue_reads_back_what_each_demand_wrote_and_the_model_in_place_since_when() {
        let dir = tempfile::tempdir().unwrap();
        let in_place = || read(dir.path()).in_place.map(|it| (it.model, it.since));
        assert_eq!(in_place(), None);
        let mut running = enter(dir.path(), image(1));

        assert_eq!(read(dir.path()).demands, [image(1)]);
        assert_eq!(waits_for(&mut running, 5), None);

        let queue = read(dir.path());
        assert_eq!(
            queue.demands,
            [Demand {
                state: State::Running,
                since: at(5),
                ..image(1)
            }]
        );
        assert_eq!(in_place(), Some(("flux".to_owned(), at(5))));
        drop(running);
        assert_eq!(waits_for(&mut enter(dir.path(), image(4)), 5_000), None);
        assert_eq!(in_place(), Some(("flux".to_owned(), at(5))));
        assert_eq!(waits_for(&mut enter(dir.path(), session(2)), 6), None);
        assert_eq!(in_place(), Some(("qwen".to_owned(), at(6))));
        let beside = Demand {
            takes_the_place: false,
            model: "embedder".to_owned(),
            ..image(3)
        };
        assert_eq!(waits_for(&mut enter(dir.path(), beside), 7), None);
        assert_eq!(in_place(), Some(("qwen".to_owned(), at(6))));
    }

    #[test]
    fn a_session_begins_at_its_first_turn_and_keeps_its_tokens_until_an_answer_counts_others() {
        let dir = tempfile::tempdir().unwrap();
        let mut ticket = enter(dir.path(), session(1));
        let now = || read(dir.path()).demands.remove(0);
        let begun = |tokens| Some(Begun { at: at(5), tokens });
        let small_request_beside_its_conversation = Some(20);

        assert_eq!(waits_for(&mut ticket, 5), None);
        assert_eq!((now().state, now().begun), (State::Running, begun(0)));

        ticket.rest(Some(900));
        assert_eq!((now().state, now().begun), (State::Resting, begun(900)));

        for tokens in [None, small_request_beside_its_conversation] {
            ticket.ask(at(9), at(9));
            assert_eq!(waits_for(&mut ticket, 9), None);
            assert_eq!((now().state, now().since), (State::Running, at(9)));
            ticket.rest(tokens);
            assert_eq!((now().state, now().begun), (State::Resting, begun(900)));
        }
    }

    #[test]
    fn a_session_waits_since_its_request_was_asked_and_since_the_first_try_of_one_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut ticket = enter(dir.path(), session(1));
        assert_eq!(waits_for(&mut ticket, 2), None);
        ticket.rest(None);
        let interactive = |number| Demand {
            level: Level::Interactive,
            ..image(number)
        };
        let mut before = enter(dir.path(), interactive(3));
        assert_eq!(waits_for(&mut before, 3), None);
        let session = || {
            let demands = read(dir.path()).demands;
            let session = demands.into_iter().find(|demand| demand.number == "1");
            session.map(|session| (session.state, session.since))
        };
        let waiting_since = |seconds| Some((State::Waiting, at(seconds)));

        ticket.ask(at(10), at(12));
        assert_eq!(session(), waiting_since(10));
        ticket.ask(at(11), at(13));
        assert_eq!(waits_for(&mut ticket, 13), Some("3".to_owned()));
        assert_eq!(session(), waiting_since(10));

        ticket.withdraw(at(20), true);
        assert_eq!(session().unwrap().0, State::Resting);
        ticket.ask(at(79), at(79));
        assert_eq!(session(), waiting_since(10));

        ticket.withdraw(at(80), true);
        ticket.ask(at(140), at(140));
        assert_eq!(session(), waiting_since(140));

        ticket.withdraw(at(141), false);
        assert_eq!(session().unwrap().0, State::Resting);
        ticket.ask(at(142), at(142));
        assert_eq!(session(), waiting_since(142));

        ticket.withdraw(at(143), true);
        drop(before);
        ticket.ask(at(144), at(144));
        assert_eq!(waits_for(&mut ticket, 144), None);
        ticket.rest(None);
        ticket.ask(at(145), at(145));
        assert_eq!(session(), waiting_since(145));
    }

    #[test]
    fn a_wait_ends_with_the_one_before_it_whatever_the_deadline_of_a_background_demand() {
        let dir = tempfile::tempdir().unwrap();
        for (level, time) in [
            (Level::Background, Duration::ZERO),
            (Level::Normal, Duration::from_secs(60)),
        ] {
            let mut first = enter(dir.path(), image(1));
            assert_eq!(waits_for(&mut first, 2), None);
            let mut second = enter(dir.path(), Demand { level, ..image(2) });
            let ending = std::thread::spawn(move || {
                std::thread::sleep(LOOK);
                drop(first);
            });

            second.wait(Deadline::starting_now(time)).unwrap();

            assert_eq!(numbers(dir.path()), ["2"]);
            ending.join().unwrap();
        }
    }

    #[test]
    fn a_wait_past_its_deadline_says_who_went_before_and_what_to_do() {
        let dir = tempfile::tempdir().unwrap();
        let mut ticket = enter(dir.path(), session(1));
        ticket.take(at(2));
        ticket.rest(None);

        let deadline = Deadline::starting_now(Duration::ZERO);
        let told = told(enter(dir.path(), session(2)).wait(deadline));

        for part in [
            "session",
            "`thermostat`",
            "`qwen`",
            "4242",
            "`gateway.timeout`",
            "`ai-task queue`",
            "`--priority background`",
        ] {
            assert!(told.contains(part), "{part}: {told}");
        }
    }

    #[test]
    fn of_many_that_come_at_once_none_is_lost_and_no_two_go_together() {
        let dir = tempfile::tempdir().unwrap();
        let at_work = AtomicUsize::new(0);
        let served = AtomicUsize::new(0);

        std::thread::scope(|scope| {
            for number in 0..8 {
                let (dir, at_work, served) = (dir.path(), &at_work, &served);
                scope.spawn(move || {
                    let mut ticket = enter(dir, image(number));
                    while ticket.take(at(100)).is_some() {
                        std::thread::yield_now();
                    }
                    assert_eq!(at_work.fetch_add(1, Ordering::SeqCst), 0);
                    std::thread::sleep(Duration::from_millis(1));
                    served.fetch_add(1, Ordering::SeqCst);
                    at_work.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });

        assert_eq!(served.into_inner(), 8);
        assert_eq!(numbers(dir.path()), [""; 0]);
    }

    #[test]
    fn a_demand_that_cannot_be_written_waits_for_the_others_unseen() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = enter(dir.path(), image(1));
        first.take(at(2));
        let folder = dir.path().join(FOLDER);
        let writable = |mode| {
            std::fs::set_permissions(&folder, PermissionsExt::from_mode(mode)).unwrap();
        };
        writable(0o500);

        let mut unseen = enter(dir.path(), image(2));

        assert!(first.is_seen() && !unseen.is_seen());
        assert_eq!(waits_for(&mut unseen, 3), Some("1".to_owned()));
        assert_eq!(numbers(dir.path()), ["1"]);
        drop(first);
        assert_eq!(waits_for(&mut unseen, 3), None);
        writable(0o700);
    }

    #[test]
    fn a_demand_goes_on_where_no_queue_can_be_made() {
        let dir = tempfile::tempdir().unwrap();
        let no_directory = dir.path().join("a file");
        std::fs::write(&no_directory, "").unwrap();

        assert_eq!(waits_for(&mut enter(&no_directory, image(1)), 2), None);
        assert!(close(&no_directory).unwrap().is_none());
    }

    #[test]
    fn the_queue_is_written_for_the_user_alone() {
        let dir = tempfile::tempdir().unwrap();
        let _ticket = enter(dir.path(), image(1));

        let mode = |path: PathBuf| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(dir.path().join(FOLDER)), 0o700);
        for name in ["1", LOCK] {
            assert_eq!(mode(dir.path().join(FOLDER).join(name)), 0o600, "{name}");
        }
    }

    #[test]
    fn a_queue_that_holds_a_demand_is_not_closed_and_once_closed_none_enters() {
        let dir = tempfile::tempdir().unwrap();
        let ticket = enter(dir.path(), session(1));

        let told = told(close(dir.path()));

        assert!(
            told.contains("`thermostat`") && told.contains("`qwen`"),
            "{told}"
        );
        drop(ticket);
        let closed = close(dir.path()).unwrap();
        assert!(closed.is_some());
        let whole = File::open(dir.path().join(FOLDER).join(LOCK)).unwrap();
        assert!(matches!(
            whole.try_lock_shared(),
            Err(TryLockError::WouldBlock)
        ));
        drop(closed);
        // Comes once no program being started holds a copy of it.
        whole.lock_shared().unwrap();
    }
}
