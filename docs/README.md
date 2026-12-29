# ai-task Documentation

How ai-task is used, what it guards and how it is made. What it is, and how it is installed, is in the
repository's [README](../README.md); what changed between versions, in the
[changelog](../CHANGELOG.md).

## Documents

- [Command Reference](commands.md) — the commands, the configuration, what the gateway and its manager must
  give; read it to run or configure ai-task, and change it with a command.
- [Security](security.md) — where the key and the inputs go, what an agent reaches, the paths read and
  written; read it before letting an agent run ai-task, and before changing a request, a path or the key.
- [Development](development.md) — the checks, the layers, the tests and the release; read it before changing
  the code.

## Rules

- The documents say what is true at this version, by domain.
- A document changes in the commit of the change it describes.
- Links lead to the current state only: never to a code line, a file not yet written or a
  note.
- Every folder holding documents has a README listing each document and subfolder, one
  line each.
