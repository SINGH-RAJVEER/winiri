//! Print every snapshot the tray provider publishes for N seconds: the
//! notification area icons it collected. While it runs, its `Shell_TrayWnd`
//! stands in front of Explorer's and forwards everything to it, so the tray
//! keeps working. It never clicks an icon.
//!
//! ```text
//! cargo run -p winiri-shell-core --features provider-tray --example provider_tray [-- <seconds>]
//! ```

#[cfg(feature = "provider-tray")]
fn main() {
    use std::time::{Duration, Instant};
    use winiri_shell_core::providers::tray::TrayHost;
    use winiri_shell_core::providers::Provider;

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "winiri_shell_core=info".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    let secs: u64 = std::env::args()
        .skip(1)
        .find_map(|a| a.parse().ok())
        .unwrap_or(10);
    let start = Instant::now();
    let provider = Provider::<TrayHost>::start().expect("spawn the provider thread");
    let updates = provider.updates.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(secs));
        updates.close();
    });

    let mut n = 0u64;
    while let Ok(state) = provider.updates.recv_blocking() {
        n += 1;
        println!(
            "#{n} {:.2}s {} icon(s)",
            start.elapsed().as_secs_f32(),
            state.icons.len()
        );
        for icon in &state.icons {
            let size = icon.icon.as_ref().map_or("no icon".to_string(), |i| {
                format!("{}x{}", i.width, i.height)
            });
            println!("  {:?} [{size}] {:?}", icon.key, icon.tooltip);
        }
    }
    println!("{n} snapshots in {secs} s");
}

#[cfg(not(feature = "provider-tray"))]
fn main() {
    eprintln!("build with --features provider-tray");
}
