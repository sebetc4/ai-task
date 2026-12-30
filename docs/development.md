# Development

How ai-task is built, checked and tested, how its crate is laid out, and how a release is made. What it does
is in [commands.md](commands.md); what it must never do, in [security.md](security.md).

## Building And Checking

On Fedora 44, with util-linux, a linker such as `gcc` and [rustup](https://rustup.rs), which installs the toolchain
`rust-toolchain.toml` pins at the first `cargo` command. `Cargo.toml`'s `rust-version` names the same version
and moves with it.

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
python3 .github/scripts/test_check_release.py
```

The tests need no gateway, GPU or network: a stub script stands for the manager, a server on the loopback for
the gateway. [cargo-mutants](https://mutants.rs) finds what no test holds: `cargo mutants --in-diff <file>` on
a change's diff.

The parsers are tested on answers captured from the real servers, never written from memory:
[tests/fixtures](../tests/fixtures/README.md) lists each with its origin, and says how to run the suite on
captures of another manager.

## Layers

```
presentation ───┐
                ├──► application ──► domain
infrastructure ─┘

main.rs ──► every layer
```

| Layer | Holds | May depend on |
|---|---|---|
| `src/domain/` | The tasks, their inputs and the rules on them; no I/O | nothing in the crate |
| `src/application/` | The use cases, and the ports they need for what lies outside the process | `domain` |
| `src/infrastructure/` | The adapters: the gateway's HTTP, its manager, the files | `application`, `domain` |
| `src/presentation/` | The command line, the one line, the errors, the exit status | `application`, `domain` |

`main.rs` alone builds the adapters and hands them to the use cases. Presentation never imports
infrastructure.

A port is a trait of `application`. It exists only where a use case needs a test double for something that
does I/O; otherwise a use case calls a plain function. A port is named after its role, an adapter after its
technology.

Each task has its own port on the gateway, `ImageGateway`, `EmbeddingGateway` and `TextGateway`, and one adapter
implements them, `infrastructure/gateway.rs`, so that every request goes through the same check, key and budget. The body
of a request and its answer belong to the module named after the server that reads and writes them, `sd_server`,
`llama_server` or `llama_swap`, or, for the one form that every server of texts shares, to `chat`.

The form an image model takes its prompt in is `domain/form.rs`: what the language model is asked, and the prompt in its answer. The
request goes through the use case of a text, and nothing in the code names an image model.

A photograph is read by `infrastructure/photograph.rs`, through the crates `image` and `moxcms`. `image` is built with its
JPEG, PNG and WebP decoders alone, each decoder being one more reader of files ai-task did not write, and `moxcms` is held at
the version `image` takes.

A session is led by `infrastructure/relay.rs`, which serves its client on threads of its own until the process ends.

The queue is a folder of files that each run reads and writes, with no process of its own. `domain/queue.rs` says who goes
next, from the demands, the model in place and the time; `infrastructure/queue.rs` keeps them: a file a demand, which the
kernel keeps locked until its run ends, and a file `lock`, taken by whoever reads or changes the queue. The use cases reach
it through the port `Turns`.

## Errors

An error is an `anyhow` one with its context, and says what to do. No `.unwrap()` outside the tests. An error
never quotes the key, a prompt or a text, but for what a server's own message repeats of it, cut to 200
characters.

## HTTP

ai-task speaks HTTP/1.0 over the standard library's sockets, one request per connection, on the connection the
gateway's check opened. A session's client speaks HTTP/1.1 to ai-task, one request per connection too, and its answer
ends as the gateway's does. An HTTP client that opens, pools or redirects connections by itself would reach past
that check. An answer's body runs to its `Content-Length` or to the connection's close; a chunked one is
refused.

## The Release

A release is an annotated tag `vX.Y.Z` on the commit where `Cargo.toml` holds `version = "X.Y.Z"` and
`CHANGELOG.md` heads its entry `## X.Y.Z — YYYY-MM-DD`. The entry reads `## X.Y.Z — unreleased` until then. The
tag's message is the release's notes.

The pushed tag runs `.github/workflows/release.yml`, in two jobs:

1. **Build**, in a Fedora 44 container, so that the binary is linked against the glibc it runs on: it refuses
   a tag that `.github/scripts/check_release.py` finds in disagreement with `Cargo.toml` or `CHANGELOG.md`,
   builds, runs the checks above, then keeps the binary and its `SHA256SUMS`. Its token only reads.
2. **Release**: it checks the sum again and publishes both files on the tag's release. Its token writes, and it
   runs no code of the repository.

`gh workflow run release.yml --ref <branch or tag>` builds and checks without publishing, and leaves the binary
as the run's artifact `ai-task` for 14 days.

### What It Pins

| What | Pinned by |
|---|---|
| The Fedora image | The digest of its linux/amd64 manifest |
| Each action | Its commit, the version in a comment |
| rustup-init | Its version and its SHA-256; the toolchain's install takes `--no-self-update`, or rustup would replace itself unchecked |
| The Rust toolchain | `rust-toolchain.toml` |
| The crates | `Cargo.lock`, with `--locked` |

The packages of the build, `gcc`, `git-core`, `python3` and `util-linux`, are Fedora 44's at the run: its `updates` repository
keeps the newest build alone, so that a pinned version would break at the next update.

### What It Trusts

- Whoever can push a tag: the guard checks what a tag names, not who pushed it nor whether its commit is on
  `main`. A pull request runs nothing.
- GitHub's runners, actions and tokens.
- Fedora's repositories, `static.rust-lang.org` and crates.io: a pin detects a change to what it pins, and does
  not make it safe.
