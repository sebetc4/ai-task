use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Instant, SystemTime};

use anyhow::{Context, Result};

use ai_task::application::Reached;
use ai_task::application::embedding::embed;
use ai_task::application::image::{Pick, generate};
use ai_task::domain::config::Config;
use ai_task::domain::embedding;
use ai_task::domain::image::{self, Request};
use ai_task::infrastructure::files::{Allowed, Output, read_input, refuse_input_as_output};
use ai_task::infrastructure::gateway::{Gateway, REST_WAIT};
use ai_task::infrastructure::record::{self, Tokens};
use ai_task::infrastructure::{base64, config_file, embedding_files, recipe, sd_server, state};
use ai_task::presentation::{self, Done, Embed, Generate, Parsed};

const RECIPE_LIMIT: u64 = 1 << 20;

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    let status = match presentation::parse(&args, &mut out, &mut err) {
        Parsed::Exit(status) => status,
        Parsed::Generate(command) => delegate(
            image::TASK,
            command.input(),
            &command.out,
            |start, reached| make_image(&command, start, reached),
            &mut out,
            &mut err,
        ),
        Parsed::Embed(command) => delegate(
            embedding::TASK,
            &command.texts,
            &command.out,
            |start, reached| embed_texts(&command, start, reached),
            &mut out,
            &mut err,
        ),
        Parsed::StopGateway => presentation::finish(stop_gateway(), &mut out, &mut err),
    };
    ExitCode::from(status)
}

fn var(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

fn delegate(
    task: &str,
    input: &Path,
    output: &Path,
    run: impl FnOnce(Instant, &mut Reached) -> Result<Done>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> u8 {
    let at = SystemTime::now();
    let start = Instant::now();
    let mut reached = Reached::default();
    let result = run(start, &mut reached);
    let status = presentation::finish(result.map(|done| presentation::run_line(&done)), out, err);
    let entry = record::Entry {
        at,
        task: task.to_owned(),
        model: reached.model,
        inputs: vec![absolute(input)],
        output: absolute(output),
        tokens: reached.prompt_tokens.map(|prompt| Tokens {
            prompt,
            completion: 0,
        }),
        time: start.elapsed(),
        swap: reached.swap,
        status,
    };
    if let Err(cause) = state::dir(var).and_then(|dir| record::append(&dir, &entry)) {
        // stderr is the last place to report anything.
        let _ = writeln!(err, "warning: {cause:#}; the run's outcome stands");
    }
    status
}

fn absolute(path: &Path) -> String {
    std::path::absolute(path)
        .unwrap_or_else(|_| path.to_owned())
        .display()
        .to_string()
}

fn configuration() -> Result<(Config, PathBuf)> {
    let path = config_file::path(var)?;
    let home = PathBuf::from(var("HOME").unwrap_or_default());
    Ok((config_file::load(&path, &home)?, path))
}

fn stop_gateway() -> Result<String> {
    let (config, _) = configuration()?;
    Gateway::stop(&config, &state::dir(var)?, REST_WAIT).map(presentation::stop_line)
}

fn settings() -> Result<(Config, Allowed)> {
    let (config, config_path) = configuration()?;
    let working = std::env::current_dir().context("cannot read the working directory")?;
    let allowed = Allowed::new(&working, &config.allowed, &[&config.key_file, &config_path])?;
    Ok((config, allowed))
}

fn make_image(command: &Generate, start: Instant, reached: &mut Reached) -> Result<Done> {
    let (config, allowed) = settings()?;
    let (request, recipe_model) = match &command.recipe {
        Some(recipe) => {
            let text = read_input(recipe, &allowed, RECIPE_LIMIT)?;
            let mut replay = recipe::read(&text)
                .with_context(|| format!("the recipe {} is refused", recipe.display()))?;
            replay.request.prompt = image::checked_prompt(&replay.request.prompt)?.to_owned();
            (replay.request, Some(replay.model))
        }
        None => {
            let path = command.input();
            let text = read_input(path, &allowed, image::PROMPT_LIMIT as u64)?;
            let text = String::from_utf8(text)
                .with_context(|| format!("the prompt {} is no UTF-8 text", path.display()))?;
            let request = Request {
                prompt: image::checked_prompt(&text)?.to_owned(),
                size: command.size,
                seed: command.seed.unwrap_or_else(sd_server::random_seed),
                steps: None,
            };
            (request, None)
        }
    };
    refuse_input_as_output(command.input(), &command.out)?;
    let image_out = Output::open(&command.out, &allowed, command.force)?;
    let recipe_out = Output::open(&recipe_path(&command.out), &allowed, command.force)?;
    let pick = match &recipe_model {
        Some(model) => Pick::Recipe(model),
        None => Pick::Setting(
            command
                .model
                .as_deref()
                .or(config.models.get(image::TASK).map(String::as_str)),
        ),
    };
    let gateway = Gateway::locate_or_start(&config, || state::dir(var))?;
    let generated = generate(&gateway, pick, &request, reached)?;
    let answer = &generated.answer;
    image_out.write_with(|file| base64::decode(answer.png_base64.as_bytes(), file))?;
    let recipe = recipe::to_json(&generated.model, generated.build.as_deref(), &answer.info)?;
    recipe_out.write(&recipe).with_context(|| {
        format!(
            "the image {} was written, but not its recipe",
            command.out.display()
        )
    })?;
    Ok(Done {
        path: command.out.clone(),
        model: generated.model,
        figures: vec![("seed", request.seed.to_string())],
        time: start.elapsed(),
        swap: generated.swap,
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
    refuse_input_as_output(&command.texts, &command.out)?;
    let output = Output::open(&command.out, &allowed, command.force)?;
    let setting = command
        .model
        .as_deref()
        .or(config.models.get(embedding::TASK).map(String::as_str));
    let gateway = Gateway::locate_or_start(&config, || state::dir(var))?;
    let embedded = embed(&gateway, setting, command.role, &texts, reached)?;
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
    })
}
