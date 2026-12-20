mod cli;
mod content;
mod engine;
mod index;
mod json;
mod query;
mod search;
mod server;
mod watch;
mod zip;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(cli::run(args));
}
