//! The native server and its command line, used for local runs and tests.
//! Production runs the same router inside a Cloudflare Worker (`src/worker.rs`).

#[cfg(not(target_arch = "wasm32"))]
#[tokio::main]
async fn main() {
    fcm_microservice::run().await;
}

#[cfg(target_arch = "wasm32")]
fn main() {}
