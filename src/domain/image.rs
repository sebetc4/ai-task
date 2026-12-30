use std::fmt;
use std::str::FromStr;

use anyhow::{Result, bail};

use crate::domain::gateway::Running;

#[derive(Debug, PartialEq, Eq)]
pub struct Task {
    pub name: &'static str,
    pub capability: &'static str,
}

pub const GENERATION: Task = Task {
    name: "image",
    capability: "image_generation",
};

pub const EDIT: Task = Task {
    name: "edit",
    capability: "image_to_image",
};

/// sd-server makes another size than the one asked when a side is no multiple of it.
const SIDE_STEP: u32 = 16;

/// The largest step of the models that edit: one that rounds a side to it, in silence, keeps it.
const EDIT_SIDE_STEP: u32 = 32;

/// In pixels: an edit of that area takes some twenty seconds.
const EDIT_AREA: f64 = 1920.0 * 1088.0;

const SIDE_LIMIT: u32 = 4096;

pub const PROMPT_LIMIT: usize = 64 << 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

impl Size {
    pub fn new(width: u32, height: u32) -> Result<Size, String> {
        Size::in_steps(width, height, SIDE_STEP)
    }

    pub fn of_an_edit(width: u32, height: u32) -> Result<Size, String> {
        Size::in_steps(width, height, EDIT_SIDE_STEP)
    }

    /// The size a photograph is sent at, which is its edit's unless another is asked.
    pub fn of_photograph(width: u32, height: u32) -> Result<Size, String> {
        let area = f64::from(width) * f64::from(height);
        let scale = (EDIT_AREA / area).sqrt().min(1.0);
        let step = f64::from(EDIT_SIDE_STEP);
        let side = |pixels| (f64::from(pixels) * scale / step).round() as u32 * EDIT_SIDE_STEP;
        Size::of_an_edit(side(width), side(height))
    }

    fn in_steps(width: u32, height: u32, step: u32) -> Result<Size, String> {
        let asked = format!("{width}x{height}");
        if width == 0 || height == 0 {
            return Err(format!(
                "`{asked}` is no size: each side holds a pixel at least"
            ));
        }
        if width > SIDE_LIMIT || height > SIDE_LIMIT {
            return Err(format!(
                "`{asked}` is larger than sd-server makes: each side at most {SIDE_LIMIT} pixels"
            ));
        }
        if !width.is_multiple_of(step) || !height.is_multiple_of(step) {
            return Err(format!(
                "`{asked}` is no size the image models make as asked: each side is a multiple of \
                 {step}"
            ));
        }
        Ok(Size { width, height })
    }
}

impl FromStr for Size {
    type Err = String;

    fn from_str(text: &str) -> Result<Size, String> {
        let (width, height) = sides(text)?;
        Size::new(width, height)
    }
}

pub fn edit_size(text: &str) -> Result<Size, String> {
    let (width, height) = sides(text)?;
    Size::of_an_edit(width, height)
}

fn sides(text: &str) -> Result<(u32, u32), String> {
    let side = |part: &str| -> Option<u32> {
        let digits_alone = part.bytes().all(|b| b.is_ascii_digit());
        part.parse().ok().filter(|_| digits_alone)
    };
    text.split_once('x')
        .and_then(|(width, height)| Some((side(width)?, side(height)?)))
        .ok_or_else(|| {
            format!(
                "`{text}` is no size: write `<W>x<H>`, such as `1024x1024`, each side a whole \
                 number of pixels"
            )
        })
}

impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub prompt: String,
    pub size: Size,
    pub seed: u32,
    pub steps: Option<u32>,
    /// The PNG to edit; an image is made from the prompt alone without one.
    pub photograph: Option<Vec<u8>>,
}

impl Request {
    pub fn task(&self) -> &'static Task {
        match self.photograph {
            Some(_) => &EDIT,
            None => &GENERATION,
        }
    }
}

