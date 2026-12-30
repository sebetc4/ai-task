use std::ffi::OsString;
use std::io::Write;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};
use signal_hook::iterator::Signals;

use ai_task::application::Reached;
use ai_task::application::embedding::embed;
use ai_task::application::image::{Pick, generate, picked};
use ai_task::application::text::Writer;
use ai_task::domain::config::Config;
use ai_task::domain::embedding;
use ai_task::domain::form::Form;
use ai_task::domain::image::{self, Request};
use ai_task::domain::model::{Tokens, choose};
use ai_task::domain::queue::Level;
use ai_task::domain::session;
use ai_task::domain::text::{self, Image, OneRequestFailed, Prompt};
use ai_task::infrastructure::deadline::Deadline;
use ai_task::infrastructure::files::{Allowed, Output, read_input, refuse_inputs_as_outputs};
use ai_task::infrastructure::gateway::{Gateway, REST_WAIT};
use ai_task::infrastructure::queue::{self, Asking, TaskTurns, Ticket};
use ai_task::infrastructure::recipe::{self, Original, Replay, Rewrite};
use ai_task::infrastructure::record;
use ai_task::infrastructure::relay::{HOLD, Relay};
use ai_task::infrastructure::text_files::{self, Request as TextRequest};
use ai_task::infrastructure::{
    base64, config_file, embedding_files, photograph, sd_server, signals, state,
};
use ai_task::presentation::{self, Done, Edit, Embed, Generate, GenerateText, Parsed, Run};

const RECIPE_LIMIT: u64 = 1 << 20;

/// Failures for one cause in a row after which the requests left would fail alike.
const SAME_FAILURES: usize = 3;

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    let status = match presentation::parse(&args, &mut out, &mut err) {
        Parsed::Exit(status) => status,
        Parsed::Generate(command) => delegate(
            image::GENERATION.name,
            &[command.input()],
            &command.out,
            |start, reached| make_image(&command, start, reached),
            &mut out,
            &mut err,
        ),
        Parsed::Edit(command) => delegate(
            image::EDIT.name,
            &command.inputs(),
            &command.out,
            |start, reached| edit_photograph(&command, start, reached),
            &mut out,
            &mut err,
        ),
        Parsed::GenerateText(command) => write_texts(&command, &mut out, &mut err),
        Parsed::Embed(command) => delegate(
            embedding::TASK,
            &[&command.texts],
            &command.out,
            |start, reached| embed_texts(&command, start, reached),
            &mut out,
            &mut err,
        ),
        Parsed::Run(command) => lead_session(&command, &mut err),
        Parsed::Models(list) => presentation::finish(list_models(list.json), &mut out, &mut err),
        Parsed::Queue(list) => presentation::finish(list_queue(list.json), &mut out, &mut err),
        Parsed::StopGateway => presentation::finish(stop_gateway(), &mut out, &mut err),
    };
    ExitCode::from(status)
}

fn var(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

fn delegate(
    task: &str,
    inputs: &[&Path],
    output: &Path,
    run: impl FnOnce(Instant, &mut Reached) -> Result<Done>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> u8 {
    let mut attempt = Attempt::start();
    let result = run(attempt.start, &mut attempt.reached);
    let status = presentation::finish(result.map(|done| presentation::run_line(&done)), out, err);
    attempt.record(task, inputs, Some(output), status, err);
    status
}

struct Attempt {
    at: SystemTime,
    start: Instant,
    reached: Reached,
    session: Option<record::Session>,
}

impl Attempt {
    fn start() -> Attempt {
        Attempt {
            at: SystemTime::now(),
            start: Instant::now(),
            reached: Reached::default(),
            session: None,
        }
    }

    fn record(
        self,
        task: &str,
        inputs: &[&Path],
        output: Option<&Path>,
        status: u8,
        err: &mut impl Write,
    ) {
        let entry = record::Entry {
            at: self.at,
            task: task.to_owned(),
            model: self.reached.model,
            inputs: inputs.iter().copied().map(absolute).collect(),
            output: output.map(absolute),
            tokens: self
                .reached
                .tokens
                .map(|Tokens { prompt, completion }| record::Tokens { prompt, completion }),
            time: self.start.elapsed(),
            swap: self.reached.swap,
            waited: self.reached.waited,
            status,
            session: self.session,
        };
        if let Err(cause) = state::dir(var).and_then(|dir| record::append(&dir, &entry)) {
            // stderr is the last place to report anything.
            let _ = writeln!(err, "warning: {cause:#}; the run's outcome stands");
        }
    }
}

fn absolute(path: &Path) -> String {
    std::path::absolute(path)
        .unwrap_or_else(|_| path.to_owned())
        .display()
        .to_string()
}

const SESSION_NUMBER: &str = "AI_TASK_SESSION";

fn session_it_is_in() -> Option<String> {
    var(SESSION_NUMBER)?.into_string().ok()
}

/// At the level asked, else at that of the session it is started in, else at the command's own.
fn turns<'a>(
    gateway: &'a Gateway<'a>,
    task: &'static str,
    priority: Option<Level>,
    usual_level: Level,
    out: &Path,
) -> TaskTurns<'a> {
    let dir = state::dir(var).ok();
    let inside = session_it_is_in();
    let session = dir
        .as_ref()
        .zip(inside.as_ref())
        .and_then(|(dir, number)| queue::session(dir, number));
    let level = priority.or(session.map(|session| session.level));
    TaskTurns {
        dir,
        asking: Asking {
            task,
            level: level.unwrap_or(usual_level),
            label: Some(absolute(out)),
            inside,
        },
        gateway,
    }
}

