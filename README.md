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
| [`ai-task text embed`](docs/commands.md#text-embed) | Turns a file of texts into the vectors a search compares |
| [`ai-task gateway stop`](docs/commands.md#gateway-stop) | Stops the gateway, unless a model is at work |

## What It Needs

- Fedora 44 on x86-64, the one system it is built and tested on.
- A llama-swap gateway on the same machine, reached on a loopback address, and its key in a file.
- The gateway's manager: a program that says whether the gateway runs, starts it and stops it, by the
  few commands [the command reference](docs/commands.md#the-gateways-manager) lists. ai-task starts a
  stopped gateway through it and configures nothing.
- A model for each task: behind sd-server, of
  [stable-diffusion.cpp](https://github.com/leejet/stable-diffusion.cpp), for an image; behind
  llama-server, of [llama.cpp](https://github.com/ggml-org/llama.cpp), for an embedding.

This version runs against llama-swap v286, sd-server `master-1307-0a45f1e` and llama-server v1.2.0; part of
its tests read answers of earlier ones.

## Installing It

The binary of a release, with GitHub's command line, `<owner>` being the account this repository is
under:

```bash
dir=$(mktemp -d)
gh release download v0.1.0 -R <owner>/ai-task -D "$dir"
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
manager = "~/.local/bin/manager"   # the gateway's manager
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
