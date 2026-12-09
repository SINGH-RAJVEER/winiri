//! Live check for the brightness provider: starts it and prints every snapshot
//! for N seconds (default 20). Read-only by default.
//!
//! ```text
//! cargo run -p winiri-shell-core --features provider-brightness --example provider_brightness -- [SECS] [--refresh] [--set-same] [--night-light]
//! ```
//!
//! - `--refresh`: send `Refresh` after the first snapshot (re-reads DDC/CI).
//! - `--set-same`: set every display to exactly the percent it already has,
//!   to exercise the setters without changing anything visible.
//! - `--night-light`: flip Night light after the first snapshot, then put it
//!   back three seconds later (visible: the screen warms or cools briefly).

#[cfg(all(windows, feature = "provider-brightness"))]
fn main() {
    use std::time::{Duration, Instant};
    use winiri_shell_core::providers::brightness::{Brightness, BrightnessCommand};
    use winiri_shell_core::providers::Provider;

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let secs: u64 = args.iter().find_map(|s| s.parse().ok()).unwrap_or(20);
    let refresh = args.iter().any(|a| a == "--refresh");
    let set_same = args.iter().any(|a| a == "--set-same");
    let night_light = args.iter().any(|a| a == "--night-light");

    let start = Instant::now();
    let provider = Provider::<Brightness>::start().expect("start the brightness provider");
    let end = start + Duration::from_secs(secs);
    let mut first = true;
    // Night light as found, and when to put it back.
    let mut restore: Option<(bool, Instant)> = None;
    while Instant::now() < end {
        if let Some((on, at)) = restore {
            if Instant::now() >= at {
                println!("  night light back to {on}");
                provider.send(BrightnessCommand::SetNightLight(on));
                restore = None;
            }
        }
        match provider.updates.try_recv() {
            Ok(state) => {
                println!("{:>7.3}s {state:?}", start.elapsed().as_secs_f64());
                if first {
                    first = false;
                    if set_same {
                        for d in &state.displays {
                            println!("  set {} to its current {}%", d.id, d.percent);
                            provider.send(BrightnessCommand::Set {
                                id: d.id.clone(),
                                percent: d.percent,
                            });
                        }
                    }
                    if refresh {
                        println!("  refresh");
                        provider.send(BrightnessCommand::Refresh);
                    }
                    if night_light {
                        match state.night_light {
                            Some(on) => {
                                println!("  night light to {}", !on);
                                provider.send(BrightnessCommand::SetNightLight(!on));
                                restore = Some((on, Instant::now() + Duration::from_secs(3)));
                            }
                            None => println!("  night light unavailable"),
                        }
                    }
                }
            }
            Err(async_channel::TryRecvError::Closed) => {
                println!("provider unavailable (channel closed)");
                return;
            }
            Err(async_channel::TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(50))
            }
        }
    }
}

#[cfg(not(all(windows, feature = "provider-brightness")))]
fn main() {
    eprintln!("build with --features provider-brightness");
}
