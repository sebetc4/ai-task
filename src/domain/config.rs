use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

/// Under the ten minutes a coding agent's shell may allow a command, so that ai-task's own error
/// comes first.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(540);

pub const TASKS: [&str; 4] = [
    crate::domain::image::TASK,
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
}
