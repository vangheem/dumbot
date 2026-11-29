//! The `dumbot` command: the app, or the command line (see `cli`).

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if dumbot::appbundle::cli(&args) || dumbot::cli::run(&args) {
        return;
    }
    #[cfg(feature = "gui")]
    dumbot::app::main();
    #[cfg(not(feature = "gui"))]
    {
        eprintln!("dumbot: this build has no app; run `dumbot help`");
        std::process::exit(2);
    }
}
