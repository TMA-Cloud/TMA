# Release Notes

What changed in each version, for the people who use or run TMA Cloud. The
[wiki's changelog](https://tma-cloud.github.io/Wiki/docs/changelog/overview) reads these files
from `main`, so nothing has to be published. The format follows
[Common Changelog](https://common-changelog.org), except that notes are written with each change
instead of at the release.

- `X.Y.Z.md` holds the notes of one version. The one named like the version in `Cargo.toml` is the
  version being worked on.
- `index.json` lists the released versions, newest first. The wiki shows only these.

## With Every Change

Add a line to the file of the version in `Cargo.toml`, in the same commit. The commit hook and CI
refuse a change to the app without one. When users never notice the change (tests, a refactor, a
fix to something never released), write `Changelog: none` on a line of its own in the commit
message instead.

```markdown
# 4.0.0

> One sentence on what to do when upgrading.

## Changed

- **Breaking:** Rename `NODE_ENV` to `APP_ENV`

## Added

- Add an About page to Settings
```

- **Groups** come in this order: Changed, Added, Removed, Fixed. Leave out one with nothing in it.
- **One line per entry**, however long. Start with a verb, as in a commit subject: "Add", "Fix".
- Say what is different for the reader. Changes that belong together are one entry, so extend a
  line that is already there, and correct one a later commit makes wrong.
- Mark what needs action when upgrading as `**Breaking:**`: a renamed or removed setting, endpoint
  or field, or a removed feature. The line starting with `>` is optional and says what to do.
- Put names of settings, endpoints and commands in backticks.
- No filler such as "improved", "enhanced" or "better".

## After a Release

The next commit is "Bump workspace version". It does all of this at once, and
`cargo xtask house` fails when a part is missing:

1. Raise `version` in `Cargo.toml` to the next patch, and run `cargo check --workspace` for
   `Cargo.lock`.
2. Add the released version at the top of `index.json`, with its release day in UTC+6.
3. Create the next version's file, holding only its `# X.Y.Z` line.
4. Move lines written while the release was being built into that file: their change is not in it.
   `git diff vX.Y.Z -- changelog/X.Y.Z.md` shows them, with the released version.

A change that makes the release a minor or major one renames the file, changes its `# X.Y.Z` line
and raises the version, in its own commit.
