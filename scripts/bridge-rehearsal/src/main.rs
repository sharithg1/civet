//! Bridge rehearsal: the Tauri app's own updater (tauri-plugin-updater 2.14.0,
//! the version shipped in Civet 0.8.2) checks a latest.json, downloads and
//! verifies the GPUI .app.tar.gz, and installs it over a copy of a Tauri
//! Civet.app, exactly as an installed Tauri build would ("Restart to update"
//! then runs `open -n` on the bundle, which this harness does not do). Runs
//! on Tauri's mock runtime: no window.
//!
//! bridge-rehearsal <endpoint> <pubkey-base64> <path/to/Civet.app> <current-version>

use tauri_plugin_updater::UpdaterExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let [_, endpoint, pubkey, bundle, current] = args.as_slice() else {
        return Err(
            "usage: bridge-rehearsal <endpoint> <pubkey> <Civet.app> <current-version>".into(),
        );
    };
    let mut ctx = tauri::test::mock_context(tauri::test::noop_assets());
    // crates/civet-desktop/tauri.conf.json's updater section, with the
    // rehearsal's key and feed.
    ctx.config_mut().plugins.0.insert(
        "updater".into(),
        serde_json::json!({
            "pubkey": pubkey,
            "endpoints": [endpoint],
            // The rehearsal feed is http://127.0.0.1; the real one is https.
            "dangerousInsecureTransportProtocol": true,
        }),
    );
    ctx.package_info_mut().version = current.parse()?;
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .build(ctx)?;
    // The plugin finds the bundle to replace from the running executable.
    let exe = std::path::Path::new(bundle.as_str()).join("Contents/MacOS/civet-desktop");
    let updater = app.updater_builder().executable_path(&exe).build()?;
    let Some(update) = updater.check().await? else {
        println!("tauri updater: no update (current {current})");
        return Ok(());
    };
    println!(
        "tauri updater: {} -> {} from {}",
        update.current_version, update.version, update.download_url
    );
    let bytes = update.download(|_, _| {}, || {}).await?;
    println!(
        "tauri updater: downloaded and verified {} bytes",
        bytes.len()
    );
    update.install(bytes)?;
    println!("tauri updater: installed over {bundle}");
    Ok(())
}
