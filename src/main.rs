use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(name = "sdr", version, about = "Split-Duplex Relay (SDR)")]
struct Cli {
    #[command(subcommand)]
    command: Command,

    /// Enable debug logging (RUST_LOG=sdr=debug)
    #[arg(long)]
    debug: bool,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Run User Local Splitter (ULS)
    Uls {
        /// Path to TOML config
        #[arg(long)]
        config: String,
    },

    /// Run A Split Gateway (ASG)
    Asg {
        /// Path to TOML config
        #[arg(long)]
        config: String,
    },
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    if cli.debug {
        std::env::set_var("RUST_LOG", std::env::var("RUST_LOG").unwrap_or_else(|_| "sdr=debug".to_string()));
    }

    env_logger::init();

    match cli.command {
        Command::Uls { config } => {
            let cfg = sdr::config::UlsConfig::load_toml(&config)?;
            sdr::uls::run(cfg).await?;
        }
        Command::Asg { config } => {
            let cfg = sdr::config::AsgConfig::load_toml(&config)?;
            sdr::asg::run(cfg).await?;
        }
    }

    Ok(())
}
