use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use crate::domain::form::Form;

/// Under the ten minutes a coding agent's shell may allow a command, so that ai-task's own error
/// comes first.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(540);

pub const TASKS: [&str; 5] = [
    crate::domain::image::GENERATION.name,
    crate::domain::image::EDIT.name,
    crate::domain::embedding::TASK,
    crate::domain::text::TASK,
    crate::domain::session::TASK,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub manager: PathBuf,
    pub key_file: PathBuf,
    pub timeout: Duration,
    pub allowed: Vec<PathBuf>,
    pub models: BTreeMap<String, String>,
    /// By the image model that takes it.
    pub prompts: BTreeMap<String, Form>,
}
