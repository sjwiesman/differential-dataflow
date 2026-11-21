//! `ddp-lsp`: a language server for `.ddp` programs over stdio.

fn main() {
    let (connection, io) = lsp_server::Connection::stdio();
    let result = ddp_lsp::server::run(connection);
    drop(io.join());
    if let Err(e) = result {
        eprintln!("ddp-lsp: {e}");
        std::process::exit(1);
    }
}
