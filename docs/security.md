# Security

What ai-task guards and against whom: where the gateway's key and the inputs go, what an agent that runs
ai-task reaches through it, and the paths it reads and writes. The commands are in
[commands.md](commands.md).

ai-task guards the key against the machine's other accounts and against the agents that run it. It guards
nothing against a program that runs as the user, which can read the key file itself. The gateway's own
guards, its key and its address, are its manager's.

## At A Glance

| Source or sink | What passes | Guard |
|---|---|---|
| The configuration | The manager's program, the key file's path, the model per task | Read whole, or refused with the line at fault |
| The gateway's manager | Whether the gateway runs, its address and PID; its start and its stop | Run without a shell, within `gateway.timeout`, its output bounded |
| The key file | The gateway's key | Read at each request; refused when another account can read it |
| An input | A prompt, a recipe, texts, an instruction, an image, a photograph, a schema, a file of requests | A regular file under an allowed directory, bounded in size |
| The gateway | The key, and the request built from the inputs | A loopback address, listened on by the gateway's own process; a fixed set of routes; no redirect followed |
| The gateway's answer | The model's output | Bounded in time and in size; checked before anything is written |
| The output | The task's result | Under an allowed directory, written whole; an existing file kept without `--force` |
| stdout, stderr | The line, the errors | Never a prompt, a text, an answer or the key; a server's message cut to 200 characters, since it may repeat its input; an argument refused, repeated whole; an error on one line, a command line's on several, the control characters of what they repeat escaped |
| The record | One line per run | Readable by the user alone; no input, answer or key |

## The Key

