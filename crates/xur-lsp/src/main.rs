//! `xur-lsp`: the Xur language server on its own, over stdio. The same
//! server runs as `xur lsp`.

fn main() -> anyhow::Result<()> {
    xur_lsp::run()
}
