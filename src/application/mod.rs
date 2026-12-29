pub mod embedding;
pub mod image;
pub mod text;

use std::time::Duration;

use anyhow::Result;

use crate::domain::model::{Model, Tokens};

/// Where a task waits for its turn, among the demands made of the local models.
pub trait Turns {
    type Turn;

    /// The turn, held for as long as the task works, and the time it was waited for.
    fn wait(&self, model: &Model) -> Result<(Self::Turn, Duration)>;
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reached {
    pub model: Option<String>,
    pub swap: Option<bool>,
    pub tokens: Option<Tokens>,
    pub waited: Duration,
}

#[cfg(test)]
pub(crate) mod tests {
    use anyhow::bail;

    use super::*;

    pub const WAITED: Duration = Duration::from_secs(9);

    /// Its turn comes after this time.
    pub struct After(pub Duration);

    impl Turns for After {
        type Turn = ();

        fn wait(&self, _model: &Model) -> Result<((), Duration)> {
            Ok(((), self.0))
        }
    }

    pub const AT_ONCE: After = After(Duration::ZERO);

    /// Its turn never comes, which it tells with the model asked.
    pub struct Never;

    impl Turns for Never {
        type Turn = ();

        fn wait(&self, model: &Model) -> Result<((), Duration)> {
            bail!("no turn on {}", model.id)
        }
    }
}
