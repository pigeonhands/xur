# xur-lsp

[![crates.io](https://img.shields.io/crates/v/xur-lsp)](https://crates.io/crates/xur-lsp)
[![docs.rs](https://img.shields.io/docsrs/xur-lsp)](https://docs.rs/xur-lsp)
[![license](https://img.shields.io/crates/l/xur-lsp)](https://github.com/pigeonhands/xur/blob/master/LICENSE-MIT)

The language server of the [Xur](https://github.com/pigeonhands/xur) language:
diagnostics with type errors, completion, go-to-definition, hover, inlay hints,
references, document symbols and signature help, over stdio.

## Usage

`xur lsp` runs it. For an editor that wants a program of its own:

```sh
cargo install xur-lsp
```

Point the editor at the `xur-lsp` binary for `.xur` files, as in this
configuration for Neovim:

```lua
vim.filetype.add({ extension = { xur = "xur" } })
vim.lsp.config("xur", { cmd = { "xur-lsp" }, filetypes = { "xur" } })
vim.lsp.enable("xur")
```

As a library, `run` serves one client on the process's stdin and stdout until it
disconnects:

```rust,no_run
fn main() -> anyhow::Result<()> {
    xur_lsp::run()
}
```

Every open file is analysed together with the files it imports, as edited in the
editor and not as saved. The types it shows come from
[`xur-types`](https://docs.rs/xur-types).

## Features

- `std-default` *(default)*: the server knows every `std` module of a default
  `xur` build.
- `stub` *(default)*: it also knows the modules of
  [`xur-stub`](https://docs.rs/xur-stub) (`std::stub::*`), for scripts that run
  inside another process. This links the stub's hooking dependencies.

Part of the [Xur](https://github.com/pigeonhands/xur) workspace.
