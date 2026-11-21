# DDP for Vim and Neovim

Highlighting for ddir programs (`.ddp`). It covers the collection language (`let`, `set`, `input`,
`output`, scopes, `| map`, `| join`, ...) and the corgi lambda bodies (`->`, `.N` projections,
postfix words like `eq`, `cap_list`, `x call fsqrt`), and `@NAME@` placeholders.

## Install

Add this directory to the runtime path in `~/.vimrc` or `init.vim`, before `filetype plugin on`:

```vim
set runtimepath+=~/differential-dataflow/interactive/editors/vim
```

For Neovim with `init.lua`:

```lua
vim.opt.runtimepath:append(vim.fn.expand("~/differential-dataflow/interactive/editors/vim"))
```

With a plugin manager, point it at the local directory instead, for example
`Plug '~/differential-dataflow/interactive/editors/vim'` with vim-plug.

Opening a `.ddp` file then sets `filetype=ddp`. `gc` style commenting plugins use `-- `.

## Language server

Install `ddp-lsp` as `interactive/lsp/README.md` describes. With vim-lsp, register it for the `ddp`
filetype:

```vim
if executable('ddp-lsp')
  augroup ddp_lsp
    autocmd!
    autocmd User lsp_setup call lsp#register_server({
      \ 'name': 'ddp-lsp',
      \ 'cmd': {server_info -> ['ddp-lsp']},
      \ 'allowlist': ['ddp'],
      \ })
  augroup END
endif
```

Completion comes through `omnifunc`: with `setlocal omnifunc=lsp#complete` in vim-lsp's
`lsp_buffer_enabled` hook, `<C-x><C-o>` offers what fits at the cursor.

With Neovim 0.11 or later:

```lua
vim.lsp.config("ddp", { cmd = { "ddp-lsp" }, filetypes = { "ddp" }, root_markers = { ".git" } })
vim.lsp.enable("ddp")
```

Inlay hints show each name's inferred shape after it. Neovim turns them on with
`vim.lsp.inlay_hint.enable(true)`, and vim-lsp with `let g:lsp_inlay_hints_enabled = 1`.

## Source of the word lists

The keywords and collection operators come from `interactive/src/parse/pipe.rs`. The lambda words
come from corgi's `frontend` and the ddir base scope (the `f*` float functions and `bit_length`).
`../../lsp/tests/words.rs` checks that this grammar highlights every word in
`../../lsp/src/words.rs`.