fn configuration() -> Result<(Config, PathBuf)> {
    let path = config_file::path(var)?;
    let home = PathBuf::from(var("HOME").unwrap_or_default());
    Ok((config_file::load(&path, &home)?, path))
}

fn list_models(json: bool) -> Result<String> {
    let (config, _) = configuration()?;
    let models = Gateway::locate_or_start(&config, || state::dir(var))?.models()?;
    presentation::models_lines(&models, json)
}

fn list_queue(json: bool) -> Result<String> {
    presentation::queue_lines(&queue::read(&state::dir(var)?), SystemTime::now(), json)
}

fn stop_gateway() -> Result<String> {
    let (config, _) = configuration()?;
    Gateway::stop(&config, &state::dir(var)?, REST_WAIT).map(presentation::stop_line)
}

fn settings() -> Result<(Config, Allowed)> {
    let (config, config_path) = configuration()?;
    let working = std::env::current_dir().context("cannot read the working directory")?;
    let forms = config.prompts.values();
    let never_touched: Vec<&Path> = forms
        .flat_map(|form| [Some(&form.instructions), form.schema.as_ref()])
        .flatten()
        .chain([&config.key_file, &config_path])
        .map(PathBuf::as_path)
        .collect();
    let allowed = Allowed::new(&working, &config.allowed, &never_touched)?;
    Ok((config, allowed))
}

fn make_image(command: &Generate, start: Instant, reached: &mut Reached) -> Result<Done> {
    let (config, allowed) = settings()?;
    let (request, recipe_model, rewrite) = match &command.recipe {
        Some(recipe) => {
            let replay = read_recipe(recipe, sd_server::GENERATIONS, "prompt", &allowed)?;
            (replay.request, Some(replay.model), replay.rewrite)
        }
        None => {
            let request = Request {
                prompt: read_prompt(command.input(), "prompt", &allowed)?,
                size: command.size,
                seed: command.seed.unwrap_or_else(sd_server::random_seed),
                steps: None,
                photograph: None,
            };
            (request, None, None)
        }
    };
    let run = ImageRun {
        inputs: &[command.input()],
        out: &command.out,
        force: command.force,
        model: command.model.as_deref(),
        recipe_model,
        priority: command.priority,
        original: None,
        rewrite,
    };
    run.make(request, &config, &allowed, start, reached)
}

