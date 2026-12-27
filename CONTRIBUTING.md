# Contributing

Thanks for helping. The rules for code in this repository, for people and AI agents
alike, are in [AGENTS.md](AGENTS.md): read it before your first change. In short:

- Build and test with `cargo xtask ci`; see [README.md](README.md) for building from source.
- Turn on the git hooks once per clone with `make hooks`.
- Keep each commit to one change, with a message in git's own style and a sign-off
  (`git commit -s`). AI tools are not listed as co-authors.
- Add a line to the release notes in the same commit; see [changelog/README.md](changelog/README.md).
- Check a change users can see in the demo instance (`cargo xtask demo`), and attach
  screenshots of it to the pull request.
- A change users can see also updates the [wiki](https://github.com/TMA-Cloud/Wiki)
  in the same pull request series.
- Report security problems privately; see [SECURITY.md](SECURITY.md).
