---
status: accepted
date: 2026-12-10
---

# ADR 0132: A deploy does not compare its directory with the serving release's

## Context and problem statement

ADR 0123 keeps names node-wide (principle 7): one application name is
one application, whichever checkout deploys it. Its principle 9,
"nothing happens silently", ended with a clause for the case of two
checkouts of one project: a deploy from another directory than the
serving release's says so. `muructl deploy` warned whenever the two
directories differed, with no other condition (issue 1223).

A directory per release (`releases/v1`, `releases/v2`, or a timestamp)
is a common layout, and the one that keeps a retained release's code
unchanged for a rollback when no snapshot is taken. Every deploy in
that layout warned. The daemon cannot tell the layout from two
checkouts by paths alone, and may be on another machine, so it cannot
look at the directories. Section 10.13; issue 1279.

## Decision drivers

- A warning that fires on correct use teaches people to ignore Muru's
  warnings.

- A deploy over the wrong application is already visible and already
  undone.

- No flag or key that exists only to silence a message.

## Considered options

- A flag on `muructl deploy` that says the new directory is intended.

- A key in muru.deploy.toml that says the application is deployed from
  a new directory each time.

- No warning when the two directories are siblings.

- A note in place of the warning.

- Remove the comparison.

## Decision outcome

Chosen option: "remove the comparison", because the other four keep a
message that is wrong for one of the two layouts or add a setting
whose only use is to turn it off.

- **`muructl deploy` does not compare directories.** The daemon no
  longer reads where a deploy's source was read or packed from to
  compare it with the serving release's, and says nothing when they
  differ, in the deploy and in `--dry-run` alike. `DeployRequest` loses
  `packed_from`, which only the comparison read.

- **What says which application a deploy replaces.** The deploy names
  the application and the release (`release shop@r2 is ready and
  serving`) and the deployment it is in. Each release keeps where it
  came from: the `commit`, `ref` and `dirty` keys of its metadata
  (section 9.14), its source directory, and for a snapshot the
  directory it was packed from, which the stored source's record still
  holds.

- **A wrong deploy is undone** with `muructl rollback`.

- **Principle 9 of ADR 0123 loses its last clause.** The rest stands:
  an undefined name is reported at start, a replacement by a higher
  layer is reported, and `--dry-run`, `release show` and
  `--print-config` name the layer each setting came from. Principle 7
  stands as it is, and the documentation still says that a second copy
  beside the first needs a name of its own.

- **The rest of issue 1223 stands:** a deploy with no `deployment` key
  puts its application in a deployment of the application's name.

### Consequences

- Good: a directory per release deploys with no warning, and the
  warnings a deploy does give (a client class nothing defines) are
  ones to act on.

- Good: one field fewer in the protocol, and no setting to teach.

- Bad: a developer who deploys a second checkout under the first's
  name is told only by the deploy's own lines, which name the
  application and the release number.

## More information

Sections 10.4 and 10.13 and appendix A. Issues 1279 (this record) and
1223. Amends principle 9 of
[ADR 0123](0123-the-configuration-model.md).