fn edit_photograph(command: &Edit, start: Instant, reached: &mut Reached) -> Result<Done> {
    let (config, allowed) = settings()?;
    let inputs = command.inputs();
    let [asked, image] = inputs;
    let file = read_input(image, &allowed, photograph::FILE_LIMIT)?;
    let original = Original::of(image, &file);
    let photograph = photograph::prepared(&file)
        .with_context(|| format!("the photograph {} is refused", image.display()))?;
    let (request, recipe_model) = match &command.recipe {
        Some(recipe) => {
            let replay = read_recipe(recipe, sd_server::EDITS, "instruction", &allowed)?;
            if replay.original.map(|made_of| made_of.crc32).as_ref() != Some(&original.crc32) {
                bail!(
                    "{} is not the one the recipe {} was made of, or it changed since: another \
                     photograph makes another edit",
                    image.display(),
                    recipe.display()
                );
            }
            (replay.request, Some(replay.model))
        }
        None => {
            let request = Request {
                prompt: read_prompt(asked, "instruction", &allowed)?,
                size: command.size.unwrap_or(photograph.size),
                seed: command.seed.unwrap_or_else(sd_server::random_seed),
                steps: None,
                photograph: None,
            };
            (request, None)
        }
    };
    let request = Request {
        photograph: Some(photograph.png),
        ..request
    };
    let run = ImageRun {
        inputs: &inputs,
        out: &command.out,
        force: command.force,
        model: command.model.as_deref(),
        recipe_model,
        priority: command.priority,
        original: Some(original),
        rewrite: None,
    };
    run.make(request, &config, &allowed, start, reached)
}

fn read_prompt(path: &Path, what: &str, allowed: &Allowed) -> Result<String> {
    let text = read_text(path, allowed, image::PROMPT_LIMIT as u64)?;
    Ok(image::checked_prompt(&text, what)?.to_owned())
}

fn read_recipe(path: &Path, route: &str, what: &str, allowed: &Allowed) -> Result<Replay> {
    let text = read_input(path, allowed, RECIPE_LIMIT)?;
    let mut replay = recipe::read(&text, route)
        .with_context(|| format!("the recipe {} is refused", path.display()))?;
    replay.request.prompt = image::checked_prompt(&replay.request.prompt, what)?.to_owned();
    Ok(replay)
}

struct ImageRun<'a> {
    /// The prompt, the instruction or the recipe first.
    inputs: &'a [&'a Path],
    out: &'a Path,
    force: bool,
    model: Option<&'a str>,
    recipe_model: Option<String>,
    priority: Option<Level>,
    original: Option<Original>,
    /// Of the recipe.
    rewrite: Option<Rewrite>,
}

impl ImageRun<'_> {
    fn make(
        self,
        mut request: Request,
        config: &Config,
        allowed: &Allowed,
        start: Instant,
        reached: &mut Reached,
    ) -> Result<Done> {
        let out = self.out;
        let task = request.task().name;
        let recipe = recipe_path(out);
        refuse_inputs_as_outputs(self.inputs, &[out])?;
        // An image made again in its place writes its recipe over the one it was read from.
        let but_a_recipe = &self.inputs[usize::from(self.recipe_model.is_some())..];
        refuse_inputs_as_outputs(but_a_recipe, &[&recipe])?;
        let image_out = Output::open(out, allowed, self.force)?;
        let recipe_out = Output::open(&recipe, allowed, self.force)?;
        let pick = match &self.recipe_model {
            Some(model) => Pick::Recipe(model),
            None => Pick::Setting(self.model.or(config.models.get(task).map(String::as_str))),
        };
        let gateway = Gateway::locate_or_start(config, || state::dir(var))?;
        let turns = turns(&gateway, task, self.priority, Level::Normal, out);
        let model = picked(&gateway, pick, request.task())?;
        let mut rewrite = self.rewrite;
        let mut figures = Vec::new();
        // A recipe holds the prompt as it was sent, and an edit's instruction goes as written.
        if self.recipe_model.is_none() && request.photograph.is_none() {
            let form = config.prompts.get(&model.id);
            if let Some(form) = form {
                let asked = form_prompt(form, &model.id, &request)?;
                let setting = form
                    .model
                    .as_deref()
                    .or(config.models.get(text::TASK).map(String::as_str));
                let written = Writer::choose(&gateway, setting, false)?
                    .write(&gateway, &turns, &asked, reached)?;
                let prompt = form.prompt_in(&written.text).with_context(|| {
                    format!(
                        "model `{}` did not put the prompt in the form `{}` takes, and no image was \
                         asked: run the command again",
                        written.model, model.id
                    )
                })?;
                figures.push(("rewriter", written.model.clone()));
                rewrite = Some(Rewrite {
                    prompt: std::mem::replace(&mut request.prompt, prompt),
                    model: written.model,
                });
            }
            if form.is_none_or(|form| form.escape_brackets) {
                let escaped = image::with_brackets_escaped(&request.prompt);
                // Longer than the one checked, and its recipe is read under the same bound.
                request.prompt = image::checked_prompt(&escaped, "prompt")?.to_owned();
            }
        }
        figures.push(("seed", request.seed.to_string()));
        let generated = generate(&gateway, &turns, &model, &request, reached)?;
        let answer = &generated.answer;
        image_out.write_with(|file| base64::decode(answer.png_base64.as_bytes(), file))?;
        let recipe = recipe::to_json(
            &generated.model,
            generated.build.as_deref(),
            &answer.info,
            self.original.as_ref(),
            rewrite.as_ref(),
        )?;
        recipe_out.write(&recipe).with_context(|| {
            format!(
                "the image {} was written, but not its recipe",
                out.display()
            )
        })?;
        Ok(Done {
            path: out.to_owned(),
            model: generated.model,
            figures,
            time: start.elapsed(),
            swap: generated.swap,
            waited: reached.waited,
        })
    }
}

