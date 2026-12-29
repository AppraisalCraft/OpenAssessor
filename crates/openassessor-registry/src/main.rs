mod health;
mod openaddresses;

use std::{
    fs,
    path::{Path, PathBuf},
};

use clap::{Parser, Subcommand};
use openassessor::{
    http::{HttpOptions, ProxySetting},
    source::Sources,
};

/// Maintainer tool for OpenAssessor's source list. Run it from the project root.
#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write crates/openassessor/sources.json from OpenAddresses
    Convert {
        /// A clean OpenAddresses clone at the commit in registry/openaddresses.commit
        #[arg(long)]
        openaddresses: PathBuf,
    },
    /// Ask every listed server for its layer details and print which answer
    Health {
        /// The Census county population file
        #[arg(long)]
        population: PathBuf,
    },
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Command::Convert { openaddresses } => {
            let sources = openaddresses::convert(&openaddresses, Path::new("registry"))?;
            fs::write("crates/openassessor/sources.json", one_per_line(&sources)?)?;
            let (parcels, addresses) = (sources.parcels.len(), sources.addresses.len());
            println!("{parcels} parcel layers, {addresses} address layers");
        }
        Command::Health { population } => {
            let sources = Sources::embedded();
            let counties = openaddresses::population(&population)?;
            let asking = health::ask(
                sources,
                HttpOptions {
                    proxy: ProxySetting::from_env()?,
                    ..HttpOptions::default()
                },
            );
            let answers = tokio::runtime::Runtime::new()?.block_on(asking)?;
            print!("{}", health::report(sources, &answers, &counties));
        }
    }
    Ok(())
}

/// JSON with one entry on each line, so that a change shows as one line.
fn one_per_line(sources: &Sources) -> serde_json::Result<String> {
    fn lines<T: serde::Serialize>(entries: &[T]) -> serde_json::Result<String> {
        let lines: Vec<_> = entries
            .iter()
            .map(serde_json::to_string)
            .collect::<Result<_, _>>()?;
        Ok(lines.join(",\n"))
    }
    Ok(format!(
        "{{\"commit\":\"{}\",\"states\":[\n{}\n],\"counties\":[\n{}\n],\"parcels\":[\n{}\n],\"addresses\":[\n{}\n]}}\n",
        sources.commit,
        lines(&sources.states)?,
        lines(&sources.counties)?,
        lines(&sources.parcels)?,
        lines(&sources.addresses)?
    ))
}
