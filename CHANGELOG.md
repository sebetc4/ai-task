# Changelog — ai-task

## 0.3.0 — 2026-12-30

The edit of a photograph, on a model of the same machine, and a prompt put in the form its image model takes.

- `ai-task image edit --image <IMAGE> --instruction <FILE> --out <PNG>` changes a JPEG, a PNG or a WebP as an instruction
  says, with `--model`, `--size`, `--seed`, `--priority` and `--force`. `--recipe` in place of `--instruction` makes an edit
  of the same photograph again, and is refused on a photograph changed since.
- The photograph is sent upright, in sRGB, without its EXIF nor its name, and to a model of this machine alone: one that a
  peer of the gateway serves is refused. Without `--size`, an edit has the photograph's size, brought down to the area of
  1920×1088 when it is larger.
- An edit is kept only when the answer says it read the photograph and made the size asked: sd-server answers with an image
  made from the instruction alone when it cannot read one.
- `models.edit` sets the model of an edit in the configuration, and the record names its runs `edit`.
- `[prompts.<MODEL>]` in the configuration has a language model rewrite the prompt of `image generate` in the form an image model
  takes, by its publisher's instructions, before the image. The recipe keeps the caller's prompt beside the one sent.
- The brackets of a prompt, `( )` and `[ ]`, are escaped, so that they are painted: `sd-server` read them as the weight of the
  words inside, and a text such as `OPEN (24 h)` lost its own. A prompt that set such weights on purpose no longer does.
- An error on the command line, and the warning of a run that could not be recorded, escape the control characters of the values
  they repeat, as every other error did.

## 0.2.1 — 2026-12-29

The first release published of 0.2: the build of 0.2.0 stopped on its own tests, and nothing of it was published. This one
holds what 0.2.0's entry says, below, and no other change for who uses it.

## 0.2.0 — 2026-12-29

Texts, whole sessions of an agent's client, and one queue for every request made of a local model.

- `ai-task text generate --instruction <FILE> --text <FILE> --out <JSON>` has a language model answer an instruction on
  a text, and on an image with `--image`. `--schema` holds the answer to a JSON Schema, `--max-tokens` bounds it and
  `--no-reasoning` has it given at once. An answer is written only when it is whole, with the model and the build that
  gave it. `--requests <JSONL>` takes a file of many requests, each answered or failed alone.
- `ai-task run -- <COMMAND>` leads an agent's client, such as Claude Code, OpenCode or Codex, on a local model for a
  whole session. The client gets an address and a token of its own, never the gateway's key, and reaches one model by
  three routes. `--label` names the session, and one line tells what it cost.
- Every request waits its turn in one queue, whichever command asked for it. `--priority` gives its level: `interactive`,
  `normal` or `background`, which waits as long as it takes. A session keeps its model between its requests, and lets a
  higher request by without its client seeing an error.
- `ai-task queue`, with `--json`, tells what runs and what waits.
- `ai-task models`, with `--json`, lists the models the gateway serves, their windows and what each can do.
- `models.text` and `models.session` set the model of a text and of a session in the configuration.

What changes for a user of 0.1.0:

- An image or a file of vectors may wait for its turn. Its line then holds `waited=`, before `time=`, and each line of the
  record holds `waited`.
- `ai-task gateway stop` is refused at once while a request runs or waits, or a session lasts, and names it.

## 0.1.0 — 2026-12-29

The first release: images, text embeddings and the gateway's stop, for Fedora 44.

- `ai-task image generate --prompt <FILE> --out <PNG>` makes an image on a local model, with `--model`, `--size`,
  `--seed` and `--force`, and writes its recipe beside it, as `<PNG>.recipe.json`. `--recipe <FILE>` makes the
  same image again, on its recipe's model, prompt, size, seed and steps. An image is kept only when the answer
  says it ran the prompt and the seed sent, on the files of the model asked; neither it nor its recipe names a
  folder of the machine.
- `ai-task text embed --texts <JSONL> --as <document|query> --out <JSON>` turns a file of texts into the vectors a
  search compares, with `--model` and `--force`. The texts go in the form their model publishes for their role;
  one that fills the model's window is refused by its line, and none is cut. The file of vectors says what two
  files must share to compare.
- `ai-task gateway stop` stops the gateway, and leaves it running while a model loads or answers a request,
  whoever sent it.
- A task starts the gateway when it is stopped, one run at a time and never beside a model server that runs
  without it, and leaves it running.
- The model is the one `--model` names, else the one the configuration sets for the task, else the one model that
  declares the task's capability; several or none are refused with the models to choose from.
- The configuration, `~/.config/ai-task/config.toml`: the gateway's manager and the key's file, required; the time
  a run may wait, the directories allowed and the model per task, optional. It is read whole or refused with the
  line at fault.
- The gateway's key leaves only for a loopback address on which the gateway's own process listens. A key file
  another account can read is refused.
- A task reads and writes under the working directory and the directories allowed, never a hidden file, the key's
  file nor the configuration. An output is written whole or not at all, and an existing file is kept without
  `--force`.
- A run prints one line, the path written and the task's figures, or one error that says what to do. Each task's
  run is recorded in `~/.local/state/ai-task/delegations.jsonl`, without its input, its answer or the key.
