---
status: accepted
date: 2026-12-03
---

# ADR 0106: An external command's arguments are completed by its own shell completion

## Context and problem statement

`muructl completion SHELL` prints a script that completes muructl's
command line, generated from the clap definitions of its commands
(issue 388). External commands (ADR 0104) are not in those definitions:
`muructl hosting` is an executable `muructl-hosting` found when it is
run. How should a shell complete an external command's name, and what
follows it? Section 13.16.

## Decision drivers

- An external command's arguments are its own. muructl passes them on
  unparsed and knows nothing of them.

- External commands are installed and removed without muructl
  changing, and a shell may run for days.

- A tool should not have to do something for muructl alone to be
  completed.

- A built-in command always wins when run, and must when completed.

## Considered options

- Names asked of muructl as the key is pressed, and arguments handed to
  the completion the shell has for `muructl-NAME`.

- A protocol: muructl runs the external command, or a companion
  executable, with the words typed so far, and it prints candidates.

- Names only, with file names after them.

- Nothing for external commands.

## Decision outcome

Chosen option: the first. The script muructl prints for each shell
completes the names `muructl completion --external` lists as first
words, beside the built-in ones, and for a line whose first word is one
of them rewrites the line as `muructl-NAME`'s and calls the completion
the shell has registered for that executable; with none, the shell
completes file names.

A protocol was rejected for now because it is a contract every tool
would have to honour for muructl alone, in each shell's terms or in a
form muructl would have to translate, and it would be run on each press
of the tab key. A tool that already ships completion for its own
executable, as most generators of command line parsers make easy, gets
nothing from it. Should tools want candidates only a running command
can give, a protocol can be added beside the hand-off without changing
it.

### Consequences

- Good: a tool that ships completion for `muructl-NAME` has it as
  `muructl NAME` with nothing more to do.

- Good: an external command installed after the shell started is
  completed by name at once.

- Good: nothing of an external command runs while a line is completed
  unless its own completion runs it.

- Bad: each press of the tab key runs `muructl completion --external`,
  which reads the directories of `PATH`.

- Bad: a tool with no completion for its own executable gets file
  names only.

- Bad: the part of each script for external commands is written by
  hand for each shell, where the rest is generated.

## More information

Issue 388. ADR 0104 and section 13.14 for external commands. Section
13.16 of the specification.
