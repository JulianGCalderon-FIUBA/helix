<div align="center">

<h1>
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="logo_dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="logo_light.svg">
  <img alt="Helix" height="128" src="logo_light.svg">
</picture>
</h1>

[![Build status](https://github.com/helix-editor/helix/actions/workflows/build.yml/badge.svg)](https://github.com/helix-editor/helix/actions)
[![GitHub Release](https://img.shields.io/github/v/release/helix-editor/helix)](https://github.com/helix-editor/helix/releases/latest)
[![Documentation](https://shields.io/badge/-documentation-452859)](https://docs.helix-editor.com/)
[![GitHub contributors](https://img.shields.io/github/contributors/helix-editor/helix)](https://github.com/helix-editor/helix/graphs/contributors)
[![Matrix Space](https://img.shields.io/matrix/helix-community:matrix.org)](https://matrix.to/#/#helix-community:matrix.org)

</div>

> [!WARNING]
> This is a fork of Helix that adds real-time collaborative editing. It is an
> alpha, not an official Helix feature: expect bugs, and keep your own copy of
> anything important.

# Collaborative editing

Several people edit the same buffers at once, each in their own Helix. There
is no server: editors connect peer to peer with
[iroh](https://www.iroh.computer/), and merge edits with the
[Loro](https://loro.dev/) CRDT.

## Try it

Download `hx` from the [latest release](https://github.com/JulianGCalderon-FIUBA/helix/releases/latest),
extract it and run `./hx` from the extracted folder. Or build it:

```sh
git clone https://github.com/JulianGCalderon-FIUBA/helix
cd helix
cargo run --release
```

Neither replaces a Helix you already have installed.

To start a session, open a file and:

1. Press `Space m n` to yank the session ticket, and send it to the others.
2. Press `Space m s` to share the buffer.

To join one:

1. Copy the ticket and press `Space m j`, or run `:session-join <ticket>`.
2. Press `Space m f` and pick the buffer.

See [Collaborative editing](./book/src/collaboration.md) for the rest, and
[the issues](https://github.com/JulianGCalderon-FIUBA/helix/issues) for known
bugs. Feedback is very welcome.

# Helix

![Screenshot](./screenshot.png)

A [Kakoune](https://github.com/mawww/kakoune) / [Neovim](https://github.com/neovim/neovim) inspired editor, written in Rust.

The editing model is very heavily based on Kakoune; during development I found
myself agreeing with most of Kakoune's design decisions.

For more information, see the [website](https://helix-editor.com) or
[documentation](https://docs.helix-editor.com/).

All shortcuts/keymaps can be found [in the documentation on the website](https://docs.helix-editor.com/keymap.html).

[Troubleshooting](https://github.com/helix-editor/helix/wiki/Troubleshooting)

# Features

- Vim-like modal editing
- Multiple selections
- Built-in language server support
- Smart, incremental syntax highlighting and code editing via tree-sitter

Although it's primarily a terminal-based editor, I am interested in exploring
a custom renderer (similar to Emacs) using wgpu.

Note: Only certain languages have indentation definitions at the moment. Check
`runtime/queries/<lang>/` for `indents.scm`.

# Installation

[Installation documentation](https://docs.helix-editor.com/install.html).

[![Packaging status](https://repology.org/badge/vertical-allrepos/helix-editor.svg?exclude_unsupported=1)](https://repology.org/project/helix-editor/versions)

# Contributing

Contributing guidelines can be found [here](./docs/CONTRIBUTING.md).

# Getting help

Your question might already be answered on the [FAQ](https://github.com/helix-editor/helix/wiki/FAQ).

Discuss the project on the community [Matrix Space](https://matrix.to/#/#helix-community:matrix.org) (make sure to join `#helix-editor:matrix.org` if you're on a client that doesn't support Matrix Spaces yet).

# Credits

Thanks to [@jakenvac](https://github.com/jakenvac) for designing the logo!
