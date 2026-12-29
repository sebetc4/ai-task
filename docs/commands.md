# Command Reference

What every command of ai-task shares, its configuration and what it asks of the gateway and of its
manager, then each command. Where the key and the inputs go is in [security.md](security.md).

## What Every Command Shares

### Inputs And Outputs

A task takes paths, never contents, and writes its output whole or not at all. It keeps an existing file
unless `--force` is given. The directory of an output must exist. The paths a task may read and write are
in [security.md](security.md#paths).

### The Line

A task that succeeds prints one line: the path written, `model=` and the model, the task's own figures as
`<name>=<value>`, `time=` and the run's seconds, then `swap` when the request loaded the model:

```
images/cover.png model=flux-3-image-klein seed=7 time=19.2s swap
```

A path or a value that is empty or holds a space, a control character, a double quote or a backslash is quoted
and escaped as Rust writes a string, a byte that is no UTF-8 as `\xNN`, so that each word of the line
reads back.

Errors go to stderr on one line, as `error: …`, with their causes and what to do. No command prints a prompt, a text to
embed, a model's answer or the key.

### Exit Status

| Status | Meaning |
|---|---|
| `0` | The command did its work |
| `1` | The run failed; stderr says why and what to do |
| `2` | The command line cannot be read; `--help` gives what each command takes |

### The Record

Each task's run, failed or not, appends one JSON line to `$XDG_STATE_HOME/ai-task/delegations.jsonl`,
under `~/.local/state` when `XDG_STATE_HOME` is unset or not absolute:

```json
{"at":"2026-11-29T10:04:05Z","task":"image","model":"flux-3-image-klein","inputs":["/library/briefs/cover.md"],"output":"/library/images/cover.png","tokens":null,"seconds":19.24,"swap":true,"status":0}
```

| Field | Holds |
|---|---|
| `at` | The run's start, in UTC |
| `task` | `image` or `embedding` |
| `model` | The model chosen |
| `inputs`, `output` | Absolute paths |
| `tokens` | `{"prompt": …, "completion": …}`, for a task whose answer counts them |
| `seconds` | The run's time, to the millisecond |
| `swap` | Whether the request loaded the model |
| `status` | The exit status |

`null` stands for what a run did not reach, or its task does not count. A record that cannot be written is
a warning on stderr and leaves the run's status as it is.

## Configuration

`$XDG_CONFIG_HOME/ai-task/config.toml`, under `~/.config` when `XDG_CONFIG_HOME` is unset or not absolute:

```toml
[gateway]
manager = "~/.local/bin/manager"    # required: the gateway's manager
key_file = "~/.local/state/key"     # required: the file holding the gateway's key
timeout = 540                       # the seconds a run may wait on the gateway, 540 by default

[paths]
allowed = ["~/library"]             # directories allowed beside the working directory

[models]
image = "flux"                      # the model of a task, by the task's name
embedding = "embedder"
```

- A path is absolute or starts with `~/`, which stands for `HOME`.
- A key ai-task does not know, a task it does not hold under `models` and a value of the wrong kind are
  refused with their line, so that a misspelt key is never left unread.
- `gateway.timeout` bounds the whole of a run's wait: the manager, the gateway's start, the connections, a
  model's load, another client's request before its own. Its default lets ai-task's own error come before
  the ten minutes an agent's shell may allow a command.

### The Model A Task Runs On

The model is the one `--model` names, else the one `models.<task>` names, whatever capabilities it
declares. With neither, it is the one model that declares the task's capability in `/v1/models`:

| Task | Capability |
|---|---|
| `image` | `image_generation` |
| `embedding` | `embeddings` |

When no model declares it, or several do, the run is refused with the models to choose from and the setting
to add. A model named and not served is refused with those the gateway serves.

## The Gateway

A task that finds the gateway stopped starts it and leaves it running
([security.md](security.md#the-gateways-start)). [`gateway stop`](#gateway-stop) alone stops it.

### The Gateway's Manager

ai-task runs the program `gateway.manager` names, without a shell and with nothing on its standard input:

| Command | When | What it must do |
|---|---|---|
| `status --json` | Once a run, and again around a start | Print the document below, with exit status 0 while the gateway runs, 3 while it does not |
| `up` | The gateway is stopped | Start it with its output kept apart from `up`'s own, return once it answers, exit 0 |
| `down` | [`gateway stop`](#gateway-stop) | Stop it, return once its processes have ended, exit 0 |
| `doctor --json` | `up` or `down` failed | Print the checks it makes, below |

ai-task never runs `logs`: an error names it as the command that prints the gateway's log.

`status --json` gives the gateway's address and PID, or the model servers left running without it, which
keep ai-task from starting one beside them:

```json
{"running": true, "gateway": {"listen": "127.0.0.1:8080", "pid": 4242}, "leftovers": []}
{"running": false, "leftovers": [{"name": "llama-server", "pid": 4243}]}
```

`doctor --json` gives its checks by section; ai-task tells those whose `status` is `fail`:

```json
{"sections": [{"name": "Gateway", "checks": [{"name": "Port", "status": "fail", "detail": "8080 is taken"}]}]}
```

Other fields are ignored. A document past 1 MiB, another exit status of `status --json`, or one its
document contradicts, is refused.

### What The Gateway Serves

ai-task asks llama-swap for `/v1/models`, `/running`, `/v1/images/generations`, `/v1/embeddings` and
`/upstream/<model>/tokenize`, all with the one key. Beside its capability, a model needs:

- **For an image**: a `cmd`, in `/running`, that names each of the model's files by the path sd-server gives
  in its answer.
- **For an embedding**, in `/v1/models`: its window, `context_length`, and under
  `meta.llamaswap.embedding`:

| Field | Holds |
|---|---|
| `dimension` | The count of components of a vector |
| `normalized` | Whether the vectors are of length 1 |
| `document`, `query` | What goes before a text of each role, possibly nothing |
| `identity` | A text that changes when the model's files, its server's build or its device do |

How a model gets its capabilities and its metadata is in
[llama-swap's configuration](https://github.com/mostlygeek/llama-swap/blob/v286/docs/config.example.yaml).

## `image generate`

```
ai-task image generate --prompt <FILE> --out <PNG> [--model <MODEL>] [--size <WxH>] [--seed <SEED>] [--force]
ai-task image generate --recipe <FILE> --out <PNG> [--force]
```

Makes an image from a prompt, or again from its recipe, and writes its recipe beside it, as
`<PNG>.recipe.json`.

| Option | Holds |
|---|---|
| `--prompt <FILE>` | The file holding the prompt, in UTF-8, at most 64 KiB; the blank space around it is cut. An empty prompt is refused, and one that holds `sd_cpp_extra_args` ([security.md](security.md#what-an-agent-reaches-through-ai-task)) |
| `--recipe <FILE>` | A recipe, which gives the model, the prompt, the size, the seed and the steps; refused beside `--prompt`, `--model`, `--size` or `--seed` |
| `--out <PNG>` | The PNG to write; its recipe goes beside it |
| `--model <MODEL>` | [The model](#the-model-a-task-runs-on) |
| `--size <WxH>` | The width and the height in pixels, each a multiple of 16 up to 4096; `1024x1024` by default |
| `--seed <SEED>` | The seed, from 0 to 4294967295; by default one drawn at random below 2³¹ |
| `--force` | Replace the image and its recipe when either exists |

The steps, the guidance, the sampler and the negative prompt are the model's own, as the gateway runs it; a
replay alone sets the steps, to its recipe's.

The line gives the seed; an image counts no tokens:

```
images/cover.png model=flux-3-image-klein seed=1390849818 time=19.6s swap
```

An image is kept only when the answer says it ran the prompt and the seed sent, on the files of the model
asked. When it is written and its recipe cannot be, the run fails and says so.

### The Recipe

```json
{
  "model": "flux-3-image-klein",
  "build": "master-1307-0a45f1e",
  "route": "/v1/images/generations",
  "generation_info": {
    "prompt": "A red apple on a white plate, studio photograph",
    "negative_prompt": "",
    "seed": 7,
    "width": 256,
    "height": 256,
    "sample_params": {
      "sample_method": "euler",
      "scheduler": "discrete",
      "sample_steps": 16,
      "eta": 0.0,
      "guidance": { "txt_cfg": 1.0 }
    },
    "models": {
      "model": "model.safetensors",
      "text": "Qwen3VL-4B-Instruct-F16.gguf",
      "vae": "ae.safetensors"
    }
  }
}
```

`build` is the folder of the `sd-server` program in the model's `cmd`, `null` when it runs another program.
The files are named without their folders.

With the same build and the same files, FLUX.3 Image Klein gives the same PNG byte for byte. A recipe whose
model the gateway no longer serves is refused: another model would make another image.

## `text embed`

```
ai-task text embed --texts <JSONL> --as <document|query> --out <JSON> [--model <MODEL>] [--force]
```

Turns each text of a file into a vector. A search embeds its documents once, then each request as a query,
and compares the vectors.

| Option | Holds |
|---|---|
| `--texts <JSONL>` | The texts, one JSON object a line, `{"id": "…", "text": "…"}`, at most 256 KiB and 1,024 texts |
| `--as <document\|query>` | What the texts are to the search: `document` for what it looks through, `query` for what it looks for |
| `--out <JSON>` | The file of vectors to write |
| `--model <MODEL>` | [The model](#the-model-a-task-runs-on) |
| `--force` | Replace the vectors when their file exists |

An empty file, a line that is no such object, another field, an empty id or text and an id given twice are
refused by the line's number, never by what the line holds.

ai-task puts the model's form for the role before each text. A text must then count fewer tokens than the
model's window: one that does not is refused by its line before any embedding, and none is cut.

The file goes to the model in one request, during which a model that takes one request at a time answers no
one else: the size of the file sets how long another client's search may wait. While the model is busy or
loads, ai-task asks again until `gateway.timeout`.

```json
{
  "model": "embeddinggemma-2",
  "identity": "llama.cpp v1.2.0 2026-12-26T18:35:18Z cpu sha256:6f1b…",
  "dimension": 768,
  "normalized": true,
  "forms": { "document": "title: none | text: ", "query": "task: search result | query: " },
  "role": "document",
  "vectors": [{ "id": "entry-0", "vector": [0.04183244, "…"] }]
}
```

The vectors come in the texts' order. Two files compare when their `identity` and their `forms` are the
same: when either changes, embed the documents again.

The line gives the role, the count of texts, the dimension and the tokens read:

```
vectors.json model=embeddinggemma-2 role=document texts=9 dimension=768 tokens=4180 time=15.3s
```

## `gateway stop`

```
ai-task gateway stop
```

Stops the gateway and frees what its models hold; the next task starts it again. It prints
`gateway stopped`, or `gateway already stopped`, which is no error. While a model loads or answers a
request, whoever sent it, the gateway is left running and the run fails with the models at work, after 6 s
in which a request about to end may do so ([security.md](security.md#the-gateways-stop)). It is no task's
run: the record gets no line.
