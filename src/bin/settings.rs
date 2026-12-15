//! On-demand native Windows settings. No console or background manager starts on open.
#![windows_subsystem = "windows"]

use clap::{Parser, ValueEnum};
use std::path::PathBuf;
use windows::core::PCWSTR;
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

#[derive(Clone, Copy, Default, ValueEnum)]
enum PreviewTheme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Parser)]
#[command(name = "winiri-settings", version, about = "Winiri native settings")]
struct Args {
    #[arg(short, long)]
    config: Option<PathBuf>,
    /// Validate configuration without opening a window or starting Winiri.
    #[arg(long)]
    validate: bool,
    /// Render an owned preview of the actual native controls to a BMP.
    #[arg(long)]
    render: Option<PathBuf>,
    #[arg(long, default_value_t = 0)]
    page: usize,
    #[arg(long, default_value_t = 0)]
    dpi: u32,
    #[arg(long, default_value_t = 1120)]
    width: i32,
    #[arg(long, default_value_t = 780)]
    height: i32,
    /// Appearance override for native previews; normally follows Windows.
    #[arg(long, value_enum, default_value = "system")]
    theme: PreviewTheme,
    /// Exercise the real controls using an isolated configuration fixture.
    #[arg(long)]
    self_test: Option<PathBuf>,
    /// Render the on-screen shortcut guide for this config to a BMP, over a plain
    /// backdrop.  --width/--height are the work area in logical pixels, --dpi its scale.
    #[arg(long)]
    render_guide: Option<PathBuf>,
}

/// The guide exactly as the manager would build it for `config`, painted offscreen.
fn render_guide(
    config: &std::path::Path,
    out: &std::path::Path,
    appearance: winiri::settings::theme::Appearance,
    dpi: u32,
    width: i32,
    height: i32,
) -> anyhow::Result<()> {
    let decoded = winiri::config::decode::decode_file(config);
    anyhow::ensure!(!decoded.has_errors(), "The configuration has errors.");
    let config = decoded.config;
    let prefix = winiri::input::mod_key_flags(&config.input.mod_key)
        .unwrap_or(winiri::input::DEFAULT_MOD_KEY);
    let guide = winiri::overlay::shortcut_guide::with_pointer_section(
        winiri::overlay::shortcut_guide::build(
            &winiri::backend::message_loop::config_bindings(&config),
            prefix,
        ),
        &config,
    );
    let theme = winiri::settings::theme::Theme::load(appearance);
    let palette = winiri::overlay::guide_paint::Palette::card(&theme);
    let scale = dpi.max(96) as f64 / 96.0;
    let card = winiri::overlay::guide_paint::render_card(
        &guide,
        &palette,
        scale,
        (width as f64 * scale) as i32,
        (height as f64 * scale) as i32,
        0,
    )
    .ok_or_else(|| anyhow::anyhow!("The guide could not be painted."))?;
    let backdrop = if theme.dark { 0x2f3b48 } else { 0x9fb2c4 };
    std::fs::write(out, winiri::overlay::guide_paint::card_bmp(&card, backdrop))?;
    Ok(())
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

fn main() {
    // The update helper: a copy of this program that the manager starts to run setup.
    let raw: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if raw.len() == 3 && raw[1] == winiri::update::apply::ARG {
        std::process::exit(winiri::update::apply::run(std::path::Path::new(&raw[2])));
    }
    let args = match Args::try_parse() {
        Ok(args) => args,
        Err(error) => {
            winiri::logging::attach_parent_console();
            error.exit()
        }
    };
    let testing = args.validate
        || args.render.is_some()
        || args.self_test.is_some()
        || args.render_guide.is_some();
    let result = (|| -> anyhow::Result<()> {
        if let Some(out) = args.self_test {
            return winiri::settings::ui::self_test(&out);
        }
        let selected = winiri::config::search::resolve(args.config);
        // Match the daemon's first-run policy. Explicit CLI/environment paths
        // and offline validation/preview never create a configuration.
        if !args.validate && args.render.is_none() && args.render_guide.is_none() {
            selected.create_default()?;
        }
        let path = if selected.path.is_absolute() {
            selected.path
        } else {
            std::env::current_dir()?.join(selected.path)
        };
        let appearance = match args.theme {
            PreviewTheme::System => winiri::settings::theme::Appearance::System,
            PreviewTheme::Light => winiri::settings::theme::Appearance::Light,
            PreviewTheme::Dark => winiri::settings::theme::Appearance::Dark,
        };
        if let Some(out) = &args.render_guide {
            return render_guide(&path, out, appearance, args.dpi, args.width, args.height);
        }
        if args.validate {
            let document = winiri::settings::document::SettingsDocument::load(&path)?;
            winiri::logging::attach_parent_console();
            println!("Configuration is valid: {}", document.path.display());
            return Ok(());
        }
        winiri::settings::ui::run(winiri::settings::ui::Options {
            config: path,
            render: args.render,
            page: args.page,
            dpi: args.dpi,
            width: args.width,
            height: args.height,
            appearance,
        })
    })();
    if let Err(error) = result {
        if testing {
            winiri::logging::attach_parent_console();
            eprintln!("{error:#}");
        } else {
            unsafe {
                MessageBoxW(
                    None,
                    PCWSTR(wide(&format!("Winiri Settings could not open.\n\n{error:#}")).as_ptr()),
                    PCWSTR(wide("Winiri Settings").as_ptr()),
                    MB_OK | MB_ICONERROR,
                );
            }
        }
        std::process::exit(1);
    }
}
