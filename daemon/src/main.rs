mod audio;
mod config;
mod daemon;
mod glossary;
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
    Transcribe {
        wav: PathBuf,
        /// Text before the cursor, given to the model as a hint
        #[arg(long, default_value = "")]
        before: String,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let config = config::load(&cli.config.unwrap_or_else(config::default_path))?;
    let glossary_file = config.glossary_file();
    let glossary = glossary::Glossary::new(glossary_file.clone());
    let transcriber = stt::Transcriber::new(config.stt, glossary)?;
    match cli.command {
        Command::Run { wav } => {
            let source = wav.map_or(audio::Source::Mic, audio::Source::Wav);
            let refiner = config
                .llm
                .candidates
                .map(|group| {
                    llm::Client::new(config::LlmGroup {
                        glossary_file,
                        ..group
                    })
                })
                .transpose()?;
            daemon::serve(source, transcriber, refiner, config.recording).await
        }
        Command::Transcribe { wav, before } => {
            let samples = audio::read_wav_16k(&wav)?;
            let text = transcriber.transcribe(1, samples, &before).await;
            transcriber.shutdown().await;
            println!("{}", text?);
            Ok(())
        }
    }
}
