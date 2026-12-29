# Changelog — ai-task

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