/// What a language model is asked, to put the prompt of `request` in the form `model` takes.
fn form_prompt(form: &Form, model: &str, request: &Request) -> Result<Prompt> {
    let read = |path: &Path, key: &str| -> Result<String> {
        let what = format!(
            "{}, the `{key}` of `prompts.{model}` in the configuration",
            path.display()
        );
        let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {what}"))?;
        if text.trim().is_empty() {
            bail!("{what}, is empty");
        }
        Ok(text)
    };
    let schema = match &form.schema {
        None => None,
        Some(path) => {
            let schema = read(path, "schema")?;
            text_files::check_schema(&schema)
                .with_context(|| format!("the schema {} is refused", path.display()))?;
            Some(schema)
        }
    };
    Ok(Prompt {
        system: Some(read(&form.instructions, "instructions")?),
        message: form.message(&request.prompt, request.size),
        image: None,
        schema,
        reasoning: true,
        max_tokens: form.max_tokens,
        request: form.request.clone(),
    })
}

fn recipe_path(out: &Path) -> PathBuf {
    let mut path = out.as_os_str().to_owned();
    path.push(".recipe.json");
    PathBuf::from(path)
}

fn embed_texts(command: &Embed, start: Instant, reached: &mut Reached) -> Result<Done> {
    let (config, allowed) = settings()?;
    let lines = read_input(&command.texts, &allowed, embedding::FILE_LIMIT)?;
    let texts = embedding_files::read_texts(&lines)
        .with_context(|| format!("the texts {} are refused", command.texts.display()))?;
    refuse_inputs_as_outputs(&[&command.texts], &[&command.out])?;
    let output = Output::open(&command.out, &allowed, command.force)?;
    let setting = command
        .model
        .as_deref()
        .or(config.models.get(embedding::TASK).map(String::as_str));
    let gateway = Gateway::locate_or_start(&config, || state::dir(var))?;
    let level = command.usual_level();
    let turns = turns(
        &gateway,
        embedding::TASK,
        command.priority,
        level,
        &command.out,
    );
    let embedded = embed(&gateway, &turns, setting, command.role, &texts, reached)?;
    output.write(&embedding_files::document(&embedded, command.role, &texts)?)?;
    Ok(Done {
        path: command.out.clone(),
        model: embedded.model,
        figures: vec![
            ("role", command.role.to_string()),
            ("texts", texts.len().to_string()),
            ("dimension", embedded.profile.dimension.to_string()),
            ("tokens", embedded.embeddings.tokens.to_string()),
        ],
        time: start.elapsed(),
        swap: embedded.swap,
        waited: reached.waited,
    })
}

fn write_texts(command: &GenerateText, out: &mut impl Write, err: &mut impl Write) -> u8 {
    if let Some(file) = &command.requests {
        return write_each_text(command, file, out, err);
    }
    let request = TextRequest {
        text: command.text.clone().unwrap_or_default(),
        image: command.image.clone(),
        out: command.out.clone().unwrap_or_default(),
    };
    delegate(
        text::TASK,
        &text_inputs(command, &request),
        &request.out,
        |start, reached| {
            let (config, allowed) = settings()?;
            TextRun::prepare(command, &config, &allowed, std::slice::from_ref(&request))?
                .write(&request, start, reached)
        },
        out,
        err,
    )
}

