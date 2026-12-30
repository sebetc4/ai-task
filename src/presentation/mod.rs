use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use clap::error::ErrorKind;
use clap::{Args, Parser, Subcommand};
use serde::Serialize;

use crate::domain::embedding::Role;
use crate::domain::image::{Size, edit_size};
use crate::domain::model::{Model, Tokens};
use crate::domain::queue::{Demand, Level, Queue, State};
use crate::domain::session::Account;
use crate::domain::text;

const FAILURE: u8 = 1;

const USAGE: u8 = 2;

const ABOUT: &str =
    "Delegates a task to the local models the gateway serves: files in, a file out, one line back.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    Exit(u8),
    Generate(Generate),
    Edit(Edit),
    GenerateText(GenerateText),
    Embed(Embed),
    Models(Listing),
    Queue(Listing),
    Run(Run),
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
    /// `interactive` when someone waits for it at the screen, `normal`, or `background`, which waits
    /// for its turn as long as it takes [default: the level of the session it is started in, or
    /// `normal`]
    #[arg(long, value_name = "LEVEL")]
    pub priority: Option<Level>,
    /// Replace the image and its recipe when either exists
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct Edit {
    /// The photograph: a JPEG, a PNG or a WebP, at most 32 MiB and 64 million pixels
    #[arg(long, value_name = "IMAGE")]
    pub image: PathBuf,
    /// The file holding the instruction: what to change in the photograph, as the model reads it
    #[arg(long, value_name = "FILE", required_unless_present = "recipe")]
    pub instruction: Option<PathBuf>,
    /// A recipe written beside an edit: makes that edit of the same photograph again, on its model,
    /// instruction, size, seed and steps
    #[arg(
        long,
        value_name = "FILE",
        conflicts_with_all = ["instruction", "model", "size", "seed"]
    )]
    pub recipe: Option<PathBuf>,
    /// The PNG to write; its recipe goes beside it, as <PNG>.recipe.json
    #[arg(long, value_name = "PNG")]
    pub out: PathBuf,
    /// The model, among those the gateway serves on this machine [default: `models.edit` in the
    /// configuration, or the one model declaring `image_to_image`]
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,
    /// The edit's width and height in pixels, each a multiple of 32 up to 4096 [default: the
    /// photograph's, brought down to the area of 1920x1088 when it is larger]
    #[arg(long, value_name = "WxH", value_parser = edit_size)]
    pub size: Option<Size>,
    /// The seed, from 0 to 4294967295 [default: one drawn at random]
    #[arg(long, value_name = "SEED")]
    pub seed: Option<u32>,
    /// `interactive` when someone waits for it at the screen, `normal`, or `background`, which waits
    /// for its turn as long as it takes [default: the level of the session it is started in, or
    /// `normal`]
    #[arg(long, value_name = "LEVEL")]
    pub priority: Option<Level>,
    /// Replace the edit and its recipe when either exists
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct GenerateText {
    /// The file saying what to do with the text, at most 64 KiB; the model reads it after the text
    #[arg(long, value_name = "FILE")]
    pub instruction: PathBuf,
    /// The text, at most 1 MiB
    #[arg(long, value_name = "FILE", required_unless_present = "requests")]
    pub text: Option<PathBuf>,
    /// A JPEG or a PNG the model sees beside the text, at most 8 MiB
    #[arg(long, value_name = "IMAGE")]
    pub image: Option<PathBuf>,
    /// The JSON to write: the answer, with the model and the build that gave it
    #[arg(long, value_name = "JSON", required_unless_present = "requests")]
    pub out: Option<PathBuf>,
    /// Many requests in one run, in place of `--text`, `--image` and `--out`: one JSON object a
    /// line, {"text": "…", "image": "…", "out": "…"}, `image` left out when there is none, at most
    /// 1 MiB
    #[arg(long, value_name = "JSONL", conflicts_with_all = ["text", "image", "out"])]
    pub requests: Option<PathBuf>,
    /// A JSON Schema the answer is held to, its root an object, at most 64 KiB
    #[arg(long, value_name = "JSON")]
    pub schema: Option<PathBuf>,
    /// The model, among those the gateway serves [default: `models.text` in the configuration, or
    /// the one model declaring `function_calling`, and `vision` for an image]
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,
    /// Have the model answer at once, without reasoning first
    #[arg(long)]
    pub no_reasoning: bool,
    /// The most tokens an answer may take, its reasoning included; one that needs more fails
    #[arg(long, value_name = "N", default_value_t = text::MAX_TOKENS, value_parser = clap::value_parser!(u32).range(1..))]
    pub max_tokens: u32,
    /// `interactive` when someone waits for it at the screen, `normal`, or `background`, which waits
    /// for its turn as long as it takes [default: the level of the session it is started in, or
    /// `normal`, `background` for `--requests`]
    #[arg(long, value_name = "LEVEL")]
    pub priority: Option<Level>,
    /// Replace an answer when its file exists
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
    /// `interactive` when someone waits for it at the screen, `normal`, or `background`, which waits
    /// for its turn as long as it takes [default: the level of the session it is started in, or
    /// `interactive` for a query, `normal` for documents]
    #[arg(long, value_name = "LEVEL")]
    pub priority: Option<Level>,
    /// Replace the vectors when their file exists
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct Run {
    /// The model, among those the gateway serves [default: `models.session` in the configuration,
    /// or the one model declaring `function_calling`]
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,
    /// What the session is for, told to whoever waits for its end and in its account
    #[arg(long, value_name = "TEXT")]
    pub label: Option<String>,
    /// `interactive` when someone waits for it at the screen, `normal`, or `background`, which waits
    /// for its turn as long as it takes
    #[arg(long, value_name = "LEVEL", default_value_t = Level::Normal)]
    pub priority: Level,
    /// The client and its arguments, started without a shell
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<OsString>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Args)]
pub struct Listing {
    /// Print one JSON array in place of the lines
    #[arg(long)]
    pub json: bool,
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
    /// Leads an agent's client on a local model for a whole session, the gateway's key never shown
    /// to it: Claude Code finds its address and its model in its environment, another client in
    /// AI_TASK_URL, AI_TASK_TOKEN and AI_TASK_MODEL
    Run(Run),
    /// Lists the models the gateway serves: the name `--model` takes, the window in tokens, whether
    /// it is loaded and what it declares it can do, such as `vision` for a model that reads images
    Models(Listing),
    /// Tells what runs on the local models and what waits for its turn, in the order it would go
    Queue(Listing),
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
    /// Changes a photograph as an instruction says, written with its recipe beside it
    Edit(Edit),
}

