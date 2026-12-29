use std::cmp::{Ordering, Reverse};
use std::fmt;
use std::str::FromStr;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::domain::session;

/// Past it, a session's request goes before all: its client gives up at 300 s.
const HELD_TOO_LONG: Duration = Duration::from_secs(180);

/// Longer than a normal demand waits by default, so that those that came before have gone.
const BACKGROUND_RISES: Duration = Duration::from_secs(600);

/// Past it, a normal task goes at a rest of an interactive session, before its own time runs out.
const NORMAL_PASSES: Duration = Duration::from_secs(180);

const LOAD: Duration = Duration::from_secs(15);

const TOKENS_READ_A_SECOND: u64 = 15_000;

/// A model keeps the place this many times what its leaving costs, for the demands of its level.
const STAYS_ITS_COST: u32 = 10;

/// Whatever it costs, so that a normal demand has time to work once its turn comes.
const STAYS_AT_MOST: Duration = Duration::from_secs(300);

/// From the lowest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Background,
    Normal,
    Interactive,
}

impl FromStr for Level {
    type Err = String;

    fn from_str(text: &str) -> Result<Level, String> {
        [Level::Interactive, Level::Normal, Level::Background]
            .into_iter()
            .find(|level| level.to_string() == text)
            .ok_or_else(|| {
                format!("`{text}` is no level: write `interactive`, `normal` or `background`")
            })
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Level::Interactive => "interactive",
            Level::Normal => "normal",
            Level::Background => "background",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Waiting,
    Running,
    /// A session's, between two of its requests.
    Resting,
}

/// A session that had its first turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Begun {
    pub at: SystemTime,
    /// Those its model reads again once another took its place.
    pub tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Demand {
    /// Drawn at random; a session's is given to its commands as `AI_TASK_SESSION`.
    pub number: String,
    pub pid: u32,
    pub task: String,
    pub level: Level,
    pub model: String,
    pub takes_the_place: bool,
    pub label: Option<String>,
    /// The number of the session it was started in.
    pub inside: Option<String>,
    pub state: State,
    /// It began to wait, or to run.
    pub since: SystemTime,
    pub begun: Option<Begun>,
}

impl Demand {
    fn excludes(&self, other: &Demand) -> bool {
        self.model == other.model || (self.takes_the_place && other.takes_the_place)
    }

    pub fn is_session(&self) -> bool {
        self.task == session::TASK
    }

    pub fn is_held(&self) -> bool {
        self.begun.is_some() && self.state == State::Waiting
    }

    fn waited(&self, now: SystemTime) -> Duration {
        elapsed(self.since, now)
    }

    fn is_held_too_long(&self, now: SystemTime) -> bool {
        self.is_held() && self.waited(now) >= HELD_TOO_LONG
    }

