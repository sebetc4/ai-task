pub mod embedding;
pub mod image;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reached {
    pub model: Option<String>,
    pub swap: Option<bool>,
    pub prompt_tokens: Option<u64>,
}
