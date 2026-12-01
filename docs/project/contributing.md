# Contributing

Muru takes contributions as requirements, not as code. Pull requests are
limited to collaborators; everyone else contributes by describing what they
need, and the maintainer implements accepted work with AI assistance,
crediting the person who raised it and asking them to test it.

1. Search the existing issues and discussions first.

2. Open a feature request describing the problem, the use case and the
   desired behaviour. A clearly stated requirement is more useful than a
   patch.

3. The maintainer discusses it in the issue and decides whether and how it
   fits the design, recording significant decisions as
   [architecture decision records](adr/index.md).

Bug reports follow the same path through the issue forms. Questions and
open-ended ideas go to GitHub Discussions. Security issues go through private
security advisories, as described in the [security policy](security.md).

## Building and testing

The repository's `CONTRIBUTING.md` and `AGENTS.md` files hold the
prerequisites, the `just doctor` and `just bootstrap` setup, the test
targets and their markers, and the coding conventions. In short:

```
just doctor       # check prerequisites
just bootstrap    # install toolchains and the development environment
just dev          # build the extension into the development virtualenv
just test         # Rust and Python unit tests
just lint         # formatting, lints, types and repository text checks
just docs         # build this documentation
```

## Design first

Read the relevant pages of the [design specification](design/index.md)
before working on a subsystem. When the implementation needs to differ from
the specification, add a decision record and update the specification in the
same change.

## How work is tracked

Every piece of planned work is a
[GitHub issue](https://github.com/muruhq/muru/issues) in the
repository: bugs, the steps of each larger goal, smaller features and
ideas.

- Each open issue carries one status label, which says where it stands:
  `status:triage` while it waits for the maintainer to decide where it
  goes, `status:next` once it is picked to be worked on next,
  `status:in-progress` while it is worked on, `status:backlog` for work
  accepted but not for now, and `status:icebox` for work kept with no
  commitment to do it. A closed issue carries none.

- Each step of a larger goal is a tracking issue whose sub-issues are
  the work of that step, so its progress shows on the issue. Other work
  that is done in pieces has a tracking issue too.

- Other labels say what kind of work an issue is: `bug`, `enhancement`,
  `documentation` and `ci`, `testing` for a problem in the tests rather
  than in Muru, `security` for a vulnerability or hardening, `workshops`
  for an issue a tutorial or workshop runs into, `decision` for an issue
  where a choice has to be made before work starts, `idea` for a
  speculative idea, whatever its status, and `tracking` for a parent
  issue whose sub-issues are the work.

- A [milestone](https://github.com/muruhq/muru/milestones) for each
  upcoming release collects the issues planned for it.

- The specification remains the intended design. An issue says what is
  to be built and names the section that describes it, and a change that
  departs from the specification updates it and adds a decision record.

The [roadmap](roadmap.md) says what each version number means.
