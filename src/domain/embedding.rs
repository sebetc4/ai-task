use std::fmt;
use std::str::FromStr;

pub const TASK: &str = "embedding";

pub const CAPABILITY: &str = "embeddings";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    /// In tokens.
    pub window: u64,
    pub dimension: usize,
    pub normalized: bool,
    pub forms: Forms,
    /// Changes when the model's files, its server's build or its device do.
    pub identity: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forms {
    pub document: String,
    pub query: String,
}

impl Forms {
    pub fn of(&self, role: Role) -> &str {
        match role {
            Role::Document => &self.document,
            Role::Query => &self.query,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Document,
    Query,
}

impl FromStr for Role {
    type Err = String;

    fn from_str(text: &str) -> Result<Role, String> {
        match text {
            "document" => Ok(Role::Document),
            "query" => Ok(Role::Query),
            _ => Err(format!("`{text}` is no role: write `document` or `query`")),
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Role::Document => "document",
            Role::Query => "query",
        })
    }
}

pub const FILE_LIMIT: u64 = 256 << 10;

pub const TEXTS_LIMIT: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    pub id: String,
    pub text: String,
}

/// Left for the tokens a server adds to a text's own, two at most on the models measured.
const SERVER_TOKENS: u64 = 16;

/// A text counts at most one token a byte, beside the server's own.
pub fn may_fill(window: u64, input: &str) -> bool {
    input.len() as u64 + SERVER_TOKENS >= window
}

#[derive(Debug, Clone, PartialEq)]
pub struct Embeddings {
    pub vectors: Vec<Vec<f32>>,
    pub tokens: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_role_is_read_and_written_by_its_name() {
        for (name, role) in [("document", Role::Document), ("query", Role::Query)] {
            assert_eq!(name.parse(), Ok(role));
            assert_eq!(role.to_string(), name);
        }
    }

    #[test]
    fn another_role_is_refused_with_the_two_there_are() {
        for text in ["", "passage", "Document", "query "] {
            let err = text.parse::<Role>().unwrap_err();

            assert!(
                err.contains("`document`") && err.contains("`query`"),
                "{err}"
            );
        }
    }

    #[test]
    fn each_role_has_its_form() {
        let forms = Forms {
            document: "text: ".to_owned(),
            query: "query: ".to_owned(),
        };

        assert_eq!(forms.of(Role::Document), "text: ");
        assert_eq!(forms.of(Role::Query), "query: ");
    }

    #[test]
    fn a_text_may_fill_the_window_once_its_bytes_and_the_servers_tokens_reach_it() {
        assert!(!may_fill(8192, &"a".repeat(8192 - 17)));
        assert!(may_fill(8192, &"a".repeat(8192 - 16)));
        assert!(may_fill(8192, &"é".repeat(4096 - 8)));
    }
}