#[derive(Subcommand)]
enum TextTask {
    /// Has a model answer an instruction on a text, and on an image when there is one
    Generate(GenerateText),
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

impl Edit {
    pub fn inputs(&self) -> [&std::path::Path; 2] {
        let asked = self.recipe.as_deref().or(self.instruction.as_deref());
        [asked.unwrap_or(std::path::Path::new("")), &self.image]
    }
}

impl GenerateText {
    pub fn usual_level(&self) -> Level {
        match self.requests {
            Some(_) => Level::Background,
            None => Level::Normal,
        }
    }
}

impl Embed {
    pub fn usual_level(&self) -> Level {
        match self.role {
            Role::Query => Level::Interactive,
            Role::Document => Level::Normal,
        }
    }
}

pub fn parse(args: &[OsString], out: &mut impl Write, err: &mut impl Write) -> Parsed {
    match command_line(args.iter().cloned()) {
        Ok(Cli { command }) => match command {
            Command::Image { task } => match task {
                ImageTask::Generate(generate) => Parsed::Generate(generate),
                ImageTask::Edit(edit) => Parsed::Edit(edit),
            },
            Command::Text { task } => match task {
                TextTask::Generate(generate) => Parsed::GenerateText(generate),
                TextTask::Embed(embed) => Parsed::Embed(embed),
            },
            Command::Models(list) => Parsed::Models(list),
            Command::Queue(list) => Parsed::Queue(list),
            Command::Run(run) => Parsed::Run(run),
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
            // clap's message, once made, no longer tells its line breaks from those of a value.
            let shown = args
                .iter()
                .map(|arg| without_controls(&arg.to_string_lossy()).into());
            let error = command_line(shown)
                .err()
                .filter(|shown| shown.kind() == error.kind())
                .unwrap_or(error);
            // stderr is the last place to report anything.
            let _ = write!(err, "{error}");
            Parsed::Exit(USAGE)
        }
    }
}

fn command_line(args: impl Iterator<Item = OsString>) -> Result<Cli, clap::Error> {
    Cli::try_parse_from(std::iter::once(OsString::from("ai-task")).chain(args))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Done {
    pub path: PathBuf,
    pub model: String,
    pub figures: Vec<(&'static str, String)>,
    pub time: Duration,
    pub swap: bool,
    pub waited: Duration,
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
    line.push_str(&waited("waited", done.waited));
    line.push_str(&format!(" time={:.1}s", done.time.as_secs_f64()));
    if done.swap {
        line.push_str(" swap");
    }
    line
}

/// Nothing for a turn that came at once.
fn waited(name: &str, time: Duration) -> String {
    match time.is_zero() {
        true => String::new(),
        false => format!(" {name}={:.1}s", time.as_secs_f64()),
    }
}

/// Told on stderr, stdout being the command's.
pub fn session_line(
    model: &str,
    label: Option<&str>,
    account: &Account,
    waited_to_begin: Duration,
    time: Duration,
) -> String {
    let label = labelled(label);
    let uncounted = match account.uncounted {
        0 => String::new(),
        uncounted => format!(" uncounted={uncounted}"),
    };
    format!(
        "session model={}{label} requests={} tokens={} cached={}%{uncounted} loads={} \
         waited={:.1}s{} time={:.1}s",
        as_one_word(model),
        account.requests,
        tokens(account.tokens),
        account.cached_percent(),
        account.loads,
        waited_to_begin.as_secs_f64(),
        waited("held", account.held),
        time.as_secs_f64()
    )
}

pub fn tokens(tokens: Tokens) -> String {
    format!("{}+{}", tokens.prompt, tokens.completion)
}

fn as_one_word(text: &str) -> String {
    let breaks = |c: char| c.is_whitespace() || c.is_control() || c == '"' || c == '\\';
    if text.is_empty() || text.chars().any(breaks) {
        format!("{text:?}")
    } else {
        text.to_owned()
    }
}

pub fn models_lines(models: &[Model], json: bool) -> anyhow::Result<String> {
    if json {
        let listed: Vec<Listed> = models.iter().map(Listed::from).collect();
        return Ok(serde_json::to_string(&listed)?);
    }
    let lines: Vec<String> = models.iter().map(model_line).collect();
    Ok(lines.join("\n"))
}

#[derive(Serialize)]
struct Listed<'a> {
    model: &'a str,
    window: Option<u64>,
    status: Option<&'a str>,
    capabilities: &'a BTreeSet<String>,
}

impl<'a> From<&'a Model> for Listed<'a> {
    fn from(model: &'a Model) -> Listed<'a> {
        Listed {
            model: &model.id,
            window: model.window,
            status: model.status.as_deref(),
            capabilities: &model.capabilities,
        }
    }
}

fn model_line(model: &Model) -> String {
    let capabilities: Vec<&str> = model.capabilities.iter().map(String::as_str).collect();
    let capabilities = match capabilities.is_empty() {
        true => "none".to_owned(),
        false => capabilities.join(","),
    };
    let window = model.window.map(|window| window.to_string());
    format!(
        "{} window={} status={} capabilities={}",
        as_one_word(&model.id),
        window.as_deref().unwrap_or("unknown"),
        as_one_word(model.status.as_deref().unwrap_or("unknown")),
        as_one_word(&capabilities)
    )
}

pub fn queue_lines(queue: &Queue, now: SystemTime, json: bool) -> anyhow::Result<String> {
    let demands = queue.in_order(now).into_iter();
    let queued: Vec<Queued> = demands.map(|demand| Queued::of(demand, now)).collect();
    if json {
        return Ok(serde_json::to_string(&queued)?);
    }
    if queued.is_empty() {
        return Ok("nothing runs, nothing waits".to_owned());
    }
    let lines: Vec<String> = queued.iter().map(queued_line).collect();
    Ok(lines.join("\n"))
}

#[derive(Serialize)]
struct Queued<'a> {
    state: &'static str,
    task: &'a str,
    priority: Level,
    model: &'a str,
    label: Option<&'a str>,
    seconds: f64,
    pid: u32,
}

impl Queued<'_> {
    fn of(demand: &Demand, now: SystemTime) -> Queued<'_> {
        let since = demand.begun.map_or(demand.since, |begun| begun.at);
        let time = now.duration_since(since).unwrap_or_default();
        Queued {
            state: match demand.state {
                State::Running => "running",
                State::Resting => "resting",
                State::Waiting if demand.is_held() => "held",
                State::Waiting => "waiting",
            },
            task: &demand.task,
            priority: demand.level,
            model: &demand.model,
            label: demand.label.as_deref(),
            seconds: time.as_millis() as f64 / 1_000.0,
            pid: demand.pid,
        }
    }
}

