//! Both integration suites run against the control guest and the SDK example.
pub fn guest() -> Vec<u8> {
    let path = std::env::var_os("DDIR_WASM_GUEST")
        .unwrap_or_else(|| "target/wasm32-unknown-unknown/release/tools_guest.wasm".into());
    std::fs::read(&path).unwrap_or_else(|err| {
        panic!("Cannot read guest {path:?} ({err}). Run ./run.sh --check to build and test both guests.")
    })
}
