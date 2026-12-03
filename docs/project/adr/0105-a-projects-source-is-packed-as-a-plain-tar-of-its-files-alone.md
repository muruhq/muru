---
status: accepted
date: 2026-12-03
---

# ADR 0105: A project's source is packed as a plain tar whose bytes depend on its files alone

## Context and problem statement

The admin API is to take a release's source as an uploaded archive
(issue 865), for callers that are not on the daemon's machine. Nothing
said what such an archive holds, and nothing made one, so each caller
decided for itself which files of a project are its source: whether
`.venv` goes, whether files git ignores go, what happens to
`muru.local.toml`, to symbolic links and to file modes. Each would
differ from the others and from `muructl deploy`, which uses a
directory in place. What is a project's source, and what is the archive
of it? Section 8.8, issue 1147.

## Decision drivers

- The same tree must give the same bytes, on any machine, so that the
  archive's digest names the source and a repeated upload is recognised.

- Uncommitted work must be packable, and a project need not be a git
  checkout.

- The daemon's unpacker refuses absolute paths, `..`, links that lead
  out and device files. A packed archive must be one it accepts.

- A remote release builds its environment from `uv.lock`. What belongs
  to one machine or one developer is not source.

- A project needs a way to add to and take from the list.

## Considered options

For what is source:

- The files under the project, less what is never source and what the
  ignore files leave out, read by muructl itself, with a table in the
  project's settings to add and remove.

- `git archive`, or the files `git ls-files` lists.

- Everything under the directory.

For the format:

- A plain tar with every header field fixed that is not a file's name,
  content, kind or executable bit.

- A gzip-compressed tar.

- A zip file.

## Decision outcome

Chosen option for what is source: muructl's own walk. `.git`, virtual
environments, bytecode and `muru.local.toml` are never packed; what
`.gitignore` files and `.git/info/exclude` leave out is left out by
default; `[tool.muru.pack]` has `include` and `exclude` globs, which
`--include`, `--exclude` and `--include-ignored` add to. `git archive`
needs a commit, so uncommitted work could not be tried, and both it and
`git ls-files` need git and a checkout. Everything under the directory
would send an environment, caches and whatever a developer has lying
about.

Chosen option for the format: a plain, uncompressed tar, because it is
what the upload of issue 865 takes, and because its bytes can be fixed:
entries in the order of their paths, uid and gid 0, no names, one fixed
time, and modes 0644 and 0755 as git records them. The digest is the
SHA-256 of those bytes. A compressed archive's bytes depend on the
compressor and its version, so its digest would change with a release
of Muru that changed nothing in the source; compression belongs to the
transport. A zip file holds no symbolic links portably.

A symbolic link that leads out of the project is refused, by name,
where leaving it out would be a deploy that silently lacks files and
packing it would be an archive the daemon refuses.

### Consequences

- Good: every caller of the upload packs with one command, or lists
  with `muructl source list` what a deploy would send.

- Good: the digest identifies the source, across machines and versions
  of Muru.

- Good: a remote `muructl deploy` can use the same code, so local and
  remote deploys of one project agree.

- Bad: a file that git tracks although an ignore file matches it is
  left out, where git would keep it. `include` brings it back.

- Bad: an empty directory is not packed. An application that needs one
  makes it, or keeps a file in it.

- Bad: every unpacked file has the time 2000-01-01, so nothing can be
  told from a file's time on the daemon's machine.

- Bad: an archive is not compressed on disk.

## More information

Issue 1147. Issue 865 for the upload this is the client's half of, of
which nothing is built here, and issue 146 for the listener a remote
deploy needs. Section 8.8 of the specification. Section 9.14 for the
git metadata the report carries.
