use clap::Parser;

#[tokio::main]
async fn main() {
    let cli = driveway_cli::Cli::parse();
    match driveway_cli::run_cli(cli).await {
        Ok(output) => {
            if !output.is_empty() {
                println!("{output}");
            }
        }
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
    }
}
