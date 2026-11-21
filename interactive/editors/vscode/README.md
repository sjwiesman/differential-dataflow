# DDP for VS Code

Highlighting for ddir programs (`.ddp`) and a client for `ddp-lsp` (`interactive/lsp`):
diagnostics, hover with inferred shapes, go to definition, references, highlights, the outline,
completion as you type, and inlay hints with the shapes of collections and lambda variables.
`editor.inlayHints.enabled` turns the hints on and off; they are on by default. VS Code shortens a
line's hints once together they pass `editor.inlayHints.maximumLength` characters (43 by default),
so a pattern with many names shows `who:…`; set it to `0` to see every shape whole.

## Install

From the repository root, build the language server, then package and install the extension:

```sh
cargo install --path interactive/lsp
cd interactive/editors/vscode
npm install
npx @vscode/vsce package --skip-license
code --install-extension ddp-0.1.0.vsix
```

The extension runs `ddp.server.path` when it is set, else `~/.cargo/bin/ddp-lsp` when it exists,
else `ddp-lsp` on `PATH`. After reinstalling the binary, run **DDP: Restart language server** from
the command palette.

`../../lsp/tests/words.rs` checks that `syntaxes/ddp.tmLanguage.json` highlights every word in
`../../lsp/src/words.rs`.