fn text_inputs<'a>(command: &'a GenerateText, request: &'a TextRequest) -> Vec<&'a Path> {
    [Some(&command.instruction), Some(&request.text)]
        .into_iter()
        .chain([request.image.as_ref(), command.schema.as_ref()])
        .flatten()
        .map(PathBuf::as_path)
        .collect()
}

fn write_each_text(
    command: &GenerateText,
    file: &Path,
    out: &mut impl Write,
    err: &mut impl Write,
) -> u8 {
    let attempt = Attempt::start();
    let start = attempt.start;
    match answer_each(command, file, err) {
        Ok(each) if each.answered == 0 => presentation::fail(
            &anyhow!("no request of {} was answered", file.display()),
            err,
        ),
        Ok(each) => {
            let done = Done {
                path: file.to_owned(),
                model: each.model,
                figures: vec![
                    ("answered", each.answered.to_string()),
                    ("failed", each.failed.to_string()),
                    ("tokens", presentation::tokens(each.tokens)),
                ],
                time: start.elapsed(),
                swap: each.swap,
                waited: each.waited,
            };
            let status = presentation::finish(Ok(presentation::run_line(&done)), out, err);
            status.max(u8::from(each.failed > 0))
        }
        Err(cause) => {
            let status = presentation::fail(&cause, err);
            let mut inputs = vec![command.instruction.as_path(), file];
            inputs.extend(command.schema.as_deref());
            attempt.record(text::TASK, &inputs, None, status, err);
            status
        }
    }
}

#[derive(Default)]
struct Each {
    model: String,
    answered: usize,
    failed: usize,
    tokens: Tokens,
    swap: bool,
    waited: Duration,
}

/// Fails before the first request alone: a failure after it is its request's own, told as it comes.
fn answer_each(command: &GenerateText, file: &Path, err: &mut impl Write) -> Result<Each> {
    let (config, allowed) = settings()?;
    let lines = read_input(file, &allowed, text::REQUESTS_LIMIT)?;
    let requests = text_files::read_requests(&lines)
        .with_context(|| format!("the requests {} are refused", file.display()))?;
    let mut run = TextRun::prepare(command, &config, &allowed, &requests)?;
    let mut each = Each::default();
    let mut last_cause = String::new();
    let mut same_failures = 0;
    for (number, request) in (1..).zip(&requests) {
        let mut attempt = Attempt::start();
        let status = match run.write(request, attempt.start, &mut attempt.reached) {
            Ok(done) => {
                each.model = done.model;
                each.answered += 1;
                same_failures = 0;
                0
            }
            Err(cause) => {
                // Until one is answered, what the requests share may be at fault, such as the schema.
                let own = each.answered > 0 && cause.is::<OneRequestFailed>();
                let told = format!("{cause:#}");
                same_failures = match told == last_cause {
                    _ if own => 0,
                    true => same_failures + 1,
                    false => 1,
                };
                last_cause = told;
                each.failed += 1;
                presentation::fail(&cause.context(format!("line {number}")), err)
            }
        };
        let tokens = attempt.reached.tokens.unwrap_or_default();
        each.tokens.prompt += tokens.prompt;
        each.tokens.completion += tokens.completion;
        each.swap |= attempt.reached.swap == Some(true);
        each.waited += attempt.reached.waited;
        attempt.record(
            text::TASK,
            &text_inputs(command, request),
            Some(&request.out),
            status,
            err,
        );
        let left = requests.len() - number;
        if same_failures == SAME_FAILURES && left > 0 {
            let total = requests.len();
            presentation::fail(
                &anyhow!(
                    "{left} of {total} requests not sent: {SAME_FAILURES} in a row failed for one \
                     cause, which they would meet too"
                ),
                err,
            );
            break;
        }
    }
    Ok(each)
}

/// What the requests of one run share: what is asked of each text, and the model that answers.
struct TextRun<'a> {
    command: &'a GenerateText,
    config: &'a Config,
    allowed: &'a Allowed,
    instruction: String,
    schema: Option<String>,
    reads_images: bool,
    writer: Option<(Gateway<'a>, Writer)>,
}

