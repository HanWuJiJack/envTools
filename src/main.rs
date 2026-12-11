mod bash;
mod brew_source;
mod cli;
mod git;
mod go;
mod java;
mod manager;
mod maven;
mod node;
mod platform;
mod python;
mod sources;
mod system;
mod tools;
mod uninstall;
mod update;
mod utils;
mod versions;
mod web;

use clap::Parser;
use colored::Colorize;

#[tokio::main]
async fn main() {
    let opts = cli::Opts::parse();

    let result = if opts.web {
        web::serve(opts.port).await
    } else {
        cli::run(opts)
    };

    if let Err(err) = result {
        eprintln!("\n{} {:#}", "错误:".red().bold(), err);
        std::process::exit(1);
    }
}
