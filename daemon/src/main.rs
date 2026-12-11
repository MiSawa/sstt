mod audio;
mod config;
mod daemon;
mod llm;
mod session;
mod stt;
mod worker;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
struct Cli {
    /// Config file (default: $XDG_CONFIG_HOME/sstt/config.toml)
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serve dev.sstt.Daemon1 on the session bus
    Run {
        /// Take the recording from this WAV file instead of the microphone
        #[arg(long)]
        wav: Option<PathBuf>,
    },
    /// Transcribe a WAV file and print the text
    Transcribe { wav: PathBuf },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let config = config::load(&cli.config.unwrap_or_else(config::default_path))?;
    let transcriber = stt::Transcriber::new(config.stt)?;
    match cli.command {
        Command::Run { wav } => {
            let source = wav.map_or(audio::Source::Mic, audio::Source::Wav);
            let refiner = config.llm.candidates.map(llm::Client::new).transpose()?;
            daemon::serve(source, transcriber, refiner, config.recording).await
        }
        Command::Transcribe { wav } => {
            let samples = audio::read_wav_16k(&wav)?;
            let text = transcriber.transcribe(1, samples).await;
            transcriber.shutdown().await;
            println!("{}", text?);
            Ok(())
        }
    }
}