impl<'a> TextRun<'a> {
    fn prepare(
        command: &'a GenerateText,
        config: &'a Config,
        allowed: &'a Allowed,
        requests: &[TextRequest],
    ) -> Result<TextRun<'a>> {
        let instruction = read_text(&command.instruction, allowed, text::INSTRUCTION_LIMIT)?;
        let schema = match &command.schema {
            None => None,
            Some(path) => {
                let schema = read_text(path, allowed, text::SCHEMA_LIMIT)?;
                text_files::check_schema(&schema)
                    .with_context(|| format!("the schema {} is refused", path.display()))?;
                Some(schema)
            }
        };
        let mut inputs: Vec<&Path> = command.requests.as_deref().into_iter().collect();
        for request in requests {
            inputs.extend(text_inputs(command, request));
        }
        let outputs: Vec<&Path> = requests.iter().map(|each| each.out.as_path()).collect();
        refuse_inputs_as_outputs(&inputs, &outputs)?;
        Ok(TextRun {
            command,
            config,
            allowed,
            instruction,
            schema,
            reads_images: requests.iter().any(|request| request.image.is_some()),
            writer: None,
        })
    }

    fn write(
        &mut self,
        request: &TextRequest,
        start: Instant,
        reached: &mut Reached,
    ) -> Result<Done> {
        let TextRun {
            command, allowed, ..
        } = *self;
        let text = read_text(&request.text, allowed, text::TEXT_LIMIT)?;
        let prompt = Prompt {
            system: None,
            message: text::message(&text, &self.instruction).with_context(|| {
                format!(
                    "the text {} or the instruction {} is refused",
                    request.text.display(),
                    command.instruction.display()
                )
            })?,
            image: match &request.image {
                None => None,
                Some(path) => Some(
                    Image::new(read_input(path, allowed, text::IMAGE_LIMIT)?)
                        .with_context(|| format!("the image {} is refused", path.display()))?,
                ),
            },
            schema: self.schema.clone(),
            reasoning: !command.no_reasoning,
            max_tokens: command.max_tokens,
            request: Default::default(),
        };
        let output = Output::open(&request.out, allowed, command.force)?;
        let (gateway, writer) = match &mut self.writer {
            Some(known) => {
                known.0.renew_deadline();
                known
            }
            none => {
                let gateway = Gateway::locate_or_start(self.config, || state::dir(var))?;
                let setting = command.model.as_deref().or(self
                    .config
                    .models
                    .get(text::TASK)
                    .map(String::as_str));
                let writer = Writer::choose(&gateway, setting, self.reads_images)?;
                none.insert((gateway, writer))
            }
        };
        let level = command.usual_level();
        let turns = turns(gateway, text::TASK, command.priority, level, &request.out);
        let written = writer.write(gateway, &turns, &prompt, reached)?;
        output.write(&text_files::document(&written)?)?;
        Ok(Done {
            path: request.out.clone(),
            model: written.model,
            figures: vec![("tokens", presentation::tokens(written.tokens))],
            time: start.elapsed(),
            swap: written.swap,
            waited: reached.waited,
        })
    }
}

fn read_text(path: &Path, allowed: &Allowed, limit: u64) -> Result<String> {
    String::from_utf8(read_input(path, allowed, limit)?)
        .with_context(|| format!("the input {} is no UTF-8 text", path.display()))
}

fn lead_session(command: &Run, err: &mut impl Write) -> u8 {
    let mut attempt = Attempt::start();
    let status = match lead(command, &mut attempt) {
        Ok(Ended { status, line }) => {
            // stderr is the last place to report anything.
            let _ = writeln!(err, "{line}");
            status
        }
        Err(cause) => presentation::fail(&cause, err),
    };
    attempt.record(session::TASK, &[], None, status, err);
    status
}

struct Ended {
    status: u8,
    line: String,
}

