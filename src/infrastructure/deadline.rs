use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
pub struct Deadline {
    start: Instant,
    budget: Duration,
}

impl Deadline {
    pub fn starting_now(budget: Duration) -> Deadline {
        Deadline {
            start: Instant::now(),
            budget,
        }
    }

    pub fn budget(&self) -> Duration {
        self.budget
    }

    /// Found by subtraction: a budget added to the clock may pass its range.
    pub fn left(&self) -> Duration {
        self.budget.saturating_sub(self.start.elapsed())
    }
}

pub fn seconds(duration: Duration) -> String {
    format!("{} s", duration.as_secs_f64())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_budget_past_the_clocks_range_is_left_whole() {
        let deadline = Deadline::starting_now(Duration::MAX);

        assert!(deadline.left() > Duration::from_secs(u64::MAX / 2));
        assert_eq!(deadline.budget(), Duration::MAX);
    }

    #[test]
    fn a_spent_budget_leaves_nothing() {
        assert_eq!(
            Deadline::starting_now(Duration::ZERO).left(),
            Duration::ZERO
        );
    }

    #[test]
    fn what_is_left_is_never_more_than_the_budget() {
        let budget = Duration::from_secs(540);

        assert!(Deadline::starting_now(budget).left() <= budget);
    }

    #[test]
    fn a_duration_is_told_in_seconds() {
        assert_eq!(seconds(Duration::from_secs(540)), "540 s");
        assert_eq!(seconds(Duration::from_millis(250)), "0.25 s");
        assert_eq!(seconds(Duration::from_millis(1500)), "1.5 s");
    }
}
