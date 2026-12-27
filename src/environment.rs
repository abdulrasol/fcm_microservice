//! The settings of the process: environment variables on the native server,
//! variables and secrets of the Worker on Cloudflare.

/// Reads one setting by name.
#[cfg(not(target_arch = "wasm32"))]
pub fn var(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

#[cfg(target_arch = "wasm32")]
static VALUES: std::sync::OnceLock<std::collections::HashMap<String, String>> =
    std::sync::OnceLock::new();

/// Reads one setting by name.
#[cfg(target_arch = "wasm32")]
pub fn var(name: &str) -> Option<String> {
    VALUES.get().and_then(|values| values.get(name).cloned())
}

/// Keeps the text bindings of the Worker, once per isolate. A new value of a
/// secret deploys a new version, so the copy never gets old.
#[cfg(target_arch = "wasm32")]
pub fn load(env: &worker::Env) {
    use worker::js_sys::{Array, Object};
    use worker::wasm_bindgen::JsCast;

    VALUES.get_or_init(|| {
        Object::entries(env.unchecked_ref())
            .iter()
            .filter_map(|entry| {
                let entry: Array = entry.dyn_into().ok()?;
                Some((entry.get(0).as_string()?, entry.get(1).as_string()?))
            })
            .collect()
    });
}
