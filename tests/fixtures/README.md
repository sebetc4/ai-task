# Test Fixtures

Answers captured from the real gateway, its servers, its manager and the kernel, so that each parser is
tested on what they really send. None is written from memory: when a new version changes an answer, capture
it again and update its row.

- A `.http` file is a whole answer, its status line, headers and body, as it came on the connection.
- A `.json` file is a body or an output alone, as it came.
- A `.request.json` file is the body that was sent.

Each request went as HTTP/1.0 with the key as a Bearer token, which no fixture keeps. What was replaced in a
capture, a folder of the machine by a name such as `<models>`, is said with it.

## The Gateway

From llama-swap v277:

| Fixture | Captured from |
|---|---|
| `gateway/models.json` | `GET /v1/models`, 200: thirteen models, all unloaded, each with its capabilities |
| `gateway/unknown-model.http` | `POST /v1/images/generations` for a model it does not serve: 404, `no router for requested model` |
| `gateway/chat-completion.http` | `POST /v1/chat/completions` in front of llama-server v1.0.0, `max_tokens` 1: 200, `model` naming the model asked |

From the same version in front of fake servers, so that each failure can be made to happen. The body of a
`fake-backend-` capture is the fake server's own:

| Fixture | Captured from |
|---|---|
| `gateway/unauthorized.http` | `GET /v1/models` without a key: 401, `invalid or missing API key`, as with a wrong key |
| `gateway/models.http` | `GET /v1/models`, 200: models that declare no capability |
| `gateway/start-failed.http` | A model whose server exits at its start: 500, `upstream command exited prematurely` |
| `gateway/load-timed-out.http` | A model whose server never becomes ready: 500, `health check timed out after 15s` |
| `gateway/backend-died.http` | A model whose server ends during the request: 502, an empty body |
| `gateway/fake-backend-400.http`, `gateway/fake-backend-500.http` | A server that answers 400, then 500: its status and its body |

## The Gateway's Manager

| Fixture | Captured from |
|---|---|
| `manager/status-running.json`, `.exit` | `status --json` while the gateway runs, and its exit status, 0 |
| `manager/status-stopped.json`, `.exit` | The same while it does not, exit status 3 |
| `manager/status-leftovers.json`, `.exit` | The same while a model server runs without the gateway, exit status 3 |
| `manager/doctor-leftovers.json` | `doctor --json` at that moment: two of its sections, the manager's name replaced by `<manager>` |

### Checking Another Manager

`tests/contract.rs` checks that ai-task understands a manager, on a folder of captures: these fixtures, or
those of the folder `AI_TASK_CONTRACT_DIR` names, laid out alike:

| Path in the folder | Holds |
|---|---|
| `manager/status-running.json`, `manager/status-running.exit` | What `status --json` prints while the gateway runs, and its exit status in decimal |
| `manager/status-stopped.json`, `manager/status-stopped.exit` | The same while it does not |
| `gateway/models.json` | The body of `GET /v1/models` |

```bash
AI_TASK_CONTRACT_DIR=<folder> cargo test --test contract
```

## The Kernel's Sockets

| Fixture | Captured from |
|---|---|
| `proc/net-tcp.txt` | `/proc/net/tcp`: a gateway listening on `127.0.0.1:8080`, beside other sockets, listening or connected |
| `proc/net-tcp6.txt` | `/proc/net/tcp6`: two sockets listening, on `::1` and on `::` |
| `proc/fd-links.txt` | The descriptors of a gateway's process in `/proc/<PID>/fd`, each with its link's target; two files replaced by `<log>` and `<cgroup>` |

## Image Generation

From sd-server `master-1307-0a45f1e` running FLUX.3 Image Klein behind llama-swap v286. The machine's folders
are replaced by `<bin>`, `<state>`, `<builds>` and `<models>`, the manager's program by `manager`, and
`Content-Length` is written again for the new body:

| Fixture | Captured from |
|---|---|
| `image/generations-flux.http` | `POST /v1/images/generations` at 256×256, seed 7: 200, `generation_info` being the program the image ran |
| `image/replay-flux.http` | The same with the steps set, as a replay sends it: the same PNG byte for byte |
| `image/generations-quoted.http` | The same route with a prompt that holds quotes, a backslash, letters outside ASCII and lines like the program's own |
| `image/generations-rewritten.http` | The same route with the prompt of `chat/rewrite.http`, its brackets escaped |
| `image/running-flux.http` | `GET /running`, 200: an embedding model and FLUX.3 Image Klein, both `ready` |