fn lead(command: &Run, attempt: &mut Attempt) -> Result<Ended> {
    let (config, _) = configuration()?;
    // The threads that serve the client read it until the process ends.
    let config: &'static Config = Box::leak(Box::new(config));
    let state = state::dir(var)?;
    let outer = session_it_is_in().and_then(|number| queue::session(&state, &number));
    if outer.is_some() {
        bail!(
            "this session would begin inside another, which would wait for its end: run the \
             command in the session it is in"
        );
    }
    let gateway = Gateway::locate_or_start(config, || Ok(state.clone()))?;
    let models = gateway.models()?;
    let setting = command
        .model
        .as_deref()
        .or(config.models.get(session::TASK).map(String::as_str));
    let model = choose(session::TASK, &[session::CAPABILITY], setting, &models)?;
    attempt.reached.model = Some(model.id.clone());
    let asking = Asking {
        task: session::TASK,
        level: command.priority,
        label: command.label.clone(),
        inside: None,
    };
    let demand = asking.of(model)?;
    let number = demand.number.clone();
    let (mut ticket, waited) = Ticket::at_its_turn(&state, demand, &gateway)?;
    if !ticket.is_seen() {
        bail!(
            "cannot write in the queue of {}: the other demands would not see this session, and \
             would take its model from it",
            state.display()
        );
    }
    attempt.reached.waited = waited;
    ticket.rest(None);
    let begun = Instant::now();
    let relay = Arc::new(Relay::new(gateway, model, ticket, HOLD)?);
    let url = format!("http://{}", Arc::clone(&relay).listen()?);
    let mut client = client_of(command);
    client
        .env(SESSION_NUMBER, number)
        .envs(session::variables(model, &url, relay.token()));
    for name in session::TAKEN_AWAY {
        client.env_remove(name);
    }
    let status = status_of(client)?;
    let account = relay.final_account();
    attempt.reached.tokens = Some(account.tokens);
    attempt.reached.swap = Some(account.loads > 0);
    attempt.session = Some(record::Session {
        label: command.label.clone(),
        requests: account.requests,
        cached: account.cached,
        uncounted: account.uncounted,
        loads: account.loads,
        held: account.held,
    });
    let label = command.label.as_deref();
    Ok(Ended {
        status,
        line: presentation::session_line(&model.id, label, &account, waited, begun.elapsed()),
    })
}

/// Ended with ai-task, even killed: another account could bind the port it would go on asking.
fn client_of(command: &Run) -> Command {
    let mut client = Command::new("setpriv");
    client
        .args(["--pdeathsig", "TERM", "--"])
        .args(&command.command);
    client
}

enum Event {
    Ended(std::io::Result<ExitStatus>),
    Told(i32),
}

/// Left to a client told to end before it is killed.
const CLIENT_END: Duration = Duration::from_secs(5);

fn ends_within(time: Duration, events: &Receiver<Event>) -> bool {
    let deadline = Deadline::starting_now(time);
    loop {
        match events.recv_timeout(deadline.left()) {
            Ok(Event::Ended(_)) => return true,
            Ok(Event::Told(_)) => {}
            Err(_) => return false,
        }
    }
}

/// By the program, the standard library having no stable means for it.
fn send_signal(signal: &str, pid: &str) {
    // One that has ended meanwhile is what is asked.
    let _ = Command::new("kill")
        .args([signal, pid])
        .stderr(Stdio::null())
        .status();
}

/// Called from the main thread: the client is ended with the thread that started it.
fn status_of(mut client: Command) -> Result<u8> {
    let heeded = [SIGINT, SIGQUIT, SIGTERM, SIGHUP].into_iter();
    let mut signals = Signals::new(heeded.filter(|signal| !signals::ignored(*signal)))
        .context("cannot listen to the signals of the session")?;
    let mut client = client
        .spawn()
        .context("cannot run `setpriv`, of util-linux, which starts the session's command")?;
    let pid = client.id().to_string();
    let (tell, events) = channel();
    let ended = tell.clone();
    std::thread::spawn(move || ended.send(Event::Ended(client.wait())));
    std::thread::spawn(move || {
        for signal in signals.forever() {
            // The other two come from the terminal to the client too, which answers them.
            if signal == SIGTERM || signal == SIGHUP {
                let _ = tell.send(Event::Told(signal));
            }
        }
    });
    let by_signal = |signal: i32| 128 + signal as u8;
    match events.recv()? {
        Event::Told(signal) => {
            send_signal("-TERM", &pid);
            if !ends_within(CLIENT_END, &events) {
                send_signal("-KILL", &pid);
                ends_within(CLIENT_END, &events);
            }
            Ok(by_signal(signal))
        }
        Event::Ended(status) => {
            let status = status.context("cannot tell how the session's command ended")?;
            Ok(match (status.code(), status.signal()) {
                (Some(code), _) => code as u8,
                (None, signal) => by_signal(signal.unwrap_or_default()),
            })
        }
    }
}
