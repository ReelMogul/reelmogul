//! Thin desktop adapter for ReelMogul Studio.
//!
//! This binary stub will host the Tauri 2 IPC boundary delegating all domain,
//! storage, provider, and media assembly operations to `reelmogul-core`.

fn main() {
    println!("ReelMogul Studio v{}", reelmogul_core::version());
}
