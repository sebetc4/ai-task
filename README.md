# ai-task

A command-line client that hands a task to the local models a
[llama-swap](https://github.com/mostlygeek/llama-swap) gateway serves: files in, a file out, one
line back. It is made for a coding agent that runs commands: the agent gives paths, so neither the
input nor the result passes through its context.

```bash
ai-task image generate --prompt cover.prompt.txt --out cover.png
```

```
cover.png model=flux-3-image-klein seed=1390849818 time=19.6s swap
```

| Command | What it does |
|---|---|
| [`ai-task image generate`](docs/commands.md#image-generate) | Makes an image from a prompt, or the same image again from its recipe |
| [`ai-task image edit`](docs/commands.md#image-edit) | Changes a photograph as an instruction says, on a model of this machine alone |
| [`ai-task text generate`](docs/commands.md#text-generate) | Has a language model answer an instruction on a text, and on an image when there is one, for one text or a file of them |
| [`ai-task run`](docs/commands.md#run) | Leads an agent's client, such as Claude Code, on a local model for a whole session, the gateway's key never shown to it |
| [`ai-task text embed`](docs/commands.md#text-embed) | Turns a file of texts into the vectors a search compares |
| [`ai-task models`](docs/commands.md#models) | Lists the models the gateway serves, with what each can do |
| [`ai-task queue`](docs/commands.md#queue) | Tells what runs on the local models and what waits for its turn |
| [`ai-task gateway stop`](docs/commands.md#gateway-stop) | Stops the gateway, unless a model is at work |

## What It Works With

ai-task runs no model and configures none. Two programs on the same machine do, and it talks to both:

| Program | What it does | What ai-task asks of it |
|---|---|---|
| The gateway, [llama-swap](https://github.com/mostlygeek/llama-swap) | Serves every model at one address, and loads the one a request names | The work: which models it serves, then the image, the text or the vectors, over HTTP with the gateway's key |
| The gateway's manager, [ai-ctl](https://github.com/sebetc4/ai-ctl) | Installs llama-swap, writes its configuration and its key, starts it and stops it | The gateway's state, by commands: whether it runs and at which address, its start when a task finds it stopped, its stop |

A task asks ai-ctl where the gateway is, then sends its request to llama-swap itself: no prompt, text or image goes
through ai-ctl. Another manager can take ai-ctl's place, if it answers
[the same few commands](docs/commands.md#the-gateways-manager).

## What It Needs

- Fedora 44 on x86-64, the one system it is built and tested on.
- ai-ctl, or another manager, and the gateway it runs, on a loopback address of the same machine.
- A model for each task: behind sd-server, of
  [stable-diffusion.cpp](https://github.com/leejet/stable-diffusion.cpp), for an image or an edit; behind
  llama-server, of [llama.cpp](https://github.com/ggml-org/llama.cpp), for an embedding; behind a server of
  `/v1/chat/completions`, such as Basalt, for a text.

This version runs against ai-ctl 0.5.1, llama-swap v286, sd-server `master-1307-0a45f1e`, llama-server v1.2.0 and Basalt v0.11.0; part of
its tests read answers of earlier ones.

## Installing It

The binary of a release, with GitHub's command line, `<owner>` being the account this repository is
under:

```bash
dir=$(mktemp -d)
gh release download v0.2.1 -R <owner>/ai-task -D "$dir"
(cd "$dir" && sha256sum -c SHA256SUMS) && install -Dm 0755 "$dir/ai-task" ~/.local/bin/ai-task
ai-task --version
```

`SHA256SUMS` comes from the same release as the binary: it detects a corrupt download, not a replaced
release.

Or from the sources, with [rustup](https://rustup.rs) and a linker, such as Fedora's `gcc`:

```bash
cargo build --release
install -Dm 0755 target/release/ai-task ~/.local/bin/ai-task
```

## Configuring It

ai-task reads `~/.config/ai-task/config.toml`, where two keys are required:

```toml
[gateway]
manager = "~/.local/bin/manager"   # the gateway's manager, ai-ctl or another
key_file = "~/.local/state/key"    # the file holding the gateway's key, which its owner alone may read
```

A task reads and writes under the working directory alone, its hidden files left out; `paths.allowed` adds
others. Every key is in [the command reference](docs/commands.md#configuration).

## Documentation

- [Command Reference](docs/commands.md): each command, the configuration, the output, the record.
- [Security](docs/security.md): where the key and the inputs go, and what an agent reaches through
  ai-task.
- [Development](docs/development.md): how the crate is built, tested and released.

## License

MIT, in [LICENSE](LICENSE).