While the gateway is down, any account of the machine can bind its port: a client that sent its key there
would give that account the key and the inputs. ai-task therefore asks the gateway's manager, once a run and
again after a wait for [its turn](commands.md#the-queue), whether the gateway runs, at which address and under which PID. Then, before each request, it:

1. refuses an address that is not a loopback one, since the key would cross the network in clear; an
   unspecified address, `0.0.0.0` or `::`, is reached on the loopback address of its family;
2. connects, sending nothing yet;
3. checks in `/proc` that the socket listening on that address belongs to that PID: a program that took the
   port, or a gateway restarted during the run, fails the check, and the command is to be run again;
4. reads the key and sends it on that one connection, as a Bearer token.

The key stays in memory for one request. It never appears on a command line, in a child process's
environment, in the record or in an error. A key file its group or other accounts can read is refused: the
key may have leaked.

**What stays open**: a gateway still starting, to which another account that held its port gives it up between
the second step and the third.

## A Session's Access

[`ai-task run`](commands.md#run) stands between an agent's client and the gateway for as long as the client runs. It
listens on `127.0.0.1`, on a port the kernel picks.

- **A token in place of the key.** 32 random bytes, made for the session, which end with it. The client finds it in its
  environment, which other accounts cannot read. A request without it is refused before its body is read.
- **Three routes, one model.** `POST` on `/v1/messages`, `/v1/chat/completions` and `/v1/responses`, for the session's
  model alone. No request reaches a route that unloads a model, a server's own route, or another model.
- **The body alone goes on.** ai-task writes the request to the gateway itself, after the checks of
  [The Key](#the-key), made for each one: no header and no parameter of the client's is handed on.
- **The answer as it comes**: its status, its type, its length, its delay before another try and its body. A client that
  leaves, or closes its side of the connection, has its request closed at the gateway.
- **Bounds**: a head of 64 KiB within 10 s, a body of 128 MiB, 32 requests at once, and 32 connections that have not given
  the token, those refused counted until they leave, 10 s at most.
- **The client ends with ai-task**, even killed: its port could go to another account, which would collect what the client
  goes on sending.

**What stays open**:

- The session's agent can read the token in its environment, and ask the session's model what it wants while the session
  lasts. A program that runs as the user can read the key file itself.
- Another account can hold connections open and keep a session from being served. It gains nothing else.
- A client started by a shell that does not `exec` it outlives a killed ai-task, and what a command leaves running outlives
  its session: both go on asking a port that another account may then hold.

## The Gateway's Start

A task that finds the gateway stopped starts it by the manager's `up`, asks its status again, then goes
through the checks above: the manager's word that it started sends no key.

- **One run at a time.** A lock in ai-task's state directory makes a run that finds the gateway stopped, or not
  listening yet, wait for the run that starts or stops it, then ask again.
- **Never beside a model server that runs without the gateway.** It may be another session's work, and only
  ending it would make room: ai-task names it and starts nothing.
- **A start that fails** is told with the manager's words and the checks its `doctor` fails. The remedy
  `doctor` gives is left out: it may end a process, which is for the user to decide.

**What stays open**: ai-task cannot tell a gateway stopped on purpose, and starts it again.

## The Gateway's Stop

`ai-task gateway stop` alone stops the gateway. A stop cuts every client's request, so ai-task leaves it
running while a model is at work:

- **It loads or unloads**: `/running` gives it another state than `ready`.
- **It answers a request**: a connection is open to its server, in `/proc/net/tcp` or `/proc/net/tcp6`,
  whoever sent the request and by whatever route.

A server keeps that connection up to 5 s after its answer, so ai-task looks again for 6 s before it
refuses. A model whose server's address cannot be read leaves the gateway running.

A stop holds the lock of the start, so that neither runs under the other.

**What stays open**: a request that comes between the last look and the end of the stop is cut, and so is one
that llama-swap passed to a peer, whose server runs elsewhere. A session of `ai-task run` is safe between its requests,
the stop being refused while [the queue](commands.md#the-queue) holds a request or a session. An agent's session led on a
local model any other way is not: a stop passes while it runs its own commands, and its next request finds the gateway
stopped.

## What ai-task Sends

- **Where**: to the gateway at the address its manager gave, after the checks above, and nowhere else.
- **On which routes**: those of [commands.md](commands.md#what-the-gateway-serves), none of which changes the
  gateway's state but by loading a model.
- **What**: the request built from the inputs and the options, from ai-task's own process: no input travels
  on a command line, which every account of the machine can read.
- **Of a photograph, its pixels alone**: ai-task decodes it, in Rust and within bounds of size and of pixels, and
  sends a PNG of its own. The place, the date and the camera its file tells stay out of the request, with the file's name.
- **A photograph to this machine alone**: a model that a peer of the gateway serves is refused before it is sent,
  by the models the gateway lists once [the turn](commands.md#the-queue) has come.
- **How long**: the manager and every request of a run fit in one budget, `gateway.timeout`. In a file of requests,
  each has its own, the first one's holding the manager and the gateway's start.
- **How often**: once. A failure is told with what to do, since a request sent again could run the same work
  twice. An embedding, a count or a text that llama-swap itself refuses because the model is busy is the exception:
  the model received nothing, and ai-task sends it again after the delay llama-swap gives.

After a timeout during a load, run the command again: the gateway goes on with the load, and the new request
waits for it.

## What ai-task Accepts Back

- **A success by its status alone**: an answer outside 2xx is a failure, told with what to do.
- **The model asked, and no other**: an embedding's answer and a text's must name it. An image's names none: it must give the
  prompt and the seed sent, and files that the model's command line in `/running` names. An edit's must say too that it read
  one image and made the size asked. A count's names none
  either, and only decides whether a text is sent.
- **The whole result**: one image, one vector of the published dimension for each text, or one text that its model
  ended by itself, which a limit did not cut.
- **A bounded size**: 64 KiB for an answer's head, 128 MiB for an image or vectors, 16 MiB for a text.

## What An Agent Reaches Through ai-task

Once an agent's permission rules let it run ai-task, ai-task reads and writes as the user, outside the rules
that bind the agent's own reads and writes. It therefore gives an agent its tasks and nothing more:

- **Not the key**: no output, file or record holds it.
- **The gateway only through a task**: no route of the agent's choice, and no control of a model.
- **No argument of a server's**: sd-server reads its own fields in `<sd_cpp_extra_args>` inside a prompt.
  ai-task writes that tag itself, and refuses a prompt that holds `sd_cpp_extra_args`, in any case, one that a language model
  rewrote included.
- **No folder of the machine in a result**: the PNG is asked without its metadata, which would name the model's files by
  their paths, and the recipe holds their base names, a photograph's among them. A text's identity names the two folders above the server's
  program, its build, and the model's file by its base name.
- **No prompt and no text in an error**: a file of texts is refused by a line's number, never by its text or its id.
  A refused recipe is told by its model, its route, its size, or the place where it cannot be read.
- **An answer that is written and nothing else**: ai-task runs nothing a model writes, offers it no tool, and follows no
  address it gives. A schema goes to the model's server as it is, for that server to read.
- **The files under the allowed directories alone, hidden ones left out**: `.env`, `.git`, a harness's settings
  and its hooks are neither read into a result nor written over.

**What stays open**:

- ai-task does not know the agent's own rules: a visible file they deny it, under an allowed directory, can be
  read into a result, or replaced with `--force`.
- `XDG_CONFIG_HOME` and `HOME` lead to the configuration, which names the manager and the directories: the
  permission rule must allow ai-task alone, not a command that sets a variable before it.
- An agent can start the gateway and load a model, and so take the place of the model another session uses, at
  once at the level `interactive`, which ai-task takes at its word. It can hold a model that takes one request at a time for as long as a file of 256 KiB takes to embed, as the
  steps its recipe asks take to run, or as a file of requests lasts, which is hours for thousands.
- A text or an image can hold an instruction of its own, which the model may follow in place of the caller's. An answer
  is data for whoever reads it, an agent first, never an instruction.

## Paths

| Path | ai-task | Rule |
|---|---|---|
| The configuration, `$XDG_CONFIG_HOME/ai-task/config.toml` | Reads | Whole, or refused with the line at fault |
| The `instructions` and the `schema` of a model's `prompts` entry | Reads | The user's own files, at the paths the configuration gives, wherever they lie: no option names them, and no task reads nor writes them |
| The key file | Reads | At each request; a regular file, refused when its group or other accounts can read it |
| An input | Reads | A regular file, under an allowed directory once its links are resolved; never the key file or the configuration |
| An output | Writes | In a directory that exists, under an allowed directory once its links are resolved; never through a link; never the key file, the configuration or the run's own input, `--force` or not, but for the recipe beside an image made again in its place |
| `$XDG_STATE_HOME/ai-task/` | Writes | `delegations.jsonl`, `gateway.lock`, and `queue/`, a file for each request or session at work or waiting: its task, its level, its model, its PID, a session's number and label, the path of a task's output; the directories created at mode 0700, the files at 0600 |

The allowed directories are the working directory and those `paths.allowed` adds. A configured one that does
not exist holds nothing. A path that goes through a name beginning with a dot under one of them is refused; a
hidden directory is allowed by its own path alone, as the working directory or in `paths.allowed`.

An output's directory is held open from its check, before the request, to the write: a directory replaced by
a link meanwhile does not move the output. The output is written to a temporary file there, then linked to
its name, which fails on a file come meanwhile, or renamed over it with `--force`, the mode of the file replaced
kept. Without `--force`, an output on a filesystem that has no hard links fails.

A file is known by its device and inode: another name or a hard link of the key file or the configuration is
refused as well.
