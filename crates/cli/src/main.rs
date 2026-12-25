use clap::Parser;

#[tokio::main]
async fn main() {
    let cli = drivevfs_cli::Cli::parse();
    match drivevfs_cli::run_cli(cli).await {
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