fn queued_line(queued: &Queued) -> String {
    format!(
        "{} {} priority={} model={}{} time={:.1}s pid={}",
        queued.state,
        queued.task,
        queued.priority,
        as_one_word(queued.model),
        labelled(queued.label),
        queued.seconds,
        queued.pid
    )
}

fn labelled(label: Option<&str>) -> String {
    label.map_or(String::new(), |label| {
        format!(" label={}", as_one_word(label))
    })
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
        Err(cause) => fail(&cause, err),
    }
}

pub fn fail(cause: &anyhow::Error, err: &mut impl Write) -> u8 {
    let _ = writeln!(err, "error: {}", without_controls(&format!("{cause:#}")));
    FAILURE
}

pub fn warn(cause: &anyhow::Error, err: &mut impl Write) {
    let cause = without_controls(&format!("{cause:#}"));
    // stderr is the last place to report anything.
    let _ = writeln!(err, "warning: {cause}; the run's outcome stands");
}

/// A server, a recipe, the manager, a path or an argument may give an error a terminal's own commands.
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
            waited: Duration::ZERO,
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
    fn the_line_tells_how_long_a_run_waited_for_its_turn_when_it_did() {
        let done = Done {
            waited: Duration::from_millis(12_340),
            ..done()
        };

        assert_eq!(
            run_line(&done),
            "images/cover.png model=flux-3-image-klein seed=7 waited=12.3s time=19.2s swap"
        );
    }

    #[test]
    fn a_command_goes_at_its_own_level_unless_one_is_given() {
        let parsed = |line: &str| {
            let args: Vec<OsString> = line.split(' ').map(OsString::from).collect();
            parse(&args, &mut Vec::new(), &mut Vec::new())
        };
        let text = "text generate --instruction a";

        for (line, level) in [
            (format!("{text} --text b --out c"), Level::Normal),
            (format!("{text} --requests b"), Level::Background),
        ] {
            let Parsed::GenerateText(command) = parsed(&line) else {
                panic!("{line}");
            };
            assert_eq!((command.priority, command.usual_level()), (None, level));
        }
        for (role, level) in [("query", Level::Interactive), ("document", Level::Normal)] {
            let line = format!("text embed --texts a --as {role} --out b --priority background");
            let Parsed::Embed(command) = parsed(&line) else {
                panic!("{line}");
            };
            assert_eq!(command.priority, Some(Level::Background));
            assert_eq!(command.usual_level(), level);
        }
        let Parsed::Run(command) = parsed("run -- true") else {
            panic!("a session");
        };
        assert_eq!(command.priority, Level::Normal);
        assert_eq!(parsed("run --priority urgent -- true"), Parsed::Exit(USAGE));
    }

    #[test]
    fn the_queue_tells_each_demand_since_when_it_waits_or_works() {
        let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        let image = Demand {
            number: "1".to_owned(),
            pid: 4242,
            task: "image".to_owned(),
            level: Level::Interactive,
            model: "flux".to_owned(),
            takes_the_place: true,
            label: Some("/library/my cover.png".to_owned()),
            inside: None,
            state: State::Running,
            since: at(90),
            begun: None,
        };
        let session = Demand {
            number: "2".to_owned(),
            task: "session".to_owned(),
            level: Level::Background,
            model: "qwen".to_owned(),
            label: None,
            state: State::Resting,
            begun: Some(crate::domain::queue::Begun {
                at: at(40),
                tokens: 0,
            }),
            ..image.clone()
        };
        let held = Demand {
            number: "3".to_owned(),
            state: State::Waiting,
            ..session.clone()
        };
        let waiting = Demand {
            number: "4".to_owned(),
            begun: None,
            ..held.clone()
        };
        let queue = Queue {
            demands: vec![waiting, held, session, image],
            in_place: None,
        };

        assert_eq!(
            queue_lines(&queue, at(100), false).unwrap(),
            "running image priority=interactive model=flux label=\"/library/my cover.png\" \
             time=10.0s pid=4242\n\
             resting session priority=background model=qwen time=60.0s pid=4242\n\
             held session priority=background model=qwen time=60.0s pid=4242\n\
             waiting session priority=background model=qwen time=10.0s pid=4242"
        );
        let listed: serde_json::Value =
            serde_json::from_str(&queue_lines(&queue, at(100), true).unwrap()).unwrap();
        assert_eq!(listed.as_array().unwrap().len(), 4);
        assert_eq!(
            listed[0],
            serde_json::json!({
                "state": "running",
                "task": "image",
                "priority": "interactive",
                "model": "flux",
                "label": "/library/my cover.png",
                "seconds": 10.0,
                "pid": 4242
            })
        );
        assert_eq!(listed[1]["label"], serde_json::Value::Null);
    }

    #[test]
    fn an_empty_queue_says_so() {
        let now = SystemTime::UNIX_EPOCH;

        let lines = |json| queue_lines(&Queue::default(), now, json).unwrap();

        assert_eq!(lines(false), "nothing runs, nothing waits");
        assert_eq!(lines(true), "[]");
    }

    #[test]
    fn a_sessions_line_tells_its_account_and_the_answers_without_a_count_when_there_are_any() {
        let mut account = Account::default();
        account.requests = 76;
        account.tokens = Tokens {
            prompt: 11_520_400,
            completion: 48_210,
        };
        account.cached = 11_300_000;
        account.loads = 1;
        let line = |label, account: &Account| {
            let (waited, time) = (Duration::from_millis(12_340), Duration::from_secs(816));
            session_line("qwen4", label, account, waited, time)
        };

        assert_eq!(
            line(Some("the thermostat"), &account),
            "session model=qwen4 label=\"the thermostat\" requests=76 tokens=11520400+48210 \
             cached=98% loads=1 waited=12.3s time=816.0s"
        );
        account.uncounted = 2;
        assert_eq!(
            line(None, &account),
            "session model=qwen4 requests=76 tokens=11520400+48210 cached=98% uncounted=2 loads=1 \
             waited=12.3s time=816.0s"
        );
        account.held = Duration::from_millis(40_560);
        assert!(
            line(None, &account).ends_with(" loads=1 waited=12.3s held=40.6s time=816.0s"),
            "{}",
            line(None, &account)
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
