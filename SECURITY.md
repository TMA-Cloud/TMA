# Security Policy

TMA Cloud stores people's files, so treat uploads, file names, paths, share links,
API requests and settings as possibly hostile.

## Reporting a vulnerability

Report it privately through
[GitHub private vulnerability reporting](https://github.com/TMA-Cloud/TMA/security/advisories/new).
Do not open a public issue with a working exploit, a secret or someone's data.

Include:

- the TMA Cloud version (Settings > About shows the app and server versions) or commit, and how it is installed
  (Docker image, source build, desktop app and its system);
- the affected part: server route, web app, desktop app or Cloud Drive;
- what an attacker needs (an account, a share link, network access) and what they gain;
- exact steps to reproduce, with what you expected and what happened.

Remove passwords, keys, tokens and private file contents from logs before you send them.

## Supported versions

Fixes go into the latest release. Update with `./update.sh` (Docker) or the desktop
app's built-in updater.