From sd-server `master-1098-b521db4` behind llama-swap v277:

| Fixture | Captured from |
|---|---|
| `image/running-none.http` | `GET /running`, 200: nothing runs |
| `image/models.http` | `GET /v1/models`, 200, without `Content-Length`: its body runs to the connection's close |
| `image/generations-empty-prompt.http` | `POST /v1/images/generations` with an empty prompt: 400, `prompt required` |

## Image Edits

From sd-server `master-1307-0a45f1e` behind llama-swap v286, on an image of a lantern at 128×96, seed 7. What was replaced
is as for an image:

| Fixture | Captured from |
|---|---|
| `image/edits-flux.http` | `POST /v1/images/edits` on FLUX.3 Image Klein, the image sent as a PNG: 200, `generation_info` reading one image |
| `image/edits-qwen.http` | The same on Qwen Image 2.1 Turbo |
| `image/edits-unread.http` | On FLUX.3 Image Klein, the image sent as a WebP, which sd-server cannot read: 200, an image made from the instruction alone |

## Text Generation

From Basalt v0.11.0 running Qwen4 35B behind llama-swap v286, the texts being samples and the image one drawn for the
test:

| Fixture | Captured from |
|---|---|
| `chat/reasoning.http` | `POST /v1/chat/completions` with a text and an instruction: 200, the reasoning apart in `reasoning_content` |
| `chat/image-and-schema.http` | The same with an image, a JSON Schema and `reasoning_effort` `none`: 200, a JSON document in `content` |
| `chat/rewrite.http` | The same with a system message, a JSON Schema, a temperature and `chat_template_kwargs`: 200, a prompt for an image in the one field of the schema |
| `chat/bound.http` | The same route, `max_tokens` 16: 200, `finish_reason` `length` |
| `chat/schema-refused.http` | A schema whose type does not exist: 400 |
| `chat/image-refused.http` | An image that is a text: 400 |
| `chat/past-window.http` | A prompt longer than the window: 400, with both sizes |
| `chat/models.http` | `GET /v1/models`, 200: twenty-five models, four of which write text, three of these reading images |
| `chat/running.http` | `GET /running`, 200: an embedding model and Qwen4 35B, both `ready`; the machine's folders replaced as for an image |

From Basalt v0.10.0 behind the same gateway:

| Fixture | Captured from |
|---|---|
| `chat/reasoning-left.json` | `POST /v1/chat/completions`, the body: 200, the end of the reasoning left in `content`, a first copy of the answer then `</think>`; the reasoning and the two copies shortened to a sample |

## Sessions

The last answer of a short session of each client, from Basalt v0.11.0 running Qwen4 35B behind llama-swap v286, a stream
of events; the head is written again for HTTP/1.0:

| Fixture | Captured from |
|---|---|
| `session/messages.http` | `POST /v1/messages`, Claude Code 2.1.358: the tokens of the cache counted beside the others |
| `session/chat-completions.http` | `POST /v1/chat/completions`, OpenCode 2.6.4: the count in the last event before `[DONE]` |
| `session/responses.http` | `POST /v1/responses`, Codex 0.179.0: the count in `response.completed`; the client's tools, which the server repeats, taken out |

## Text Embedding

From llama-server v1.2.0 on the CPU, behind llama-swap v286. The texts are samples:

| Fixture | Captured from |
|---|---|
| `embedding/models.http` | `GET /v1/models`, 200: twenty-four models, two of which embed, each with what an embedding needs |
| `embedding/embeddinggemma-2-two-documents.http` | `POST /v1/embeddings` with two texts in the `document` form: two vectors of 768 components |
| `embedding/qwen3-embedding-0.6b-query.http` | The same with one text in a `query` form that holds a line break: a vector of 1,024 components |
| `embedding/embeddinggemma-2-tokenize.http` | `POST /upstream/embeddinggemma-2/tokenize`: the 29 tokens `/v1/embeddings` counts for the same text |
| `embedding/embeddinggemma-2-tokenize-past-window.http` | The same with a text past the window of 8,192: 14,973 tokens |
| `embedding/embeddinggemma-2-busy-embedding.http` | `POST /v1/embeddings` while the model runs another request: 429, `concurrency_limit`, `Retry-After: 1` |
| `embedding/embeddinggemma-2-busy-tokenize.http` | The same for a count |