/// `what` is the word the command has for it, `prompt` or `instruction`.
pub fn checked_prompt<'a>(text: &'a str, what: &str) -> Result<&'a str> {
    let prompt = text.trim();
    if prompt.is_empty() {
        bail!("the {what} is empty: write into its file what the image is to show");
    }
    if prompt.len() > PROMPT_LIMIT {
        bail!(
            "the {what} holds {} bytes, more than the {PROMPT_LIMIT} bytes ai-task sends",
            prompt.len()
        );
    }
    if prompt.to_ascii_lowercase().contains("sd_cpp_extra_args") {
        bail!(
            "the {what} holds `<sd_cpp_extra_args>`, sd-server's own arguments, which set the \
             size without a bound and name files on the host: ai-task writes them itself, so \
             remove the tag from it"
        );
    }
    Ok(prompt)
}

/// sd-server reads a bracket as the weight of the words inside, and paints it only after a backslash.
pub fn with_brackets_escaped(prompt: &str) -> String {
    let mut escaped = String::with_capacity(prompt.len());
    let mut after_a_backslash = false;
    for letter in prompt.chars() {
        if matches!(letter, '(' | ')' | '[' | ']') && !after_a_backslash {
            escaped.push('\\');
        }
        escaped.push(letter);
        after_a_backslash = letter == '\\' && !after_a_backslash;
    }
    escaped
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    pub prompt: String,
    pub seed: i64,
    pub files: Vec<String>,
    pub size: Size,
    /// The images its program read.
    pub references: usize,
}

/// An image's answer names no model: its files stand for it.
pub fn check_made(made: &Made, request: &Request, cmd: &str) -> Result<()> {
    let seed = request.seed;
    if made.prompt != request.prompt {
        bail!(
            "the image's answer ran another prompt than the one sent: ai-task keeps no image the \
             gateway made for another request"
        );
    }
    if made.seed != i64::from(seed) {
        bail!(
            "the image's answer ran seed {} where seed {seed} was sent: ai-task keeps no image the \
             gateway made for another request",
            made.seed
        );
    }
    if request.photograph.is_some() {
        if made.references != 1 {
            bail!(
                "the edit's answer read {} images where one photograph was sent: ai-task keeps no \
                 edit made of anything else",
                made.references
            );
        }
        if made.size != request.size {
            bail!(
                "the edit's answer is of {} where {} was asked: ai-task keeps no edit of another \
                 size",
                made.size,
                request.size
            );
        }
    }
    if made.files.is_empty() {
        bail!(
            "the image's answer names no file of its model in its `generation_info`: ai-task keeps \
             no image it cannot tell from another model's"
        );
    }
    if let Some(file) = made
        .files
        .iter()
        .find(|file| !cmd.split_whitespace().any(|word| word == *file))
    {
        bail!(
            "the image's answer was made with `{file}`, which the model's command line in \
             `/running` does not load: ai-task keeps no image from another model"
        );
    }
    Ok(())
}

/// The folder of the `sd-server` program, such as `master-1307-0a45f1e`.
pub fn server_build(cmd: &str) -> Option<String> {
    let dir = cmd
        .split_whitespace()
        .find_map(|word| word.strip_suffix("/sd-server"))?;
    let build = dir.rsplit('/').next().filter(|build| !build.is_empty())?;
    Some(build.to_owned())
}

