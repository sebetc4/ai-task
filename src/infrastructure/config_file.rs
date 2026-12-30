use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Map, Value};
use toml::Spanned;

use crate::domain::config::{Config, DEFAULT_TIMEOUT, TASKS};
use crate::domain::form::{Form, JSON_PROMPT, OWN_FIELDS, PROMPT};
use crate::domain::text;
use crate::infrastructure::xdg;

const REQUIRED: [(&str, &str); 2] = [
    (
        "gateway.manager",
        "the path of the gateway manager's program",
    ),
    (
        "gateway.key_file",
        "the path of the file holding the gateway's key",
    ),
];

fn keys_to_set(lacking: [bool; 2]) -> String {
    let keys: Vec<_> = REQUIRED
        .iter()
        .zip(lacking)
        .filter(|(_, lacks)| *lacks)
        .map(|((key, what), _)| format!("`{key}`, {what}"))
        .collect();
    format!("set {}", keys.join(", and "))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    gateway: Gateway,
    #[serde(default)]
    paths: Paths,
    #[serde(default)]
    models: BTreeMap<Spanned<String>, String>,
    #[serde(default)]
    prompts: BTreeMap<String, FormIn>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FormIn {
    model: Option<String>,
    instructions: Spanned<String>,
    message: Option<Spanned<String>>,
    schema: Option<Spanned<String>>,
    field: Option<Spanned<String>>,
    max_tokens: Option<NonZeroU32>,
    request: Option<Spanned<Map<String, Value>>>,
    escape_brackets: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Gateway {
    manager: Option<Spanned<String>>,
    key_file: Option<Spanned<String>>,
    timeout: Option<Spanned<u64>>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Paths {
    #[serde(default)]
    allowed: Vec<Spanned<String>>,
}

pub fn path(var: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf> {
    let Some(dir) = xdg::base(var, "XDG_CONFIG_HOME", ".config") else {
        bail!("HOME is not an absolute path: ai-task cannot find its configuration");
    };
    Ok(dir.join("ai-task").join("config.toml"))
}

pub fn load(path: &Path, home: &Path) -> Result<Config> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            bail!(
                "no configuration at {}: {}",
                path.display(),
                keys_to_set([true; 2])
            )
        }
        Err(err) => {
            return Err(err).with_context(|| format!("cannot read {}", path.display()));
        }
    };
    parse(&text, home).with_context(|| format!("the configuration {} is refused", path.display()))
}

fn parse(text: &str, home: &Path) -> Result<Config> {
    let file: File = toml::from_str(text).map_err(|err| {
        let at = err.span().unwrap_or_default().start;
        anyhow!("line {}: {}", line_of(at, text), err.message())
    })?;
    let (manager, key_file) = match (file.gateway.manager, file.gateway.key_file) {
        (Some(manager), Some(key_file)) => (manager, key_file),
        (manager, key_file) => {
            let lacking = [manager.is_none(), key_file.is_none()];
            bail!("a required key is missing: {}", keys_to_set(lacking))
        }
    };
    let resolve = |value: &Spanned<String>, key: &str| resolve(value, key, text, home);
    Ok(Config {
        manager: resolve(&manager, "gateway.manager")?,
        key_file: resolve(&key_file, "gateway.key_file")?,
        timeout: match &file.gateway.timeout {
            Some(seconds) => timeout(seconds, text)?,
            None => DEFAULT_TIMEOUT,
        },
        allowed: file
            .paths
            .allowed
            .iter()
            .map(|dir| resolve(dir, "paths.allowed"))
            .collect::<Result<_>>()?,
        models: models(file.models, text)?,
        prompts: file
            .prompts
            .into_iter()
            .map(|(model, form)| Ok((model, form_of(form, text, home)?)))
            .collect::<Result<_>>()?,
    })
}

fn form_of(form: FormIn, text: &str, home: &Path) -> Result<Form> {
    let resolve = |value: &Spanned<String>, key: &str| resolve(value, key, text, home);
    let refuse = |at: usize, why: String| anyhow!("line {}: {why}", line_of(at, text));
    if let Some(message) = &form.message
        && ![PROMPT, JSON_PROMPT]
            .iter()
            .any(|prompt| message.get_ref().contains(prompt))
    {
        let why = format!("`message` holds neither `{PROMPT}` nor `{JSON_PROMPT}`, so no prompt");
        return Err(refuse(message.span().start, why));
    }
    if let (Some(field), None) = (&form.field, &form.schema) {
        let why = "`field` is one of the JSON that a `schema` asks, and there is none".to_owned();
        return Err(refuse(field.span().start, why));
    }
    if let Some(request) = &form.request
        && let Some(own) = OWN_FIELDS
            .iter()
            .find(|own| request.get_ref().contains_key(**own))
    {
        let why = format!("`request` holds `{own}`, which ai-task writes itself");
        return Err(refuse(request.span().start, why));
    }
    Ok(Form {
        instructions: resolve(&form.instructions, "instructions")?,
        schema: form
            .schema
            .map(|schema| resolve(&schema, "schema"))
            .transpose()?,
        model: form.model,
        message: form
            .message
            .map_or_else(|| PROMPT.to_owned(), Spanned::into_inner),
        field: form.field.map(Spanned::into_inner),
        max_tokens: form.max_tokens.map_or(text::MAX_TOKENS, NonZeroU32::get),
        request: form.request.map(Spanned::into_inner).unwrap_or_default(),
        escape_brackets: form.escape_brackets.unwrap_or(true),
    })
}

fn models(
    models: BTreeMap<Spanned<String>, String>,
    text: &str,
) -> Result<BTreeMap<String, String>> {
    let mut by_task = BTreeMap::new();
    for (task, model) in models {
        if !TASKS.contains(&task.get_ref().as_str()) {
            let tasks: Vec<String> = TASKS.iter().map(|task| format!("`{task}`")).collect();
            bail!(
                "line {}: `models.{}` names no task ai-task holds: {}",
                line_of(task.span().start, text),
                task.get_ref(),
                tasks.join(", ")
            );
        }
        by_task.insert(task.into_inner(), model);
    }
    Ok(by_task)
}

fn timeout(seconds: &Spanned<u64>, text: &str) -> Result<Duration> {
    if *seconds.get_ref() == 0 {
        bail!(
            "line {}: `gateway.timeout` must be a number of seconds above 0",
            line_of(seconds.span().start, text)
        );
    }
    Ok(Duration::from_secs(*seconds.get_ref()))
}

fn line_of(at: usize, text: &str) -> usize {
    text[..at].matches('\n').count() + 1
}

fn resolve(value: &Spanned<String>, key: &str, text: &str, home: &Path) -> Result<PathBuf> {
    let path = match value.get_ref().strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(value.get_ref()),
    };
    if !path.is_absolute() {
        let line = line_of(value.span().start, text);
        bail!("line {line}: `{key}` must be an absolute path or start with `~/`");
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::xdg::env;

    const HOME: &str = "/home/someone";

    fn parse_err(text: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        std::fs::write(&file, text).unwrap();
        format!("{:#}", load(&file, Path::new(HOME)).unwrap_err())
    }

    #[test]
    fn a_whole_file_gives_every_setting_with_home_expanded() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        std::fs::write(
            &file,
            r#"
[gateway]
manager = "~/.local/bin/manager"
key_file = "/var/lib/manager/key"
timeout = 120

[paths]
allowed = ["~/library", "/srv/docs"]

[models]
image = "flux"

[prompts.ideogram-4]
model = "writer"
instructions = "~/prompts/caption.txt"
message = "Ratio: {ratio}\nIdea: {prompt}"
schema = "/srv/caption.json"
field = "caption"
max_tokens = 2048
request = { temperature = 1.0 }
escape_brackets = false

[prompts."flux-2.1"]
instructions = "/srv/flux.txt"
"#,
        )
        .unwrap();

        let config = load(&file, Path::new(HOME)).unwrap();

        assert_eq!(
            config,
            Config {
                manager: PathBuf::from("/home/someone/.local/bin/manager"),
                key_file: PathBuf::from("/var/lib/manager/key"),
                timeout: Duration::from_secs(120),
                allowed: vec![
                    PathBuf::from("/home/someone/library"),
                    PathBuf::from("/srv/docs")
                ],
                models: [("image".to_string(), "flux".to_string())].into(),
                prompts: [
                    (
                        "ideogram-4".to_owned(),
                        Form {
                            model: Some("writer".to_owned()),
                            instructions: PathBuf::from("/home/someone/prompts/caption.txt"),
                            message: "Ratio: {ratio}\nIdea: {prompt}".to_owned(),
                            schema: Some(PathBuf::from("/srv/caption.json")),
                            field: Some("caption".to_owned()),
                            max_tokens: 2048,
                            request: [("temperature".to_owned(), Value::from(1.0))]
                                .into_iter()
                                .collect(),
                            escape_brackets: false,
                        }
                    ),
                    (
                        "flux-2.1".to_owned(),
                        Form {
                            model: None,
                            instructions: PathBuf::from("/srv/flux.txt"),
                            message: "{prompt}".to_owned(),
                            schema: None,
                            field: None,
                            max_tokens: 32_000,
                            request: Map::new(),
                            escape_brackets: true,
                        }
                    ),
                ]
                .into(),
            }
        );
    }

    #[test]
    fn the_optional_tables_may_be_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "[gateway]\nmanager = \"/m\"\nkey_file = \"/k\"\n").unwrap();

        let config = load(&file, Path::new(HOME)).unwrap();

        assert!(config.allowed.is_empty());
        assert!(config.models.is_empty());
        assert!(config.prompts.is_empty());
        assert_eq!(config.timeout, DEFAULT_TIMEOUT);
    }

    #[test]
    fn a_form_that_could_ask_for_no_prompt_is_refused_with_its_line() {
        for (key, told) in [
            ("message = \"Idea: {promt}\"", "`{prompt}`"),
            ("field = \"caption\"", "`schema`"),
            ("request = { temperature = 1, model = \"x\" }", "`model`"),
            ("request = { stream = true }", "`stream`"),
            ("max_tokens = 0", "nonzero"),
            ("instruction = \"/i\"", "`instruction`"),
            ("schema = \"caption.json\"", "`schema`"),
        ] {
            let err = parse_err(&format!(
                "[gateway]\nmanager = \"/m\"\nkey_file = \"/k\"\n[prompts.flux]\ninstructions = \"/i\"\n{key}\n"
            ));

            assert!(err.contains("line 6"), "{key}: {err}");
            assert!(err.contains(told), "{key}: {err}");
        }
    }

    #[test]
    fn a_timeout_of_no_time_is_refused_with_its_line_and_key() {
        let err = parse_err("[gateway]\nmanager = \"/m\"\nkey_file = \"/k\"\ntimeout = 0\n");

        assert!(err.contains("line 4"), "{err}");
        assert!(err.contains("gateway.timeout"), "{err}");
    }

    #[test]
    fn a_timeout_that_is_no_count_of_seconds_is_refused_with_its_line() {
        for value in ["\"60\"", "-1", "1.5"] {
            let err = parse_err(&format!(
                "[gateway]\nmanager = \"/m\"\nkey_file = \"/k\"\ntimeout = {value}\n"
            ));

            assert!(err.contains("line 4"), "{value}: {err}");
        }
    }

    #[test]
    fn a_malformed_file_is_refused_with_its_line() {
        let err = parse_err("[gateway]\nmanager = \"/m\"\nkey_file = /k\n");

        assert!(err.contains("config.toml"), "{err}");
        assert!(err.contains("line 3: "), "{err}");
        assert!(!err.contains('\n'), "{err}");
    }

    #[test]
    fn an_unknown_key_is_refused_with_its_line() {
        let err = parse_err("[gateway]\nmanager = \"/m\"\nkey_file = \"/k\"\nkeyfile = \"/k\"\n");

        assert!(err.contains("line 4"), "{err}");
        assert!(err.contains("keyfile"), "{err}");
    }

    #[test]
    fn a_model_set_for_a_task_ai_task_does_not_hold_is_refused_with_its_line_and_the_tasks() {
        let err = parse_err(
            "[gateway]\nmanager = \"/m\"\nkey_file = \"/k\"\n\n[models]\nimage = \"flux\"\n\
             images = \"flux\"\n",
        );

        assert!(err.contains("line 7"), "{err}");
        assert!(err.contains("`models.images`"), "{err}");
        assert!(err.contains("`image`"), "{err}");
    }

    #[test]
    fn a_relative_path_is_refused_with_its_line_and_key() {
        for (text, line, key) in [
            (
                "[gateway]\nmanager = \"/m\"\nkey_file = \"key\"\n",
                "line 3",
                "gateway.key_file",
            ),
            (
                "[gateway]\nmanager = \"bin/m\"\nkey_file = \"/k\"\n",
                "line 2",
                "gateway.manager",
            ),
            (
                "[gateway]\nmanager = \"~\"\nkey_file = \"/k\"\n",
                "line 2",
                "gateway.manager",
            ),
            (
                "[gateway]\nmanager = \"/m\"\nkey_file = \"/k\"\n[paths]\nallowed = [\"/a\",\n  \"docs\"]\n",
                "line 6",
                "paths.allowed",
            ),
        ] {
            let err = parse_err(text);

            assert!(err.contains(line), "{text}: {err}");
            assert!(err.contains(key), "{text}: {err}");
            assert!(err.contains("absolute"), "{text}: {err}");
        }
    }

    #[test]
    fn a_file_lacking_a_required_key_is_refused_with_the_keys_to_set() {
        for (text, lacking) in [
            ("", &["gateway.manager", "gateway.key_file"][..]),
            ("[gateway]\nmanager = \"/m\"\n", &["gateway.key_file"][..]),
            ("[gateway]\nkey_file = \"/k\"\n", &["gateway.manager"][..]),
        ] {
            let err = parse_err(text);

            for key in lacking {
                assert!(err.contains(key), "{text:?}: {err}");
            }
            assert_eq!(
                err.contains("gateway.manager"),
                lacking.contains(&"gateway.manager"),
                "{text:?}: {err}"
            );
        }
    }

    #[test]
    fn an_absent_file_is_refused_with_its_path_and_the_keys_to_set() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");

        let err = format!("{:#}", load(&file, Path::new(HOME)).unwrap_err());

        assert!(err.contains(&file.display().to_string()), "{err}");
        assert!(err.contains("gateway.manager"), "{err}");
        assert!(err.contains("gateway.key_file"), "{err}");
    }

    #[test]
    fn a_file_that_cannot_be_read_is_refused_with_its_cause_not_as_absent() {
        let dir = tempfile::tempdir().unwrap();

        let err = format!("{:#}", load(dir.path(), Path::new(HOME)).unwrap_err());

        assert!(err.starts_with("cannot read"), "{err}");
        assert!(!err.contains("gateway.manager"), "{err}");
    }

    #[test]
    fn the_file_lives_under_xdg_config_home_when_it_is_absolute() {
        let path = path(env(&[("XDG_CONFIG_HOME", "/cfg"), ("HOME", HOME)])).unwrap();

        assert_eq!(path, PathBuf::from("/cfg/ai-task/config.toml"));
    }

    #[test]
    fn the_file_falls_back_to_home_without_an_absolute_xdg_config_home() {
        for pairs in [
            &[("HOME", HOME)][..],
            &[("XDG_CONFIG_HOME", ""), ("HOME", HOME)][..],
            &[("XDG_CONFIG_HOME", "cfg"), ("HOME", HOME)][..],
        ] {
            let path = path(env(pairs)).unwrap();

            assert_eq!(
                path,
                PathBuf::from("/home/someone/.config/ai-task/config.toml"),
                "{pairs:?}"
            );
        }
    }

    #[test]
    fn no_file_is_found_without_home() {
        for pairs in [&[][..], &[("HOME", "")][..], &[("HOME", "relative")][..]] {
            let err = format!("{:#}", path(env(pairs)).unwrap_err());

            assert!(err.contains("HOME"), "{pairs:?}: {err}");
        }
    }
}
