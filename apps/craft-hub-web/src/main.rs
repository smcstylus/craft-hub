// Craft Hub – WebAssembly entry point.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Craft-style Trunk entry point. Shared Rust sources stay identical to desktop.
#[allow(dead_code)]
#[path = "../../../src/model.rs"]
mod model;
use model::{AppState, Asset, Release, SystemInfo};
#[allow(dead_code)]
#[path = "../../../src/backend/catalog.rs"]
mod catalog;
mod data;

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
#[path = "../../../src/appearance.rs"]
mod appearance;
#[cfg(target_arch = "wasm32")]
mod browser;
#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
#[path = "../../../src/i18n.rs"]
mod i18n;
#[cfg(target_arch = "wasm32")]
#[path = "../../../src/release_label.rs"]
mod release_label;

#[cfg(target_arch = "wasm32")]
fn main() {
    browser::start();
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    eprintln!("Craft Hub Web: run trunk serve or trunk build --release in apps/craft-hub-web.");
}
