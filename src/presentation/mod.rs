use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use clap::error::ErrorKind;
use clap::{Args, Parser, Subcommand};

use crate::domain::embedding::Role;
use crate::domain::image::Size;

const FAILURE: u8 = 1;

const USAGE: u8 = 2;

const ABOUT: &str =
    "Delegates a task to the local models the gateway serves: files in, a file out, one line back.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    Exit(u8),
    Generate(Generate),
    Embed(Embed),
    StopGateway,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct Generate {
    /// The file holding the prompt: the image described, as the model reads it
    #[arg(long, value_name = "FILE", required_unless_present = "recipe")]
    pub prompt: Option<PathBuf>,
    /// A recipe written beside an image: makes that image again, on its model, prompt, size,
    /// seed and steps
    #[arg(
        long,
        value_name = "FILE",
        conflicts_with_all = ["prompt", "model", "size", "seed"]
    )]
    pub recipe: Option<PathBuf>,
    /// The PNG to write; its recipe goes beside it, as <PNG>.recipe.json
    #[arg(long, value_name = "PNG")]
    pub out: PathBuf,
    /// The model, among those the gateway serves [default: `models.image` in the configuration,
    /// or the one model declaring `image_generation`]
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,
    /// The image's width and height in pixels, each a multiple of 16 up to 4096
    #[arg(long, value_name = "WxH", default_value = "1024x1024")]
    pub size: Size,
    /// The seed, from 0 to 4294967295 [default: one drawn at random]
    #[arg(long, value_name = "SEED")]
    pub seed: Option<u32>,
    /// Replace the image and its recipe when either exists
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct Embed {
    /// The texts: one JSON object a line, {"id": "…", "text": "…"}, at most 256 KiB and 1024 texts
    #[arg(long, value_name = "JSONL")]
    pub texts: PathBuf,
    /// What the texts are to a search: `document` for what it looks through, `query` for what it
    /// looks for
    #[arg(long = "as", value_name = "document|query")]
    pub role: Role,
    /// The JSON to write: the vectors, with the model and the forms they are compared by
    #[arg(long, value_name = "JSON")]
    pub out: PathBuf,
    /// The model, among those the gateway serves [default: `models.embedding` in the
    /// configuration, or the one model declaring `embeddings`]
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,
    /// Replace the vectors when their file exists
    #[arg(long)]
    pub force: bool,
}

#[derive(Parser)]
#[command(
    name = "ai-task",
    version,
    about = ABOUT,
    disable_help_subcommand = true,
    arg_required_else_help = false
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// The image tasks
    #[command(disable_help_subcommand = true, arg_required_else_help = false)]
    Image {
        #[command(subcommand)]
        task: ImageTask,
    },
    /// The text tasks
    #[command(disable_help_subcommand = true, arg_required_else_help = false)]
    Text {
        #[command(subcommand)]
        task: TextTask,
    },
    /// The gateway, which each task starts by itself
    #[command(disable_help_subcommand = true, arg_required_else_help = false)]
    Gateway {
        #[command(subcommand)]
        command: GatewayCommand,
    },
}

#[derive(Subcommand)]
enum GatewayCommand {
    /// Stops the gateway and frees what its models hold, unless a request is in flight; the next
    /// task starts it again
    Stop,
}

#[derive(Subcommand)]
enum ImageTask {
    /// Makes an image from a prompt, or again from its recipe, written with its recipe beside it
    Generate(Generate),
}

#[derive(Subcommand)]
enum TextTask {
    /// Turns texts into vectors that a search compares, a document's with a query's
    Embed(Embed),
}

impl Generate {
    pub fn input(&self) -> &std::path::Path {
        self.recipe
            .as_deref()
            .or(self.prompt.as_deref())
            .unwrap_or(std::path::Path::new(""))
    }
}

