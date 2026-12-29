pub mod embedding;
pub mod image;
pub mod text;

use anyhow::Result;

use crate::domain::model::Tokens;

/// Keeps a session's model from being taken from it while a task loads another.
pub trait Place {
    type Held;

    /// Held for as long as the task works.
    fn share(&self, model: &str, would_load: impl Fn() -> Result<bool>) -> Result<Self::Held>;
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reached {
    pub model: Option<String>,
    pub swap: Option<bool>,
    pub tokens: Option<Tokens>,
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Under a session: remembers whether the task would load its model.
    #[derive(Default)]
    pub struct Taken(pub std::cell::Cell<Option<bool>>);

    impl Place for Taken {
        type Held = ();

        fn share(&self, _model: &str, would_load: impl Fn() -> Result<bool>) -> Result<()> {
            self.0.set(Some(would_load()?));
            Ok(())
        }
    }

    /// No session holds the place.
    pub struct Free;

    impl Place for Free {
        type Held = ();

        fn share(&self, _model: &str, _would_load: impl Fn() -> Result<bool>) -> Result<()> {
            Ok(())
        }
    }
}
