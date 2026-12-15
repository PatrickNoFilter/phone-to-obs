mod supervisor;
mod ui;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        supervisor::print_help();
    } else if args.iter().any(|arg| arg == "--headless" || arg == "--cli") {
        supervisor::run_cli(&args);
    } else {
        ui::run();
    }
}