pub fn parse(args: &[OsString], out: &mut impl Write, err: &mut impl Write) -> Parsed {
    let line = std::iter::once(OsString::from("ai-task")).chain(args.iter().cloned());
    match Cli::try_parse_from(line) {
        Ok(Cli { command }) => match command {
            Command::Image {
                task: ImageTask::Generate(generate),
            } => Parsed::Generate(generate),
            Command::Text {
                task: TextTask::Embed(embed),
            } => Parsed::Embed(embed),
            Command::Gateway {
                command: GatewayCommand::Stop,
            } => Parsed::StopGateway,
        },
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            Parsed::Exit(print(error.to_string().trim_end(), out, err))
        }
        Err(error) => {
            // stderr is the last place to report anything.
            let _ = write!(err, "{error}");
            Parsed::Exit(USAGE)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Done {
    pub path: PathBuf,
    pub model: String,
    pub figures: Vec<(&'static str, String)>,
    pub time: Duration,
    pub swap: bool,
}

pub fn run_line(done: &Done) -> String {
    let path = match done.path.to_str() {
        Some(text) => as_one_word(text),
        None => format!("{:?}", done.path),
    };
    let mut line = format!("{path} model={}", as_one_word(&done.model));
    for (name, value) in &done.figures {
        line.push_str(&format!(" {name}={}", as_one_word(value)));
    }
    line.push_str(&format!(" time={:.1}s", done.time.as_secs_f64()));
    if done.swap {
        line.push_str(" swap");
    }
    line
}

fn as_one_word(text: &str) -> String {
    let breaks = |c: char| c.is_whitespace() || c.is_control() || c == '"' || c == '\\';
    if text.is_empty() || text.chars().any(breaks) {
        format!("{text:?}")
    } else {
        text.to_owned()
    }
}

pub fn stop_line(ran: bool) -> String {
    match ran {
        true => "gateway stopped",
        false => "gateway already stopped",
    }
    .to_owned()
}

pub fn finish(line: anyhow::Result<String>, out: &mut impl Write, err: &mut impl Write) -> u8 {
    match line {
        Ok(line) => print(&line, out, err),
        Err(cause) => {
            let _ = writeln!(err, "error: {}", without_controls(&format!("{cause:#}")));
            FAILURE
        }
    }
}

/// A server, a recipe or the manager may give an error a terminal's own commands.
fn without_controls(text: &str) -> String {
    text.chars()
        .map(|c| match c.is_control() {
            true => c.escape_default().to_string(),
            false => c.to_string(),
        })
        .collect()
}

fn print(text: &str, out: &mut impl Write, err: &mut impl Write) -> u8 {
    match writeln!(out, "{text}") {
        Ok(()) => 0,
        Err(cause) => {
            let _ = writeln!(err, "error: cannot write to stdout: {cause}");
            FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    use super::*;

    fn done() -> Done {
        Done {
            path: PathBuf::from("images/cover.png"),
            model: "flux-3-image-klein".to_owned(),
            figures: vec![("seed", "7".to_owned())],
            time: Duration::from_millis(19_240),
            swap: true,
        }
    }

    fn finished(result: anyhow::Result<Done>) -> (u8, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let status = finish(result.map(|done| run_line(&done)), &mut out, &mut err);
        (
            status,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[test]
    fn a_run_done_prints_its_one_line_and_exits_0() {
        let (status, out, err) = finished(Ok(done()));

        assert_eq!(status, 0);
        assert_eq!(
            out,
            "images/cover.png model=flux-3-image-klein seed=7 time=19.2s swap\n"
        );
        assert_eq!(err, "");
    }

    #[test]
    fn the_line_names_the_swap_only_when_one_happened_and_the_figures_in_their_order() {
        let done = Done {
            figures: vec![("tokens", "1203+356".to_owned()), ("seed", "7".to_owned())],
            time: Duration::from_millis(8_000),
            swap: false,
            ..done()
        };

        assert_eq!(
            run_line(&done),
            "images/cover.png model=flux-3-image-klein tokens=1203+356 seed=7 time=8.0s"
        );
    }

    #[test]
    fn a_path_or_a_value_that_would_break_the_line_is_quoted_and_escaped() {
        for (text, written) in [
            ("my cover.png", r#""my cover.png""#),
            ("cover\n.png", r#""cover\n.png""#),
            ("cover\t.png", r#""cover\t.png""#),
            ("say \"hi\".png", r#""say \"hi\".png""#),
            ("say\"hi\".png", r#""say\"hi\".png""#),
            ("esc\x1b.png", r#""esc\u{1b}.png""#),
            ("back\\slash.png", r#""back\\slash.png""#),
            ("", r#""""#),
            ("café.png", "café.png"),
        ] {
            let done = Done {
                path: PathBuf::from(text),
                model: text.to_owned(),
                figures: vec![("seed", text.to_owned())],
                ..done()
            };

            assert_eq!(
                run_line(&done),
                format!("{written} model={written} seed={written} time=19.2s swap"),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_path_that_is_no_utf_8_is_quoted_with_its_bytes_escaped() {
        use std::os::unix::ffi::OsStringExt;

        let done = Done {
            path: PathBuf::from(OsString::from_vec(b"caf\xe9.png".to_vec())),
            ..done()
        };

        let line = run_line(&done);

        assert!(line.starts_with(r#""caf\xE9.png" model="#), "{line}");
    }

    #[test]
    fn a_failed_run_prints_its_error_with_its_causes_and_exits_1() {
        let failure: anyhow::Result<Done> =
            Err(anyhow::anyhow!("the gateway's key file is missing"))
                .context("cannot reach the gateway");

        let (status, out, err) = finished(failure);

        assert_eq!(status, 1);
        assert_eq!(out, "");
        assert_eq!(
            err,
            "error: cannot reach the gateway: the gateway's key file is missing\n"
        );
    }

    #[test]
    fn an_error_is_one_line_with_the_control_characters_it_quotes_escaped() {
        let (_, _, err) = finished(Err(anyhow::anyhow!("route `\u{1b}[31m\u{7}\nerror: done`")));

        assert_eq!(err, "error: route `\\u{1b}[31m\\u{7}\\nerror: done`\n");
    }

    #[test]
    fn a_stdout_that_refuses_a_runs_line_fails_the_run_with_the_cause() {
        let mut err = Vec::new();

        let status = finish(Ok(run_line(&done())), &mut Closed, &mut err);

        assert_eq!(status, 1);
        let err = String::from_utf8(err).unwrap();
        assert!(err.starts_with("error: "), "{err}");
        assert!(err.contains("stdout"), "{err}");
    }

    struct Closed;

    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_stdout_that_refuses_the_line_fails_the_run_with_the_cause() {
        let mut err = Vec::new();

        let parsed = parse(&["--version".into()], &mut Closed, &mut err);

        assert_eq!(parsed, Parsed::Exit(1));
        let err = String::from_utf8(err).unwrap();
        assert!(err.starts_with("error: "), "{err}");
        assert!(err.contains("stdout"), "{err}");
    }
}
