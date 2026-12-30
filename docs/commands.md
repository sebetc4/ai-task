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
`<name>=<value>`, `waited=` when it had to wait for [its turn](#the-queue), `time=` and the run's seconds, the wait
included, then `swap` when the request loaded the model:

```
images/cover.png model=flux-3-image-klein seed=7 time=19.2s swap
```

A path or a value that is empty or holds a space, a control character, a double quote or a backslash is quoted
and escaped as Rust writes a string, a byte that is no UTF-8 as `\xNN`, so that each word of the line
reads back.

Errors go to stderr on one line, as `error: …`, with their causes and what to do. No command prints a prompt, a
text, a model's answer or the key.

### Exit Status

| Status | Meaning |
|---|---|
| `0` | The command did its work |
| `1` | The run failed; stderr says why and what to do |
| `2` | The command line cannot be read; `--help` gives what each command takes |

### The Record

Each task's run, failed or not, and each request of a [file of requests](#many-requests-in-one-run), appends one
JSON line to `$XDG_STATE_HOME/ai-task/delegations.jsonl`, under `~/.local/state` when `XDG_STATE_HOME` is unset or not absolute:

```json
{"at":"2026-11-29T10:04:05Z","task":"image","model":"flux-3-image-klein","inputs":["/library/briefs/cover.md"],"output":"/library/images/cover.png","tokens":null,"seconds":19.24,"swap":true,"waited":0.0,"status":0}
```

| Field | Holds |
|---|---|
| `at` | The run's start, in UTC |
| `task` | `image`, `edit`, `text`, `embedding` or `session` |
| `model` | The model chosen |
| `inputs`, `output` | Absolute paths; `output` is `null` when a [file of requests](#many-requests-in-one-run) is refused whole |
| `tokens` | `{"prompt": …, "completion": …}`, for a task whose answer counts them |
| `seconds` | The run's time, to the millisecond |
| `swap` | Whether the request loaded the model |
| `waited` | The seconds the run waited for [its turn](#the-queue), `0` when it came at once |
| `status` | The exit status |

[A session](#run) adds its account: `label`, `requests`, `cached`, `uncounted`, `loads` and `held`, in seconds.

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
edit = "editor"
text = "writer"
session = "agent"
embedding = "embedder"
```

- A path is absolute or starts with `~/`, which stands for `HOME`.
- A key ai-task does not know, a task it does not hold under `models` and a value of the wrong kind are
  refused with their line, so that a misspelt key is never left unread.
- `gateway.timeout` bounds the whole of a run's wait: the manager, the gateway's start, the connections, a
  model's load, the wait for [its turn](#the-queue), another client's request before its own. In a
  [file of requests](#many-requests-in-one-run), it bounds each request, and at the level `background` it starts with the
  turn. Its default lets ai-task's own error come before
  the ten minutes an agent's shell may allow a command.

### The Form Of A Prompt

Some image models take their prompt in a form of their own, such as a long caption or a JSON document, which their publisher has a
language model write from a plain one. An entry of `prompts` has ai-task do so before `image generate` makes the image, so that a
caller gives a plain prompt whatever the model:

```toml
[prompts."poster-2.1"]                       # the image model, between quotes when its name holds a dot
model = "writer"                             # the language model that rewrites, the text task's by default
instructions = "~/prompts/poster.txt"        # required: what it is told first, from the image model's publisher
message = "Ratio: {ratio}\nIdea: {prompt}"   # what it is asked, "{prompt}" by default
schema = "~/prompts/poster.schema.json"      # the JSON Schema its answer is held to; without it, the answer is a text
field = "caption"                            # the field of that JSON that is the prompt, the whole JSON by default
max_tokens = 4096                            # its answer's bound, its reasoning included, 32,000 by default
request = { temperature = 1.0 }              # added to the request as it is
escape_brackets = true                       # by default
```

- In `message`, `{prompt}` stands for the caller's prompt, `{json_prompt}` for the same as a JSON string, its quotes included,
  `{width}` and `{height}` for the image's size, and `{ratio}` for it reduced, such as `16:9`.
- A rewrite may add words to paint that nobody asked for: say in `message` that the image shows no other text than the request's.
- `request` holds what the server of the language model takes, such as `temperature` or `chat_template_kwargs`. The fields ai-task
  writes itself, `model`, `messages`, `max_tokens`, `response_format` and `stream`, are refused there.
- An answer that is empty, cut or not what `schema` asks stops the run before any image, and so does a file that cannot be read.
- `sd-server` reads `( )` and `[ ]` in a prompt as the weight of the words inside, and does not paint them. ai-task escapes each one
  that no backslash precedes, on every model, so that they are painted; `escape_brackets = false` is for a model whose server
  reads none.
- The rewrite waits [its turn](#the-queue) like any request, then the image waits its own, within one `gateway.timeout`.

### The Model A Task Runs On

The model is the one `--model` names, else the one `models.<task>` names, whatever capabilities it
declares. With neither, it is the one model that declares the task's capability in `/v1/models`:

| Task | Capability |
|---|---|
| `image` | `image_generation` |
| `edit` | `image_to_image` |
| `text` | `function_calling`, and `vision` when a request holds an image |
| `session` | `function_calling` |
| `embedding` | `embeddings` |

[`ai-task models`](#models) lists what each model declares. When none declares what the task needs, or several do, the run is refused with the models to choose from and the setting
to add. A model named and not served is refused with those the gateway serves.

## The Queue

Every request ai-task makes of a model waits its turn, whichever command and whichever program asked for it: an image, a
text, each request of a [file of requests](#many-requests-in-one-run), a file of vectors, each request of a
[session](#run). A turn ends with its answer, and is never cut. Two requests go together only when their models can:
those that embed stay loaded beside the others, so that vectors wait for other vectors on their model alone.

`--priority` gives the level at which a command waits:

| Level | For | Without `--priority` |
|---|---|---|
| `interactive` | Someone waits at the screen | `text embed --as query` |
| `normal` | A program or an agent waits | Every other command |
| `background` | No one waits: the command waits as long as it takes | `text generate --requests` |

A task started inside a session takes that session's level when it is given none. Give `background` to a command left
running, never to one an agent's shell ends after ten minutes.

The next turn goes:

1. to the highest level, a background request that has waited ten minutes counting as normal;
2. at one level, to the model in place, until it has been there for ten times what its leaving costs: 15 s, its load, and
   the time the session on it takes to read its conversation again, at 15,000 tokens a second. That is 150 s without a
   session, and 300 s at most;
3. then to the one that came first.

A session keeps its model between its requests, but lets by:

- a request of a higher level, at once;
- a task of its level on the session's model or on the one in place, or on another once that one has been there for the
  time above;
- a task started inside it, at once;
- a normal task that has waited three minutes for an interactive session, as if it were of its level.

Another session of its level or below waits for its end. So does a background task behind an interactive session; behind a
normal one, it goes as a normal task once it has waited ten minutes.

A request that waits past `gateway.timeout` fails, and says what went before it. [`ai-task queue`](#queue) tells what runs
and what waits.

**What the queue does not see**: a client that asks the gateway by itself, without ai-task, and a run that cannot write
ai-task's state directory, as in a sandbox. That run waits for the others when it can read the directory, but the others do
not wait for it.

## The Gateway

A task that finds the gateway stopped starts it and leaves it running
([security.md](security.md#the-gateways-start)). [`gateway stop`](#gateway-stop) alone stops it.

### The Gateway's Manager

ai-task runs the program `gateway.manager` names, without a shell and with nothing on its standard input:

| Command | When | What it must do |
|---|---|---|
| `status --json` | Once a run, again around a start and after a wait for [its turn](#the-queue) | Print the document below, with exit status 0 while the gateway runs, 3 while it does not |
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

ai-task asks llama-swap for `/v1/models`, `/running`, `/v1/images/generations`, `/v1/images/edits`,
`/v1/chat/completions`, `/v1/messages`, `/v1/responses`, `/v1/embeddings` and `/upstream/<model>/tokenize`, all with the
one key. Beside its capability, a model needs:

- **For an image or an edit**: a `cmd`, in `/running`, that names each of the model's files by the path sd-server gives
  in its answer.
- **For an edit**: a `status`, in `/v1/models`, which the gateway gives each model of its own machine and none of a peer's.
- **For a session**: the routes `/v1/messages`, `/v1/chat/completions` and `/v1/responses`, of which a client uses one.
- **For a text**: an answer that names the model and says why it ended, `finish_reason`. A `cmd`, in `/running`,
  gives the answer its [identity](#text-generate).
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
ai-task image generate --prompt <FILE> --out <PNG> [--model <MODEL>] [--size <WxH>] [--seed <SEED>] [--priority <LEVEL>] [--force]
ai-task image generate --recipe <FILE> --out <PNG> [--priority <LEVEL>] [--force]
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
| `--priority <LEVEL>` | [Its level in the queue](#the-queue), `normal` by default |
| `--force` | Replace the image and its recipe when either exists |

The steps, the guidance, the sampler and the negative prompt are the model's own, as the gateway runs it; a
replay alone sets the steps, to its recipe's.

The line gives the seed; an image counts no tokens:

```
images/cover.png model=flux-3-image-klein seed=1390849818 time=19.6s swap
```

When the configuration gives [a form](#the-form-of-a-prompt) to the model's prompt, the line adds the language model that wrote it,
`rewriter=qwen4-35b-a3b-basalt`, and the record holds the tokens it took.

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

`generation_info` holds the prompt as it was sent. When it was rewritten, `rewrite` holds the caller's own and the language model:
`{"prompt": "A shop sign that reads OPEN (24 h)", "model": "qwen4-35b-a3b-basalt"}`. An image made again is not rewritten again.

With the same build and the same files, FLUX.3 Image Klein gives the same PNG byte for byte. A recipe whose
model the gateway no longer serves is refused: another model would make another image.

## `image edit`

```
ai-task image edit --image <IMAGE> --instruction <FILE> --out <PNG> [--model <MODEL>] [--size <WxH>] [--seed <SEED>] [--priority <LEVEL>] [--force]
ai-task image edit --recipe <FILE> --image <IMAGE> --out <PNG> [--priority <LEVEL>] [--force]
```

Changes a photograph as an instruction says, or makes an edit of it again from its recipe, and writes its recipe
beside it, as `<PNG>.recipe.json`.

| Option | Holds |
|---|---|
| `--image <IMAGE>` | The photograph: a JPEG, a PNG or a WebP, at most 32 MiB and 64 million pixels |
| `--instruction <FILE>` | The file saying what to change, under the rules of a [prompt](#image-generate) |
| `--recipe <FILE>` | An edit's recipe, which gives the model, the instruction, the size, the seed and the steps; refused beside `--instruction`, `--model`, `--size` or `--seed` |
| `--out <PNG>` | The PNG to write; its recipe goes beside it |
| `--model <MODEL>` | [The model](#the-model-a-task-runs-on), on this machine: a model that a peer of the gateway serves is refused |
| `--size <WxH>` | The width and the height in pixels, each a multiple of 32 up to 4096; by default the size the photograph is sent at |
| `--seed <SEED>` | The seed, from 0 to 4294967295; by default one drawn at random below 2³¹ |
| `--priority <LEVEL>` | [Its level in the queue](#the-queue), `normal` by default |
| `--force` | Replace the edit and its recipe when either exists |

An instruction names only what the photograph shows: an object it names and the photograph lacks is painted in.

The photograph is sent upright, by the orientation its EXIF gives, in sRGB, its colour profile converted, and as a
PNG. It keeps its size, brought down to the area of 1920×1088 when it is larger, each side rounded to the nearest
multiple of 32: 4592×8160 goes as 1088×1920. Its transparency is kept. `--size` changes the edit's size alone, and another
ratio than the photograph's is filled by the model, not stretched.

A photograph is refused before any request when it cannot be read, a JPEG cut before its end among them, when its
colour profile cannot be converted, or when a side comes out at 0 or past 4096 pixels. What passes unseen, to check on the
edit:

- a JPEG damaged before its end, sent with the damaged part grey;
- colours that no profile tells, such as Adobe RGB named by the EXIF alone, sent as if they were sRGB;
- a PNG whose EXIF comes after its pixels, sent as it lies.

An edit is kept only when the answer says it read one image and made the size asked, beside what is checked of an image:
sd-server drops a file it cannot read and makes an image from the instruction alone.

The recipe is [an image's](#the-recipe), its `route` `/v1/images/edits`, with the photograph's name and the CRC-32 of its
file:

```json
"photograph": { "name": "bench.jpg", "crc32": "2a68496a" }
```

An edit is made again from the same file alone, under any name: one whose bytes changed is refused.

## `text generate`

```
ai-task text generate --instruction <FILE> --text <FILE> [--image <IMAGE>] --out <JSON> [<options>]
ai-task text generate --instruction <FILE> --requests <JSONL> [<options>]

options: [--schema <JSON>] [--model <MODEL>] [--no-reasoning] [--max-tokens <N>]
         [--priority <LEVEL>] [--force]
```

Has a language model answer an instruction on a text, and on an image when there is one, and writes its answer
to a file.

| Option | Holds |
|---|---|
| `--instruction <FILE>` | What to do with the text, in UTF-8, at most 64 KiB |
| `--text <FILE>` | The text, in UTF-8, at most 1 MiB |
| `--image <IMAGE>` | A JPEG or a PNG, known by its first bytes, at most 8 MiB |
| `--out <JSON>` | The answer to write |
| `--requests <JSONL>` | [Many requests](#many-requests-in-one-run), in place of `--text`, `--image` and `--out` |
| `--schema <JSON>` | A JSON Schema the answer is held to, its root an object, at most 64 KiB |
| `--model <MODEL>` | [The model](#the-model-a-task-runs-on) |
| `--no-reasoning` | Have the model answer at once, without reasoning first |
| `--max-tokens <N>` | The most tokens an answer may take, its reasoning included; 32,000 by default |
| `--priority <LEVEL>` | [Its level in the queue](#the-queue), `normal` by default, `background` with `--requests` |
| `--force` | Replace an answer when its file exists |

The model reads one message: the image, then the text, an empty line and the instruction, as their files hold
them but for the line breaks at their end. An empty text or instruction is refused.

```json
{
  "model": "qwen4-35b-a3b-basalt",
  "identity": "basalt/v0.11.0 Qwen4-35B-A3B-NVFP4.basalt",
  "answer": "Coffee and Wet Earth"
}
```

`answer` is the model's own text, without its reasoning: under a schema, a JSON document in a string. `identity`
is the server's build and the model's file, taken from the model's `cmd` in `/running`: the two folders above the
server's program, a `bin` left out, and the name of the file its `--model` gives. It is `null` when `cmd` lacks one
of the two, or when another client took the model's place meanwhile.

An answer is written only when it is whole and comes from the model asked. One that is empty, or cut by
`--max-tokens` or by the end of the model's window, is a failure. A text past the window is refused by the model,
with both sizes, and none is cut.

The line gives the tokens read and written:

```
answer.json model=qwen4-35b-a3b-basalt tokens=1084+508 time=1.5s
```

### The Schema

The model's server holds the answer to the schema as it writes it, its fields in the schema's order. ai-task
checks that the file is a JSON object and sends it as it is. A schema the server cannot read is refused with the
server's message.

A server may leave out a keyword it does not hold, and say nothing: Basalt v0.11.0 leaves out `uniqueItems`,
`not` and a lookahead in a `pattern`. Check the answer against the schema where one of them matters.

### Many Requests In One Run

`--requests` names a file of one JSON object a line, each a request with the paths of its text, of its image when
it has one, and of its answer:

```json
{"text": "reports/march.md", "image": "charts/march.png", "out": "answers/march.json"}
{"text": "reports/april.md", "out": "answers/april.json"}
```

The instruction, the schema and the options are the same for all, and so is the model. The file holds at most
1 MiB. It is refused before any request, by the line's number, for a line that is no such object, another field
or an `out` given twice, and when an `out` is a file the run reads, whatever the name that leads to it.

The requests go one at a time, in the file's order, each at [its own turn](#the-queue), and each answer is written as it
comes. One that fails is told
on stderr by its line, and the next one goes:

```
error: line 2: the input reports/april.md does not exist
```

After three failures in a row for one cause that the requests left would meet too, such as a gateway that stopped or
a model that does not load, the run ends and says how many were not sent. As long as no request is answered, a
request the model refuses and an answer cut by its limit count too, since the schema or the options, which all share,
may be at fault. To go on after a run that ended or was stopped, run it again on the
requests that have no answer yet: without `--force`, one whose file exists fails.

The line gives the requests answered and failed, and the tokens of those answered:

```
requests.jsonl model=qwen4-35b-a3b-basalt answered=2 failed=1 tokens=5195+951 time=3.0s
```

The exit status is 1 as soon as one request failed. When none was answered, there is no line.

## `text embed`

```
ai-task text embed --texts <JSONL> --as <document|query> --out <JSON> [--model <MODEL>] [--priority <LEVEL>] [--force]
```

Turns each text of a file into a vector. A search embeds its documents once, then each request as a query,
and compares the vectors.

| Option | Holds |
|---|---|
| `--texts <JSONL>` | The texts, one JSON object a line, `{"id": "…", "text": "…"}`, at most 256 KiB and 1,024 texts |
| `--as <document\|query>` | What the texts are to the search: `document` for what it looks through, `query` for what it looks for |
| `--out <JSON>` | The file of vectors to write |
| `--model <MODEL>` | [The model](#the-model-a-task-runs-on) |
| `--priority <LEVEL>` | [Its level in the queue](#the-queue), `interactive` for a query and `normal` for documents by default |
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

## `run`

```
ai-task run [--model <MODEL>] [--label <TEXT>] [--priority <LEVEL>] -- <COMMAND> [<ARGUMENT>…]
```

Leads an agent's client on a local model for a whole session: ai-task starts the command, gives it an address and a
token of its own in place of the gateway's key, and keeps its model for it between its requests.

```bash
ai-task run --label thermostat -- claude -p "Draw the circuit that brief.md describes"
```

| Option | Holds |
|---|---|
| `--model <MODEL>` | [The model](#the-model-a-task-runs-on) |
| `--label <TEXT>` | What the session is for, told to whoever waits for its end and in its account |
| `--priority <LEVEL>` | [Its level in the queue](#the-queue), `normal` by default |

The command runs in the working directory, on ai-task's own input, output and terminal, without a shell. It needs
`setpriv`, of util-linux.

### What The Client Finds

| Variable | Holds |
|---|---|
| `AI_TASK_URL` | The address its requests go to, without a path |
| `AI_TASK_TOKEN` | The token they give, as `Authorization: Bearer` |
| `AI_TASK_MODEL` | The model's name |
| `AI_TASK_WINDOW` | The model's window in tokens, absent when the gateway declares none |
| `AI_TASK_SESSION` | The session's number, by which ai-task knows a command started inside it |

- **Claude Code** needs nothing more: it also finds its own variables, `ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`,
  those that name its models, all the session's, and `CLAUDE_CODE_MAX_CONTEXT_TOKENS`.
  Those that would lead it past the session are taken away: `ANTHROPIC_API_KEY`, `ANTHROPIC_SMALL_FAST_MODEL`,
  `CLAUDE_CODE_SUBAGENT_MODEL`, `CLAUDE_CODE_USE_BEDROCK`, `CLAUDE_CODE_USE_FOUNDRY` and `CLAUDE_CODE_USE_VERTEX`.
- **OpenCode** reads them from its configuration, and runs with `--standalone`:

  ```json
  {"provider": {"ai-task": {
    "npm": "@ai-sdk/openai-compatible",
    "options": {"baseURL": "{env:AI_TASK_URL}/v1", "apiKey": "{env:AI_TASK_TOKEN}"},
    "models": {"<MODEL>": {"limit": {"context": 524288, "output": 32000}}}
  }}}
  ```

- **Codex** takes them on its command line, from a shell that ends on `exec`:

  ```bash
  ai-task run -- sh -c 'exec codex exec -m "$AI_TASK_MODEL" -c model_provider=ai-task \
    -c "model_context_window=$AI_TASK_WINDOW" \
    -c "model_providers.ai-task={name=\"ai-task\",env_key=\"AI_TASK_TOKEN\",wire_api=\"responses\",base_url=\"$AI_TASK_URL/v1\"}" \
    "Draw the circuit that brief.md describes"' < /dev/null
  ```

  Without a terminal, Codex waits for its input to end before it begins, hence the last redirection.

This version works with Claude Code 2.1.358, OpenCode 2.6.4 and Codex 0.179.0 without their interactive interfaces.
A request goes through on `POST /v1/messages`, `/v1/chat/completions` or `/v1/responses`, for the session's model;
ai-task refuses any other ([security.md](security.md#a-sessions-access)).

### The Place Of A Session

A session waits its turn to begin, then keeps its place in [the queue](#the-queue) until it ends:

- One session runs at a time, unless a higher one comes during a lower one. Inside another session, it is refused.
- What the queue lets by goes between two of its requests, never during one. The client is answered later, and sees no
  error: a request that has waited three minutes goes before all others, and one that has waited four is refused by a 503,
  which Claude Code, OpenCode and Codex ask again. The requests of a session go one at a time.
- Another model's turn costs the session the load of its own and the reading of its whole conversation: 22 s for 113,000
  tokens on `qwen4-35b-a3b-basalt`, behind Basalt v0.11.0 on a laptop RTX 5090 with 24 GB. A turn on the session's model
  costs it nothing more, but two in a row have its conversation read again: Basalt v0.11.0 keeps two conversations.
- [`gateway stop`](#gateway-stop) is refused, and names the session.
- Where the state directory cannot be written, a session is refused: the others would not see it.

### Its End And Its Account

ai-task exits with the command's status, or 128 and the number of the signal that ended it; 127 is a command not found,
126 one that cannot be run. An interruption from the terminal goes to the command, whose end ai-task waits for. A
`SIGTERM` or a `SIGHUP` sent to ai-task ends the session: the command is told to end, and killed if it is still there 5 s
later. Started under `nohup`, ai-task and its command outlive the terminal.

One line on stderr then gives the session's account:

```
session model=qwen4-35b-a3b-basalt label="first real session" requests=6 tokens=64558+1072 cached=79% loads=1 waited=0.0s time=24.1s
```

| Figure | Holds |
|---|---|
| `requests` | The requests handed to the model |
| `tokens` | The tokens read, those of the cache included, and written |
| `cached` | The share of the tokens read that came from the cache |
| `uncounted` | The requests whose answer gave no count, one cut short by the session's end among them, when there are any |
| `loads` | The times the model had to be loaded |
| `waited` | The time before the session had its place; `time` starts there |
| `held` | The time the requests of others kept its own waiting, when they did |

A gateway that stops during a session is not started again: the client is told so, and its next request goes on once the
gateway runs.

## `models`

```
ai-task models [--json]
```

Lists the models the gateway serves, as it declares them, one a line: the name `--model` takes, the window in
tokens, the status and the capabilities. `unknown` or `none` stands for what the gateway does not declare.

```
flux-3-image-klein window=unknown status=unloaded capabilities=image_generation,image_to_image,vision
qwen4-35b-a3b-basalt window=524288 status=loaded capabilities=function_calling,vision
```

A model that declares `function_calling` writes text and calls tools; one that declares `vision` reads images. With
`--json`, it prints one array, `null` standing for what is not declared:

```json
[{"model": "qwen4-35b-a3b-basalt", "window": 524288, "status": "loaded", "capabilities": ["function_calling", "vision"]}]
```

It starts the gateway when it is stopped, as a task does, and loads no model. It is no task's run: the record gets no
line.

## `queue`

```
ai-task queue [--json]
```

Tells what runs on the local models and what waits, one a line, in the order it would go:

```
running image priority=interactive model=flux-3-image-klein label=/library/images/cover.png time=12.3s pid=4242
held session priority=background model=qwen4-35b-a3b-basalt label=thermostat time=640.0s pid=4100
waiting text priority=background model=qwen4-35b-a3b-basalt label=/library/answers/12.json time=31.0s pid=4180
```

| Word | Holds |
|---|---|
| The first | `running`; `resting`, a session between two of its requests; `held`, a session whose request waits; `waiting` |
| `label` | A session's `--label`, or the file a task writes |
| `time` | Since the turn or the session began, or since the request came for one that waits |
| `pid` | The process of the ai-task that asks, whose end takes it out of the queue |

An empty queue prints `nothing runs, nothing waits`. With `--json`, it prints one array, `[]` when it is empty:

```json
[{"state": "running", "task": "image", "priority": "interactive", "model": "flux-3-image-klein", "label": "/library/images/cover.png", "seconds": 12.3, "pid": 4242}]
```

It asks nothing of the gateway. It is no task's run: the record gets no line.

## `gateway stop`

```
ai-task gateway stop
```

Stops the gateway and frees what its models hold; the next task starts it again. It prints
`gateway stopped`, or `gateway already stopped`, which is no error. While [the queue](#the-queue) holds a request or a
session, it is refused at once and names one. While a model loads or answers a
request, whoever sent it, the gateway is left running and the run fails with the models at work, after 6 s
in which a request about to end may do so ([security.md](security.md#the-gateways-stop)). It is no task's
run: the record gets no line.
