#[cfg(not(target_arch = "wasm32"))]
fn main() {
    if let Err(err) = vibenet_client::run_native() {
        eprintln!("vibenet failed: {err}");
        std::process::exit(1);
    }
}

#[cfg(target_arch = "wasm32")]
fn main() {}
