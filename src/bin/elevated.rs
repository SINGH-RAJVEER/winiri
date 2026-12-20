#![windows_subsystem = "windows"]

fn main() -> std::process::ExitCode {
    match winiri::backend::admin::run_helper() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(_) => std::process::ExitCode::FAILURE,
    }
}