    fn risen_level(&self, now: SystemTime) -> Level {
        match self.level {
            Level::Background if self.waited(now) >= BACKGROUND_RISES => Level::Normal,
            level => level,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InPlace {
    pub model: String,
    pub since: SystemTime,
}

#[derive(Debug, Default)]
pub struct Queue {
    pub demands: Vec<Demand>,
    /// By the last demand that took the place.
    pub in_place: Option<InPlace>,
}

impl Queue {
    /// Whom `demand` waits for: `None` when its turn has come.
    pub fn before(&self, demand: &Demand, now: SystemTime) -> Option<&Demand> {
        self.keeping_out(demand, now).or_else(|| {
            self.excluded_by(demand).find(|other| {
                other.state == State::Waiting
                    && self.rank(other, now) > self.rank(demand, now)
                    && self.keeping_out(other, now).is_none()
            })
        })
    }

    /// Those under way, then those that wait, in the order they would go.
    pub fn in_order(&self, now: SystemTime) -> Vec<&Demand> {
        let mut demands: Vec<&Demand> = self.demands.iter().collect();
        demands.sort_by_key(|demand| {
            let under_way = match demand.state {
                State::Running => 0,
                State::Resting => 1,
                State::Waiting if demand.is_held() => 2,
                State::Waiting => 3,
            };
            (under_way, Reverse(self.rank(demand, now)))
        });
        demands
    }

    fn excluded_by(&self, demand: &Demand) -> impl Iterator<Item = &Demand> {
        self.demands
            .iter()
            .filter(move |other| other.number != demand.number && other.excludes(demand))
    }

    /// The one under way that `demand` waits for, whoever waits beside it.
    fn keeping_out(&self, demand: &Demand, now: SystemTime) -> Option<&Demand> {
        self.excluded_by(demand).find(|other| match other.state {
            State::Running => true,
            State::Resting => !self.lets_by(other, demand, now),
            // It began: no other session of its level or below does until it ends.
            State::Waiting => {
                other.is_held()
                    && demand.is_session()
                    && !demand.is_held()
                    && demand.level <= other.level
            }
        })
    }

    fn lets_by(&self, session: &Demand, demand: &Demand, now: SystemTime) -> bool {
        if demand.is_session() {
            return demand.level > session.level || demand.is_held_too_long(now);
        }
        let level = match demand.level {
            Level::Normal if demand.waited(now) >= NORMAL_PASSES => {
                session.level.max(Level::Normal)
            }
            _ => demand.risen_level(now),
        };
        demand.inside.as_ref() == Some(&session.number)
            || match level.cmp(&session.level) {
                Ordering::Greater => true,
                Ordering::Equal => {
                    demand.model == session.model || self.may_have_the_place(demand, now)
                }
                Ordering::Less => false,
            }
    }

    /// The greatest goes first.
    fn rank<'d>(&self, demand: &'d Demand, now: SystemTime) -> impl Ord + use<'d> {
        (
            demand.is_held_too_long(now),
            demand.risen_level(now),
            self.may_have_the_place(demand, now),
            Reverse((demand.since, &demand.number)),
        )
    }

    /// Among the demands of one level.
    fn may_have_the_place(&self, demand: &Demand, now: SystemTime) -> bool {
        self.in_place.as_ref().is_none_or(|in_place| {
            demand.model == in_place.model
                || elapsed(in_place.since, now) >= self.stay_of(&in_place.model)
        })
    }

    fn stay_of(&self, model: &str) -> Duration {
        let sessions = self.demands.iter().filter(|demand| demand.model == model);
        let tokens = sessions.filter_map(|session| Some(session.begun?.tokens));
        let read = Duration::from_millis(tokens.max().unwrap_or(0) * 1_000 / TOKENS_READ_A_SECOND);
        ((LOAD + read) * STAYS_ITS_COST).min(STAYS_AT_MOST)
    }
}

/// None under a clock set back.
pub fn elapsed(since: SystemTime, now: SystemTime) -> Duration {
    now.duration_since(since).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHAT: &str = "qwen";
    const PAINTER: &str = "flux";

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    /// An image waiting since the second its number tells.
    fn image(number: u64, level: Level) -> Demand {
        Demand {
            number: number.to_string(),
            pid: 1,
            task: "image".to_owned(),
            level,
            model: PAINTER.to_owned(),
            takes_the_place: true,
            label: None,
            inside: None,
            state: State::Waiting,
            since: at(number),
            begun: None,
        }
    }

    fn text(number: u64, level: Level) -> Demand {
        Demand {
            task: "text".to_owned(),
            model: CHAT.to_owned(),
            ..image(number, level)
        }
    }

    fn session(number: u64, level: Level) -> Demand {
        Demand {
            task: "session".to_owned(),
            ..text(number, level)
        }
    }

    fn running(demand: Demand) -> Demand {
        Demand {
            state: State::Running,
            ..demand
        }
    }

    /// Its request waiting since the second its number tells.
    fn held(session: Demand, tokens: u64) -> Demand {
        Demand {
            begun: Some(Begun { at: at(0), tokens }),
            ..session
        }
    }

    fn resting(session: Demand, tokens: u64) -> Demand {
        Demand {
            state: State::Resting,
            ..held(session, tokens)
        }
    }

    /// The model in place since the second 0.
    fn queue(demands: &[Demand], model: &str) -> Queue {
        Queue {
            demands: demands.to_vec(),
            in_place: Some(InPlace {
                model: model.to_owned(),
                since: at(0),
            }),
        }
    }

    /// The number of the one demand that goes, `None` when none does.
    fn goes(queue: &Queue, now: u64) -> Option<&str> {
        let mut going = queue.demands.iter().filter(|demand| {
            demand.state == State::Waiting && queue.before(demand, at(now)).is_none()
        });
        let first = going.next();
        assert_eq!(going.next(), None, "two at once");
        first.map(|demand| demand.number.as_str())
    }

    use Level::{Background, Interactive, Normal};

    #[test]
    fn a_level_reads_back_and_another_word_is_refused_with_the_three() {
        for level in [Background, Normal, Interactive] {
            assert_eq!(level.to_string().parse(), Ok(level));
        }
        let told = "urgent".parse::<Level>().unwrap_err();
        for level in ["`urgent`", "`interactive`", "`normal`", "`background`"] {
            assert!(told.contains(level), "{told}");
        }
    }

    #[test]
    fn a_demand_alone_goes_at_once() {
        assert_eq!(goes(&queue(&[image(1, Background)], CHAT), 1), Some("1"));
    }

    #[test]
    fn of_two_levels_the_higher_goes_first_whoever_came_first() {
        for (lower, higher) in [
            (Background, Normal),
            (Background, Interactive),
            (Normal, Interactive),
        ] {
            let demands = [text(1, lower), image(2, higher)];

            assert_eq!(goes(&queue(&demands, CHAT), 3), Some("2"), "{higher}");
        }
    }

    #[test]
    fn nothing_goes_while_another_runs_and_it_names_that_one() {
        let queue = queue(
            &[
                running(text(1, Background)),
                image(2, Interactive),
                held(session(3, Normal), 0),
            ],
            CHAT,
        );

        assert_eq!(goes(&queue, 900), None);
        let before = queue.before(&queue.demands[1], at(900));
        assert_eq!(before, Some(&queue.demands[0]));
    }

    #[test]
    fn a_model_beside_the_others_is_excluded_by_its_own_demands_alone() {
        let vectors = |number, level| Demand {
            model: "embedder".to_owned(),
            takes_the_place: false,
            ..image(number, level)
        };
        let alone = |other: Demand, now| {
            queue(&[other, vectors(5, Background)], CHAT)
                .before(&vectors(5, Background), at(now))
                .is_none()
        };

        assert!(alone(running(text(1, Interactive)), 6));
        assert!(alone(resting(session(1, Interactive), 0), 6));
        assert!(alone(image(1, Interactive), 6));
        assert!(!alone(running(vectors(1, Background)), 6));
        assert!(!alone(vectors(1, Background), 6));
        assert!(!alone(vectors(9, Interactive), 9));
    }

    #[test]
    fn at_one_level_the_demands_of_the_model_in_place_go_first_each_in_its_order() {
        let demands = [image(1, Normal), text(3, Normal), text(2, Normal)];

        assert_eq!(goes(&queue(&demands, CHAT), 4), Some("2"));
        assert_eq!(goes(&queue(&demands, PAINTER), 4), Some("1"));
        assert_eq!(goes(&queue(&demands, "another"), 4), Some("1"));
        let none_in_place = Queue {
            in_place: None,
            ..queue(&demands, CHAT)
        };
        assert_eq!(goes(&none_in_place, 4), Some("1"));
    }

    #[test]
    fn a_model_keeps_the_place_for_ten_loads_then_the_one_that_came_first_goes() {
        let demands = [image(1, Normal), text(2, Normal)];

        assert_eq!(goes(&queue(&demands, CHAT), 149), Some("2"));
        assert_eq!(goes(&queue(&demands, CHAT), 150), Some("1"));
        let later = [image(3, Normal), text(2, Normal)];
        assert_eq!(goes(&queue(&later, CHAT), 400), Some("2"));
    }

    #[test]
    fn two_models_whose_demands_all_wait_change_places_once_in_ten_loads() {
        let mut queue = queue(&[], CHAT);
        for number in 0..24 {
            let asks = [text, image][number as usize % 2];
            queue.demands.push(asks(number, Normal));
        }
        let (mut now, mut changes) = (24, 0);

        while let Some(number) = goes(&queue, now).map(str::to_owned) {
            let place = queue
                .demands
                .iter()
                .position(|demand| demand.number == number);
            let demand = queue.demands.remove(place.unwrap());
            let in_place = queue.in_place.as_mut().unwrap();
            if demand.model != in_place.model {
                changes += 1;
                *in_place = InPlace {
                    model: demand.model,
                    since: at(now),
                };
            }
            now += 15;
        }

        assert_eq!(changes, 3);
        assert_eq!(queue.demands, []);
    }

    #[test]
    fn a_background_demand_rises_to_normal_after_ten_minutes_and_no_higher() {
        let demands = [text(1, Background), text(500, Normal)];

        assert_eq!(goes(&queue(&demands, CHAT), 600), Some("500"));
        assert_eq!(goes(&queue(&demands, CHAT), 601), Some("1"));
        let above = [text(1, Background), text(500, Interactive)];
        assert_eq!(goes(&queue(&above, CHAT), 9_000), Some("500"));
        let normal = [text(1, Normal), text(500, Interactive)];
        assert_eq!(goes(&queue(&normal, CHAT), 9_000), Some("500"));
    }

    #[test]
    fn a_session_at_rest_lets_a_higher_demand_by_at_once_and_keeps_a_lower_one_waiting() {
        let rests = resting(session(1, Normal), 500_000);

        for passes in [image(2, Interactive), session(2, Interactive)] {
            let demands = [rests.clone(), passes];
            assert_eq!(goes(&queue(&demands, CHAT), 3), Some("2"));
        }
        let lower = [rests, text(2, Background)];
        assert_eq!(goes(&queue(&lower, CHAT), 601), None);
        assert_eq!(goes(&queue(&lower, CHAT), 602), Some("2"));
    }

    #[test]
    fn an_interactive_session_at_rest_lets_a_normal_task_by_once_it_waited_three_minutes() {
        let behind = |demand: Demand| [resting(session(1, Interactive), 0), demand];

        for task in [text(2, Normal), image(2, Normal)] {
            let demands = behind(task);
            assert_eq!(goes(&queue(&demands, CHAT), 181), None);
            assert_eq!(goes(&queue(&demands, CHAT), 182), Some("2"));
        }
        let demands = behind(image(2, Normal));
        let mut just_loaded = queue(&demands, CHAT);
        just_loaded.in_place.as_mut().unwrap().since = at(180);
        assert_eq!(goes(&just_loaded, 329), None);
        assert_eq!(goes(&just_loaded, 330), Some("2"));
        for never in [text(2, Background), session(2, Normal)] {
            assert_eq!(goes(&queue(&behind(never), CHAT), 9_000), None);
        }
    }

    #[test]
    fn a_session_at_rest_lets_its_level_by_on_its_model_at_once_on_another_for_its_tokens() {
        let rests = |tokens| resting(session(1, Normal), tokens);

        let same = [rests(500_000), text(2, Normal)];
        assert_eq!(goes(&queue(&same, CHAT), 3), Some("2"));
        for (tokens, stays) in [(0, 150), (112_500, 225), (524_288, 300)] {
            let demands = [rests(tokens), image(2, Normal)];
            let queue = queue(&demands, CHAT);

            assert_eq!(goes(&queue, stays - 1), None, "{tokens}");
            assert_eq!(goes(&queue, stays), Some("2"), "{tokens}");
        }
        let already_gone = [rests(500_000), image(2, Normal)];
        assert_eq!(goes(&queue(&already_gone, PAINTER), 3), Some("2"));
        assert_eq!(goes(&queue(&same, PAINTER), 3), Some("2"));
    }

    #[test]
    fn a_session_at_rest_keeps_another_of_its_level_or_below_waiting_until_it_ends() {
        for (level, other) in [
            (Normal, Normal),
            (Normal, Background),
            (Background, Background),
        ] {
            let demands = [resting(session(1, level), 0), session(2, other)];

            assert_eq!(goes(&queue(&demands, CHAT), 9_000), None, "{other}");
        }
    }

    #[test]
    fn a_session_held_keeps_another_of_its_level_or_below_from_beginning_however_old() {
        for (level, other, first) in [
            (Normal, Normal, "160"),
            (Background, Background, "160"),
            (Normal, Interactive, "1"),
        ] {
            let demands = [held(session(160, level), 0), session(1, other)];

            assert_eq!(goes(&queue(&demands, CHAT), 170), Some(first), "{other}");
        }
        let risen = [held(session(700, Background), 0), session(1, Background)];
        assert_eq!(goes(&queue(&risen, CHAT), 710), Some("700"));
    }

    #[test]
    fn a_session_that_waits_for_another_keeps_no_task_behind_it() {
        let demands = [
            resting(session(1, Normal), 0),
            session(2, Normal),
            text(3, Normal),
        ];

        assert_eq!(goes(&queue(&demands, CHAT), 4), Some("3"));
        assert_eq!(goes(&queue(&demands[1..], CHAT), 4), Some("2"));
    }

    #[test]
    fn a_task_started_inside_the_session_at_rest_goes_at_once() {
        let inside = |number: &str| Demand {
            inside: Some(number.to_owned()),
            ..image(2, Background)
        };
        let rests = resting(session(1, Interactive), 500_000);

        let own = [rests.clone(), inside("1")];
        assert_eq!(goes(&queue(&own, CHAT), 3), Some("2"));
        let anothers = [rests, inside("7")];
        assert_eq!(goes(&queue(&anothers, CHAT), 3), None);
    }

    #[test]
    fn a_session_held_for_three_minutes_goes_before_all_and_one_not_begun_does_not() {
        let high = resting(session(1, Interactive), 0);
        let held = held(session(2, Background), 0);
        let demands = [high.clone(), held, image(3, Interactive)];

        assert_eq!(goes(&queue(&demands, CHAT), 181), Some("3"));
        assert_eq!(goes(&queue(&demands, CHAT), 182), Some("2"));
        let not_begun = [high, session(2, Background)];
        assert_eq!(goes(&queue(&not_begun, CHAT), 9_000), None);
    }

    #[test]
    fn two_that_came_at_once_go_one_after_the_other() {
        let twin = Demand {
            number: "0".to_owned(),
            ..text(1, Normal)
        };

        assert!(goes(&queue(&[text(1, Normal), twin], CHAT), 2).is_some());
    }

    #[test]
    fn a_clock_set_back_keeps_a_demand_waiting_without_failing() {
        let demands = [resting(session(1, Normal), 0), image(500, Normal)];
        let mut queue = queue(&demands, CHAT);
        queue.in_place.as_mut().unwrap().since = at(500);

        assert_eq!(goes(&queue, 3), None);
    }

    #[test]
    fn the_order_tells_those_under_way_then_those_that_wait_as_they_would_go() {
        let queue = queue(
            &[
                text(1, Background),
                image(2, Normal),
                resting(session(3, Background), 0),
                text(4, Normal),
                held(session(5, Background), 0),
                running(image(6, Interactive)),
            ],
            CHAT,
        );

        let order: Vec<&str> = queue
            .in_order(at(7))
            .iter()
            .map(|demand| demand.number.as_str())
            .collect();

        assert_eq!(order, ["6", "3", "5", "4", "2", "1"]);
    }
}
