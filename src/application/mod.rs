pub mod embedding;
pub mod image;
pub mod text;

use crate::domain::model::Tokens;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reached {
    pub model: Option<String>,
    pub swap: Option<bool>,
    pub tokens: Option<Tokens>,
}