/// Another client may have swapped the model out after its answer: what ran before then counts.
pub fn command_line_of<'a>(
    model: &str,
    after: &'a [Running],
    before: &'a [Running],
) -> Option<&'a str> {
    let find = |runs: &'a [Running]| runs.iter().find(|run| run.model == model);
    find(after)
        .or_else(|| find(before))
        .map(|run| run.command_line.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As `/running` gives it, in tests/fixtures/image/running-flux.http.
    const CMD: &str = "<bin>/manager guard --model flux-3-image-klein --ram-mib 19559 \
        --reserve-mib 8192 --\n\
        <builds>/stable-diffusion.cpp/master-1307-0a45f1e/sd-server\n\
        --listen-ip 127.0.0.1\n--listen-port 5804\n--eager-load\n\
        --api-key-file <state>/api-key\n\
        --diffusion-model <models>/image/flux-3-image-klein/model.safetensors\n\
        --llm <models>/image/flux-3-image-klein/Qwen3VL-4B-Instruct-F16.gguf\n\
        --vae <models>/image/flux-3-image-klein/ae.safetensors\n\
        --cfg-scale 1\n--offload-to-cpu\n--sampling-method euler\n--steps 16\n";

    const PROMPT: &str = "A red apple on a white plate, studio photograph";

    const SIZE: Size = Size {
        width: 256,
        height: 256,
    };

    fn made() -> Made {
        Made {
            prompt: PROMPT.to_owned(),
            seed: 7,
            files: vec![
                "<models>/image/flux-3-image-klein/model.safetensors".to_owned(),
                "<models>/image/flux-3-image-klein/Qwen3VL-4B-Instruct-F16.gguf".to_owned(),
                "<models>/image/flux-3-image-klein/ae.safetensors".to_owned(),
            ],
            size: SIZE,
            references: 0,
        }
    }

    fn edited() -> Made {
        Made {
            references: 1,
            ..made()
        }
    }

    fn edit() -> Request {
        Request {
            photograph: Some(b"\x89PNG".to_vec()),
            ..request(PROMPT, 7)
        }
    }

    fn request(prompt: &str, seed: u32) -> Request {
        Request {
            prompt: prompt.to_owned(),
            size: SIZE,
            seed,
            steps: None,
            photograph: None,
        }
    }

    fn run(model: &str, state: &str, cmd: &str) -> Running {
        Running {
            model: model.to_owned(),
            state: state.to_owned(),
            command_line: cmd.to_owned(),
            proxy: String::new(),
        }
    }

    #[test]
    fn a_size_is_read_as_its_width_and_its_height() {
        for (text, width, height) in [
            ("1024x1024", 1024, 1024),
            ("2048x896", 2048, 896),
            ("16x4096", 16, 4096),
        ] {
            assert_eq!(text.parse(), Ok(Size { width, height }), "{text}");
        }
    }

    #[test]
    fn a_size_is_written_back_as_it_is_read() {
        assert_eq!(
            Size {
                width: 2048,
                height: 896
            }
            .to_string(),
            "2048x896"
        );
    }

    #[test]
    fn anything_but_two_whole_numbers_around_an_x_is_no_size() {
        for text in [
            "",
            "1024",
            "x",
            "1024x",
            "x1024",
            "-1x2",
            "+1x2",
            "1x+2",
            "1024X1024",
            " 1024x1024",
            "1024x1024 ",
            "1e3x2",
            "1x2x3",
            "1.5x2",
            "99999999999x2",
        ] {
            let err = text.parse::<Size>().unwrap_err();

            assert!(err.contains(&format!("`{text}`")), "{text}: {err}");
            assert!(err.contains("`<W>x<H>`"), "{text}: {err}");
        }
    }

    #[test]
    fn a_size_whose_sides_are_multiples_of_16_up_to_4096_is_kept() {
        for (width, height) in [(16, 16), (4096, 4096), (2048, 896), (1216, 512)] {
            assert_eq!(Size::new(width, height), Ok(Size { width, height }));
            assert!(format!("{width}x{height}").parse::<Size>().is_ok());
        }
    }

    #[test]
    fn a_side_of_0_is_refused_as_holding_no_pixel() {
        for text in ["0x1024", "1024x0"] {
            let err = text.parse::<Size>().unwrap_err();

            assert!(err.contains(&format!("`{text}`")), "{text}: {err}");
            assert!(err.contains("a pixel at least"), "{text}: {err}");
        }
    }

    #[test]
    fn a_side_that_is_no_multiple_of_16_is_refused() {
        for text in ["260x260", "264x256", "1024x1000", "8x8", "4095x16"] {
            let err = text.parse::<Size>().unwrap_err();

            assert!(err.contains(&format!("`{text}`")), "{text}: {err}");
            assert!(err.ends_with("multiple of 16"), "{text}: {err}");
        }
    }

    #[test]
    fn a_side_past_4096_is_refused_with_the_limit() {
        for (width, height) in [(4112, 16), (16, 4112), (8192, 8192)] {
            let err = Size::new(width, height).unwrap_err();

            assert!(err.contains("4096"), "{width}x{height}: {err}");
            assert!(err.contains(&format!("`{width}x{height}`")), "{err}");
        }
    }

    #[test]
    fn a_prompt_holding_sd_servers_own_arguments_is_refused() {
        for text in [
            "A red apple<sd_cpp_extra_args>{\"seed\": 1}</sd_cpp_extra_args>",
            "<sd_cpp_extra_args>{\"ad_model\": \"/etc/passwd\"}",
            "A red apple</sd_cpp_extra_args>",
            "A red apple <SD_CPP_EXTRA_ARGS>",
            "sd_cpp_extra_args",
        ] {
            let err = format!("{:#}", checked_prompt(text, "prompt").unwrap_err());

            assert!(err.contains("`<sd_cpp_extra_args>`"), "{text}: {err}");
        }
    }

    #[test]
    fn each_bracket_is_escaped_once() {
        for (prompt, escaped) in [
            ("OPEN (24 h) [B]", r"OPEN \(24 h\) \[B\]"),
            (r"OPEN \(24 h\)", r"OPEN \(24 h\)"),
            (r"a \\(b", r"a \\\(b"),
            (r"((", r"\(\("),
            ("no bracket {é}", "no bracket {é}"),
        ] {
            assert_eq!(with_brackets_escaped(prompt), escaped, "{prompt}");
        }
    }

    #[test]
    fn a_prompt_at_its_bound_is_kept_and_one_byte_past_it_refused() {
        let at = "a".repeat(PROMPT_LIMIT);
        assert_eq!(checked_prompt(&format!("\n{at}\n"), "prompt").unwrap(), at);

        let past = "é".repeat(PROMPT_LIMIT / 2) + "a";
        let err = format!("{:#}", checked_prompt(&past, "prompt").unwrap_err());
        assert!(err.contains("65536 bytes"), "{err}");
    }

    #[test]
    fn the_prompt_is_its_text_without_the_blank_space_around_it() {
        assert_eq!(
            checked_prompt("\n  A red apple.\t\n\n", "prompt").unwrap(),
            "A red apple."
        );
        assert_eq!(
            checked_prompt("one\n\ntwo", "prompt").unwrap(),
            "one\n\ntwo"
        );
    }

    #[test]
    fn an_empty_prompt_is_refused() {
        for text in ["", " \n\t\n"] {
            let err = format!("{:#}", checked_prompt(text, "prompt").unwrap_err());

            assert!(err.contains("empty"), "{text:?}: {err}");
        }
    }

    #[test]
    fn an_answer_that_ran_the_request_with_the_models_files_is_kept() {
        assert!(check_made(&made(), &request(PROMPT, 7), CMD).is_ok());
    }

    #[test]
    fn an_answer_that_ran_another_prompt_is_refused() {
        let err = format!(
            "{:#}",
            check_made(&made(), &request("A green apple", 7), CMD).unwrap_err()
        );

        assert!(err.contains("another prompt"), "{err}");
    }

    #[test]
    fn an_answer_that_ran_another_seed_is_refused_with_both_named() {
        let err = format!(
            "{:#}",
            check_made(&made(), &request(PROMPT, 8), CMD).unwrap_err()
        );

        assert!(err.contains("seed 7"), "{err}");
        assert!(err.contains("seed 8"), "{err}");
    }

    #[test]
    fn an_answer_made_with_a_file_the_model_does_not_load_is_refused_with_it_named() {
        for file in [
            "<models>/image/z-image-turbo/model.safetensors",
            "<models>/image/flux-3-image-klein",
            "model.safetensors",
        ] {
            let mut made = made();
            made.files.push(file.to_owned());

            let err = format!(
                "{:#}",
                check_made(&made, &request(PROMPT, 7), CMD).unwrap_err()
            );

            assert!(err.contains(&format!("`{file}`")), "{file}: {err}");
            assert!(err.contains("`/running`"), "{file}: {err}");
        }
    }

    #[test]
    fn an_answer_naming_no_file_of_its_model_is_refused() {
        let made = Made {
            files: Vec::new(),
            ..made()
        };

        let err = format!(
            "{:#}",
            check_made(&made, &request(PROMPT, 7), CMD).unwrap_err()
        );

        assert!(err.contains("names no file"), "{err}");
    }

    #[test]
    fn a_request_with_a_photograph_is_an_edit_and_without_one_an_image() {
        assert_eq!(edit().task(), &EDIT);
        assert_eq!(request(PROMPT, 7).task(), &GENERATION);
    }

    #[test]
    fn an_edit_that_read_its_photograph_at_the_size_asked_is_kept() {
        assert!(check_made(&edited(), &edit(), CMD).is_ok());
    }

    #[test]
    fn an_edit_that_read_no_photograph_or_another_beside_it_is_refused() {
        for references in [0, 2] {
            let made = Made {
                references,
                ..made()
            };

            let err = format!("{:#}", check_made(&made, &edit(), CMD).unwrap_err());

            assert!(err.contains(&format!("read {references} images")), "{err}");
        }
    }

    #[test]
    fn an_edit_of_another_size_than_the_one_asked_is_refused_with_both_named() {
        let made = Made {
            size: Size {
                width: 256,
                height: 272,
            },
            ..edited()
        };

        let err = format!("{:#}", check_made(&made, &edit(), CMD).unwrap_err());

        assert!(err.contains("256x272"), "{err}");
        assert!(err.contains("256x256"), "{err}");
    }

    #[test]
    fn an_edits_size_has_sides_that_are_multiples_of_32_up_to_4096() {
        assert_eq!(
            edit_size("1920x1088"),
            Ok(Size {
                width: 1920,
                height: 1088
            })
        );
        assert!(Size::of_an_edit(32, 4096).is_ok());
        for text in ["1008x1008", "1024x688"] {
            let err = edit_size(text).unwrap_err();

            assert!(err.contains(&format!("`{text}`")), "{text}: {err}");
            assert!(err.ends_with("multiple of 32"), "{text}: {err}");
        }
        assert!(edit_size("4128x32").unwrap_err().contains("4096"));
        assert!(edit_size("0x32").unwrap_err().contains("a pixel at least"));
        assert!(edit_size("1024").unwrap_err().contains("`<W>x<H>`"));
    }

    #[test]
    fn a_photograph_keeps_its_size_to_the_nearest_multiple_of_32_up_to_the_area_of_1920x1088() {
        for (photograph, size) in [
            ((1920, 1088), "1920x1088"),
            ((1000, 750), "992x736"),
            ((1008, 752), "1024x768"),
            ((2048, 1153), "1920x1088"),
            ((4592, 8160), "1088x1920"),
            ((6000, 4000), "1760x1184"),
            ((2100, 990), "2112x992"),
            ((16, 16), "32x32"),
        ] {
            let sent = Size::of_photograph(photograph.0, photograph.1);

            assert_eq!(sent.unwrap().to_string(), size, "{photograph:?}");
        }
    }

    #[test]
    fn a_photograph_too_thin_for_a_size_is_refused() {
        for (width, height) in [(15, 400), (10_000, 200)] {
            assert!(
                Size::of_photograph(width, height).is_err(),
                "{width}x{height}"
            );
        }
    }

    #[test]
    fn the_build_is_the_directory_holding_sd_server() {
        assert_eq!(server_build(CMD).as_deref(), Some("master-1307-0a45f1e"));
        assert_eq!(
            server_build("/opt/b2/sd-server --listen-port 1").as_deref(),
            Some("b2")
        );
    }

    #[test]
    fn a_command_running_another_program_or_none_gives_no_build() {
        for cmd in [
            "",
            "\n",
            "sd-server --listen-port 1",
            "/sd-server --listen-port 1",
            "<builds>/llama.cpp/v1.0.0/llama-server --port 1",
            "/opt/b2/sd-server-cuda",
            "/opt/sd-server/run --listen-port 1",
        ] {
            assert_eq!(server_build(cmd), None, "{cmd:?}");
        }
    }

    #[test]
    fn the_models_command_comes_from_after_the_request_then_from_before() {
        let after = [run("flux", "ready", "after")];
        let before = [run("flux", "ready", "before")];
        let other = [run("qwen", "ready", "other")];

        assert_eq!(command_line_of("flux", &after, &before), Some("after"));
        assert_eq!(command_line_of("flux", &other, &before), Some("before"));
        assert_eq!(command_line_of("flux", &other, &other), None);
    }
}
