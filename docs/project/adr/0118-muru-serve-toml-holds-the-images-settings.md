---
status: accepted
date: 2026-12-05
---

# ADR 0118: muru.serve.toml holds the image's settings

## Context and problem statement

`muructl serve` takes its settings from the project's `[tool.muru]`, its
serve table, the serve file `--config` or `MURU_SERVE_CONFIG` names
(ADR 0108), `MURU_SERVE_*` variables and options. Three parties write
them: the application's author, whoever builds the image, and the
operator of one deployment. The first has the project's tables and the
last the serve file. The image's builder had only the serve table,
which is committed and so refuses an absolute path, as the run table
does, and the Dockerfile's `ENV` lines: a volume's mount point was `ENV
MURU_SERVE_DATA_DIR=/data`, one setting a line, outside any settings
file. An image could carry a serve file only by setting
`MURU_SERVE_CONFIG` itself, which takes the operator's layer. And
`serve` runs one application in its container, so the settings that
belong to the node's operator under a daemon, client classes and secret
stores (issues 1172 and 1185), are the image's here, with no committed
place for them. Where does the image say what it is? Sections 13.8 and
13.9; issue 1199.

## Decision drivers

- A committed file may say what the image is: its absolute paths.

- The operator's file lies over the image's settings, and does not
  replace them.

- One format for the settings `serve` reads from a file of their own.

- `pyproject.toml`, which every mode reads, holds no container paths.

## Considered options

- `muru.serve.toml` in the project directory, in the serve file's
  format, between the serve table and the operator's file.

- Widening `[tool.muru.serve]` to absolute paths, client classes and
  secrets.

- `muru.serve.toml` in place of `[tool.muru.serve]`.

- A serve file at a fixed path in the image, such as
  `/etc/muru/serve.toml`.

## Decision outcome

Chosen option: "`muru.serve.toml` in the project directory", because it
gives the image's builder a layer of their own in the format the
operator already has, and the committed table keeps its rule. Widening
the serve table would put container paths and secret sources in the
file every mode reads, in a different shape from the operator's file.
Replacing the serve table would lose the place for what is true of the
application in any image, which `[tool.muru.run]` is beside
muru.local.toml. A fixed path in the image is one an operator's mount
would cover, replacing the image's settings where it should lie over
them.

The file is read whenever it is there, with nothing naming it, by
`muructl serve` and by every command that takes serve's settings. It
holds every part the serve file holds and combines with the layer
beneath it in the same ways. The file `--config` names is read over it.
Where two files set `tracing`, `lazy_imports` or `import_report` the
upper one is used, and their instrumentation entries are both used, the
operator's first.

`muructl serve` never reads muru.local.toml. Since a `COPY .` can carry
one into an image, it warns at start when the project has one. It also
warns when it is not in a container. Neither is a refusal: the
container check misses some runtimes, and a CI job may start serve
outside an image.

### Consequences

- Good: an image's layout is in one settings file, and
  `--print-config` names it as the source of what it sets.

- Good: client classes and secret bindings for `serve` have a committed
  place when their keys are settled.

- Bad: one more layer, six in all with the defaults left out.

- Neutral: a start outside a container prints a warning, in tests too.

## More information

Related: [ADR 0108](0108-the-serve-file-is-the-operators-laid-over-the-projects-settings.md).
