use std::time::Duration;

use crate::domain::model::{Model, Tokens};

pub const TASK: &str = "session";

pub const CAPABILITY: &str = "function_calling";

/// What the session's command finds in its environment, Claude Code's own variables among them: it
/// counts on a window of 1,000,000 tokens for a model it does not know.
pub fn variables(model: &Model, url: &str, token: &str) -> Vec<(&'static str, String)> {
    let names = [
        "AI_TASK_MODEL",
        "ANTHROPIC_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_FABLE_MODEL",
    ];
    let access = [
        ("AI_TASK_URL", url),
        ("ANTHROPIC_BASE_URL", url),
        ("AI_TASK_TOKEN", token),
        ("ANTHROPIC_AUTH_TOKEN", token),
    ];
    let window = model.window.into_iter().flat_map(|window| {
        ["AI_TASK_WINDOW", "CLAUDE_CODE_MAX_CONTEXT_TOKENS"].map(|name| (name, window.to_string()))
    });
    names
        .map(|name| (name, model.id.clone()))
        .into_iter()
        .chain(access.map(|(name, value)| (name, value.to_owned())))
        .chain(window)
        .collect()
}

/// Each would lead Claude Code past the session: another credential, beside the token at each
/// request, another model or another provider.
pub const TAKEN_AWAY: [&str; 6] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_SMALL_FAST_MODEL",
    "CLAUDE_CODE_SUBAGENT_MODEL",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_VERTEX",
];

/// What a session's requests cost, as their answers count it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Account {
    pub requests: u64,
    /// The whole prompts', what came from the cache included.
    pub tokens: Tokens,
    pub cached: u64,
    /// Answers that gave no count.
    pub uncounted: u64,
    /// Times the session's model had to be loaded.
    pub loads: u64,
    /// The time other demands kept its requests from their turns.
    pub held: Duration,
    loading: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub tokens: Tokens,
    pub cached: u64,
}

impl Account {
    /// Uncounted until its answer gives a count, so that one cut short by the session's end is told.
    /// Two requests that find the model unloaded before either is answered meet the same load.
    pub fn begins_request(&mut self, would_load: bool) {
        self.requests += 1;
        self.uncounted += 1;
        self.loads += u64::from(would_load && !self.loading);
        self.loading |= would_load;
    }

    /// A refusal has nothing to count.
    pub fn ends_request(&mut self, refused: bool, usage: Option<Usage>) {
        self.loading = false;
        self.uncounted -= u64::from(refused || usage.is_some());
        let Usage { tokens, cached } = usage.unwrap_or_default();
        self.tokens.prompt += tokens.prompt;
        self.tokens.completion += tokens.completion;
        self.cached += cached;
    }

    pub fn cached_percent(&self) -> u64 {
        (self.cached * 100)
            .checked_div(self.tokens.prompt)
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(prompt: u64, completion: u64, cached: u64) -> Usage {
        Usage {
            tokens: Tokens { prompt, completion },
            cached,
        }
    }

    #[test]
    fn an_account_adds_what_each_answer_counts_and_says_how_many_did_not() {
        let mut account = Account::default();
        for (refused, count) in [
            (false, Some(usage(100, 7, 0))),
            (false, None),
            (true, None),
            (false, Some(usage(300, 5, 290))),
        ] {
            account.begins_request(false);
            account.ends_request(refused, count);
        }

        assert_eq!(account.requests, 4);
        assert_eq!(
            account.tokens,
            Tokens {
                prompt: 400,
                completion: 12
            }
        );
        assert_eq!(account.cached, 290);
        assert_eq!(account.uncounted, 1);
        assert_eq!(account.loads, 0);
        assert_eq!(account.cached_percent(), 72);
    }

    #[test]
    fn a_request_under_way_is_uncounted_until_its_answer_counts() {
        let mut account = Account::default();

        account.begins_request(false);
        assert_eq!(account.uncounted, 1);

        account.ends_request(false, Some(usage(1, 1, 0)));
        assert_eq!(account.uncounted, 0);
    }

    #[test]
    fn a_load_is_counted_once_for_the_requests_that_meet_it_and_again_for_the_next() {
        let mut account = Account::default();
        let ends = |account: &mut Account| account.ends_request(false, None);

        account.begins_request(true);
        account.begins_request(true);
        ends(&mut account);
        ends(&mut account);
        assert_eq!(account.loads, 1);

        account.begins_request(true);
        ends(&mut account);
        assert_eq!(account.loads, 2);

        account.begins_request(false);
        assert_eq!(account.loads, 2);
    }

    #[test]
    fn an_account_that_read_nothing_took_nothing_from_the_cache() {
        assert_eq!(Account::default().cached_percent(), 0);
    }
}
