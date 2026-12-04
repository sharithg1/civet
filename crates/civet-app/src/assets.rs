//! Civet's embedded files (the app icon, Lucide icons gpui-component doesn't
//! bundle) in front of kit's fonts and gpui-component's icons.

use rust_embed::RustEmbed;

#[derive(RustEmbed, Debug)]
#[folder = "assets"]
#[include = "icons/*.svg"]
#[include = "*.png"]
pub struct CivetAssets;

/// The app's asset source.
pub type Assets = kit::assets::Layered<CivetAssets>;
