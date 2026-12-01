# Roadmap

This page says what Muru's version numbers mean, from the pre-releases of
today to 1.0.0, so that you know what to expect of a release before you
install it. The features being worked on are
[GitHub issues](https://github.com/muruhq/muru/issues), and the
[changelog](changelog.md) says what each release added and changed.

`muructl` and the `muru` runtime library it provides are released together
and always have the same version.

## The versions at a glance

| Version | What it is for | Incompatible changes |
| --- | --- | --- |
| 0.1.0 pre-releases (0.1.0a1, 0.1.0a2 and on) | Following Muru as it is built | In any pre-release |
| 0.1.0 | Learning Muru, and developing and testing applications with it | |
| Later 0.x minor releases (0.2.0, 0.3.0 and on) | The same as 0.1.0 | In any minor release |
| 0.x patch releases (0.2.1, 0.2.2 and on) | Fixes to a 0.x release | None |
| 1.0.0 and later | Production | Only in a new major version |

## Now: pre-releases of 0.1.0

Muru is released as pre-releases of 0.1.0, numbered 0.1.0a1, 0.1.0a2 and
on. Each one can change anything, from a configuration key to what a
command does, and the changelog lists what changed. While there is no
final release, `uv tool install muructl` and `pip install muructl` install
the newest pre-release.

## 0.1.0: ready to learn and develop with

0.1.0 is the first final release. It marks the point at which Muru is
ready for you to install on your own machine and learn: serve an
application you are developing with `muructl run`, see inside it with the
toolbar, the dashboard and `muructl`, run the daemon on your own machine
to deploy releases and move traffic between them, and run Muru in a
container. Use it to develop and test your applications.

0.1.0 is not a release for production. Later 0.x releases can change what
you set up with it, and Muru is not yet considered suitable for production.

Once 0.1.0 is out, installing `muructl` without naming a version installs
the newest final release. A pre-release of a later version is installed
only when asked for, with `--pre` or by naming its version.

## Later 0.x releases: still changing

After 0.1.0 come further 0.x releases. They have the same purpose as
0.1.0: learning Muru, and developing and testing applications with it.

- A minor release (0.2.0, 0.3.0 and on) can make incompatible changes, so
  moving from 0.1.x to 0.2.0 can mean changing what you have set up. It
  can rename or remove a configuration key or a command option, change
  the shape of `--json` output or of the admin API, or change what
  something does. The changelog lists each such change under Changed or
  Removed, and [upgrading](../howto/upgrading.md) says what to check
  before you upgrade.

- A patch release (0.2.1, 0.2.2 and on) fixes problems in its minor
  release. Incompatible changes are kept for minor releases, so you can
  take a patch release without changing anything you have set up.

- A pre-release of a later version, such as 0.3.0a1, can still be
  published, for testing a change with the maintainer before it is
  released. It is installed only when asked for, and otherwise there is no
  reason to use one.

Only the newest release receives fixes, security fixes included, as the
[security policy](security.md) says. There is no set number of 0.x
releases: there are as many as Muru needs before 1.0.0.

## 1.0.0: ready for production

1.0.0 is the first version of Muru that is considered suitable for
production. It comes after a review of Muru's readiness for production,
and has no set date.

From 1.0.0, versions follow [semantic versioning](https://semver.org/):

- A patch release, such as 1.0.1, fixes problems.

- A minor release, such as 1.1.0, adds features without breaking what
  works with an earlier 1.x release.

- Only a new major version, such as 2.0.0, makes incompatible changes.

## Following the work

The issues planned for each upcoming release are collected in its
[milestone](https://github.com/muruhq/muru/milestones), and a status
label on each open issue says where it stands.
[Contributing](contributing.md) says how issues are tracked, and how to
ask for a feature or report a bug.
