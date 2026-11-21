# ddp-lsp

A language server for ddir programs (`.ddp`), built on this crate's own parser, lowering and shape
inference, so it reads a program exactly as the `interactive` it is built with does. It gives:

- diagnostics as you type: parse and name errors, and shape conflicts, each on the statement or
  name it is about
- hover on a collection: its inferred `(key, val)` shape, its source (`input 0`, `import "x"`), and
  the comment above its statement
- go to definition, references and highlights, for collections, scope paths (`reach::reach`,
  `::children_idx`) and lambda parameters
- a document outline, with scopes nested
- completion: after `|` the pipeline operators; where a collection goes, the visible bindings with
  their shapes and the scopes for paths; after `scope::` that scope's bindings; in a lambda body,
  its parameters, then corgi's words; after `call` the functions; in a shape, the shapes
- inlay hints: each name's inferred shape after it, `let roots: (int, ())` and `map((n: int, ()) ->
  ...)`. Collections get one at their first definition, except where the statement already writes
  the shape (a `var x : shape`, an `output "x" : shape`, a `let` that is only an ascribed source).
  Lambda variables get one for a slot's pattern names and the names of its body's top-level
  `let ... in` chain, each typed by corgi at the rows the slot reads. Names of a lambda nested in a
  body, such as a `fold` step or a `match` arm, get none. A hint longer than 40 characters is cut,
  with the whole shape in its tooltip

When a program does not parse, hover, completion and collection hints keep the shapes from the last
version that did, and hover and the hints' tooltips say so. Lambda variables have no hints until it
parses again. An `import` has no publishing program in an editor, so it takes the shape it
declares, noted as information on the statement.

Some hosts template a program with `@NAME@` placeholders that they replace with integers before
installing it. The server checks each placeholder as an integer.

## Install

You need Rust 1.88 or newer (the workspace's `rust-version`) and network access the first time:
cargo fetches corgi from GitHub at the revision `Cargo.toml` pins.

From the root of a differential-dataflow checkout:

```sh
cargo install --path interactive/lsp
```

This builds the server in release mode and puts the `ddp-lsp` binary in `~/.cargo/bin`. Check that
your shell finds it:

```sh
command -v ddp-lsp
```

If that prints nothing, add `~/.cargo/bin` to your `PATH`, or give your editor the binary's full
path. Running `ddp-lsp` by hand prints nothing and waits: it speaks LSP over stdin and stdout, and
is meant to be started by an editor. Stop it with Ctrl-C.

## Editor setup

| Editor | Setup |
| --- | --- |
| VS Code | Package and install the extension in `interactive/editors/vscode` (its README has the steps). It finds `~/.cargo/bin/ddp-lsp` on its own. |
| Vim, Neovim | Add `interactive/editors/vim` to the runtime path and register the server; `interactive/editors/vim/README.md` has the vim-lsp and Neovim 0.11 snippets. |
| Any other LSP client | Run the command `ddp-lsp` over stdio for files ending in `.ddp`, with language id `ddp`. No initialization options are needed. |

Each editor's README also says how to turn on inlay hints.

## Update and uninstall

After pulling changes, run the same `cargo install --path interactive/lsp`. It replaces the binary.
An editor keeps running the old one until its language server restarts.

To remove it:

```sh
cargo uninstall ddp-lsp
```

## Development

```sh
cargo test -p ddp-lsp
```

`tests/analysis.rs` checks every `.ddp` program under `interactive/examples` and
`interactive/bench` for errors, so a change to the language shows up there too.

`src/words.rs` lists the words of DDP and corgi that completion offers. `tests/words.rs` checks that
both editor grammars highlight each of them, so a new word fails the tests until the grammars have
it.
