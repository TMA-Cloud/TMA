<div align="center">

# TMA Cloud

**Self-hosted cloud storage: your files, encrypted in your own bucket, written in Rust.**

_By [Zinadin Zidan](https://github.com/ZIDAN44) and the TMA Cloud contributors._

[![CI](https://github.com/TMA-Cloud/TMA/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/TMA-Cloud/TMA/actions/workflows/ci.yml) [![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

[tmacloud.dev](https://tmacloud.dev) · [Download](https://github.com/TMA-Cloud/TMA/releases/latest) · [Documentation](https://tma-cloud.github.io/Wiki) · [Changelog](https://tma-cloud.github.io/Wiki/docs/changelog/overview)

<img src="https://tma-cloud.github.io/Wiki/img/file-manager-light.png" alt="A project folder in the grid view, light theme" width="100%">

<table>
  <tr>
    <td width="50%"><img src="https://tma-cloud.github.io/Wiki/img/dashboard.png" alt="The dashboard with recent files, dark theme"></td>
    <td width="50%"><img src="https://tma-cloud.github.io/Wiki/img/admin-light.png" alt="The Administration settings, light theme"></td>
  </tr>
</table>

</div>

TMA Cloud keeps your files on a server you run. You use them from the browser, from the desktop app for Windows, macOS and Linux, or as a folder on your computer with Cloud Drive. The files are encrypted before they reach your S3-compatible bucket. More screens are in the [gallery](https://tma-cloud.github.io/Wiki/docs/gallery).

## Features

- **[Encrypted storage](https://tma-cloud.github.io/Wiki/docs/concepts/file-system#storage)** --- Encrypt files with AES-256-GCM in any S3-compatible bucket
- **[Desktop app](https://tma-cloud.github.io/Wiki/docs/getting-started/desktop-app)** --- A native app for Windows, macOS and Linux, and the same interface in the browser
- **[Cloud Drive](https://tma-cloud.github.io/Wiki/docs/getting-started/desktop-app#cloud-drive)** --- Open and save cloud files from any app on Windows, Linux or macOS
- **[Document editing](https://tma-cloud.github.io/Wiki/docs/getting-started/desktop-app#open-files-in-desktop-apps)** --- Edit Word, Excel, PowerPoint and PDF files in the browser with [TMA Office](https://github.com/TMA-Cloud/tma-office), and any file in the apps on your computer
- **[Controlled sharing](https://tma-cloud.github.io/Wiki/docs/concepts/sharing-model)** --- Create read-only links with expiry and a separate domain
- **[Sub-user access](https://tma-cloud.github.io/Wiki/docs/guides/user/sub-users)** --- Give each login separate permissions over the same files
- **[Large-file workflows](https://tma-cloud.github.io/Wiki/docs/concepts/file-system#large-file-handling)** --- Stream transfers and queue bulk file operations

## Quick Start

Download and run the installation script

```bash
curl -fsSL https://raw.githubusercontent.com/TMA-Cloud/TMA/main/setup.sh | bash
```

For detailed setup instructions, see the [Documentation Wiki](https://tma-cloud.github.io/Wiki).

## Building from source

TMA Cloud is written in Rust: the server, the web app (WebAssembly) and the desktop app share one workspace.

```bash
cargo run -p tma-server -- serve --with-worker   # API, web app and background worker
cd apps/tma-cloud-web && trunk build --release   # the web app the server serves
cargo run -p tma-cloud                           # the desktop app
cargo xtask ci                                   # format, lints and tests, as CI runs them
cargo xtask demo                                 # a seeded demo instance on :3100 (needs Docker)
```

The server reads its settings from `.env` (see `.env.example`).

## Documentation

**Full documentation is available in the [Documentation Wiki](https://tma-cloud.github.io/Wiki)**

## Contributing

Contributions, issues, and feature requests are welcome!\
Feel free to open a pull request or create an issue.

## License

This project is released under the [MIT License](LICENSE).

## Credits

- **[Zinadin Zidan](https://github.com/ZIDAN44)** --- Developer & creator
