use std::fmt;

use anyhow::{Result, bail};
use serde_json::{Map, Value};

use crate::domain::model::Tokens;

pub const TASK: &str = "text";

pub const CAPABILITY: &str = "function_calling";

pub const IMAGE_CAPABILITY: &str = "vision";

pub const TEXT_LIMIT: u64 = 1 << 20;

pub const INSTRUCTION_LIMIT: u64 = 64 << 10;

pub const SCHEMA_LIMIT: u64 = 64 << 10;

pub const IMAGE_LIMIT: u64 = 8 << 20;

pub const MAX_TOKENS: u32 = 32_000;

/// Some 7,000 requests.
pub const REQUESTS_LIMIT: u64 = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub mime_type: &'static str,
    pub bytes: Vec<u8>,
}

impl Image {
    pub fn new(bytes: Vec<u8>) -> Result<Image> {
        let mime_type = if bytes.starts_with(b"\xff\xd8\xff") {
            "image/jpeg"
        } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            "image/png"
        } else {
            bail!("it is no JPEG and no PNG, the two types of image ai-task sends");
        };
        Ok(Image { mime_type, bytes })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    pub system: Option<String>,
    pub message: String,
    pub image: Option<Image>,
    /// JSON as its file writes it: a model gives an object's fields in the order of its schema.
    pub schema: Option<String>,
    pub reasoning: bool,
    /// The reasoning's tokens included.
    pub max_tokens: u32,
    /// Sent as they are, beside the fields ai-task writes.
    pub request: Map<String, Value>,
}

/// The text comes first: a grading was judged in that order.
pub fn message(text: &str, instruction: &str) -> Result<String> {
    for (name, content) in [("text", text), ("instruction", instruction)] {
        if content.trim().is_empty() {
            bail!("the {name} is empty");
        }
    }
    let [text, instruction] =
        [text, instruction].map(|content| content.trim_end_matches(['\n', '\r']));
    Ok(format!("{text}\n\n{instruction}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub text: String,
    pub tokens: Tokens,
}

/// A failure that another request of the same run may well not meet.
#[derive(Debug)]
pub struct OneRequestFailed(pub String);

impl fmt::Display for OneRequestFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for OneRequestFailed {}

/// Stands for the identity that the gateway publishes for no model that writes text: its server's
/// build and its file, of which no other folder is told.
pub fn identity(cmd: &str) -> Option<String> {
    let words: Vec<&str> = cmd.split_whitespace().collect();
    // The manager's own command may go before the server's.
    let server = words.rsplit(|word| *word == "--").next()?;
    let (folder, _) = server.first()?.rsplit_once('/')?;
    let folder = folder.strip_suffix("/bin").unwrap_or(folder);
    let mut above = folder.rsplit('/').filter(|name| !name.is_empty());
    let build = above.next()?;
    let build = match above.next() {
        Some(engine) => format!("{engine}/{build}"),
        None => build.to_owned(),
    };
    let model = server
        .iter()
        .skip_while(|word| **word != "--model")
        .nth(1)?;
    let file = model.rsplit('/').next()?;
    Some(format!("{build} {file}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASALT: &str = "<bin>/manager guard --model qwen4 --ram-mib 8249 --\n\
        <builds>/basalt/v0.11.0/bin/basalt\nserve\n--python python/bin/python3\n\
        --model <models>/llm/qwen4/Qwen4-NVFP4.basalt\n--max-running 1\n";

    #[test]
    fn a_message_is_the_text_an_empty_line_then_the_instruction_as_their_files_hold_them() {
        assert_eq!(
            message("  void main() {}\n\n\r\n", "\nRewrite it.\n  Well.\n").unwrap(),
            "  void main() {}\n\n\nRewrite it.\n  Well."
        );
    }

    #[test]
    fn an_empty_text_or_instruction_is_refused_by_its_name() {
        for (text, instruction, told) in [
            (" \n", "Rewrite it.", "the text is empty"),
            ("a shader", "\n\t", "the instruction is empty"),
        ] {
            let err = message(text, instruction).unwrap_err().to_string();

            assert!(err.contains(told), "{err}");
        }
    }

    #[test]
    fn an_images_type_is_read_from_its_first_bytes() {
        for (bytes, mime_type) in [
            (&b"\xff\xd8\xff\xe0 and the rest"[..], "image/jpeg"),
            (b"\x89PNG\r\n\x1a\n and the rest", "image/png"),
        ] {
            let image = Image::new(bytes.to_vec()).unwrap();

            assert_eq!(image.mime_type, mime_type);
            assert_eq!(image.bytes, bytes);
        }
    }

    #[test]
    fn an_image_of_another_type_is_refused_with_the_two_accepted() {
        for bytes in [
            &b""[..],
            b"GIF89a",
            b"RIFF\0\0\0\0WEBPVP8 ",
            b"\xff\xd8",
            b"\x89PNG",
            b"<svg/>",
        ] {
            let err = Image::new(bytes.to_vec()).unwrap_err().to_string();

            assert!(err.contains("JPEG") && err.contains("PNG"), "{err}");
        }
    }

    #[test]
    fn an_identity_is_the_servers_build_and_the_models_file_without_the_folders_above() {
        let llama = "<bin>/manager guard --model a --llama-cpp --\n\
            <builds>/llama.cpp/v1.2.0/llama-server\n--port 5800\n--model <models>/a/a-Q8_0.gguf\n";
        for (cmd, told) in [
            (BASALT, "basalt/v0.11.0 Qwen4-NVFP4.basalt"),
            (llama, "llama.cpp/v1.2.0 a-Q8_0.gguf"),
            ("/b9000/llama-server --model a.gguf", "b9000 a.gguf"),
        ] {
            assert_eq!(identity(cmd).as_deref(), Some(told), "{cmd}");
        }
    }

    #[test]
    fn a_command_without_a_build_or_a_models_file_gives_no_identity() {
        for cmd in [
            "",
            "guard --",
            "llama-server --model a.gguf",
            "/bin/llama-server --model a.gguf",
            "/b9000/llama-server --port 1",
            "/b9000/llama-server --model",
            "guard --model a -- /b9000/llama-server --port 1",
        ] {
            assert_eq!(identity(cmd), None, "{cmd}");
        }
    }
}
