mod audio;
mod config;
mod daemon;
mod glossary;
mod interim;
mod llm;
mod scores;
mod session;
mod stt;
mod worker;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
struct Cli {
    /// Config file (default: $SSTT_CONFIG_DIR/config.toml, else $XDG_CONFIG_HOME/sstt/config.toml)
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
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("sstt_daemon=info"))
        .format(|out, record| {
            use std::io::Write;
            match record.level() {
                log::Level::Error | log::Level::Warn => {
                    writeln!(out, "sstt-daemon: {}: {}", record.level(), record.args())
                }
                _ => writeln!(out, "sstt-daemon: {}", record.args()),
            }
        })
        .init();
    let cli = Cli::parse();
    let config = config::load(&cli.config.unwrap_or_else(config::default_path))?;
    let glossary_file = config.glossary_file();
    let glossary = glossary::Glossary::new(glossary_file.clone());
    match cli.command {
        Command::Run { wav } => {
            let source = wav.map_or(audio::Source::Mic, audio::Source::Wav);
            let with_glossary = |group: config::LlmGroup| config::LlmGroup {
                glossary_file: glossary_file.clone(),
                ..group
            };
            let refiner = config
                .llm
                .candidates
                .clone()
                .map(|group| llm::Client::new(with_glossary(group)))
                .transpose()?;
            let rewriter = config
                .llm
                .rewrite_group()
                .map(|group| llm::Client::rewriter(with_glossary(group)))
                .transpose()?;
            let transcribers = config
                .stt
                .iter()
                .map(|entry| {
                    let transcriber =
                        stt::Transcriber::new(entry.engine.clone(), glossary.clone())?;
                    Ok((entry.name.clone(), transcriber))
                })
                .collect::<Result<_>>()?;
            let scores = scores::Store::load(scores::default_path());
            daemon::serve(
                source,
                config.stt,
                transcribers,
                scores,
                refiner,
                rewriter,
                config.recording,
            )
            .await
        }
        Command::Transcribe { wav, before } => {
            let first = config::order(&config.stt, |_| 0.0).swap_remove(0);
            let entry = config
                .stt
                .iter()
                .find(|entry| entry.name == first)
                .expect("order returns configured names");
            let transcriber = stt::Transcriber::new(entry.engine.clone(), glossary)?;
            let samples = audio::read_wav_16k(&wav)?;
            let text = transcriber.transcribe(1, samples, &before).await;
            transcriber.shutdown().await;
            println!("{}", text?.text);
            Ok(())
        }
    }
}
