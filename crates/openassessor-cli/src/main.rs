use std::{
    io::{IsTerminal, read_to_string, stdin},
    net::SocketAddr,
    process::ExitCode,
};

use clap::{Parser, Subcommand, builder::NonEmptyStringValueParser};
use openassessor::{
    Lookup,
    http::ProxySetting,
    mcp::serve_stdio,
    server::{ServerOptions, serve},
    tools::call,
};
use serde_json::json;

/// Look up official property records by address, coordinates or parcel ID.
///
/// Requests go through a proxy when OPENASSESSOR_PROXY holds its address.
#[derive(Parser)]
#[command(name = "openassessor", version)]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serve a local agent over MCP on standard input and output
    Mcp,
    /// Serve MCP at /mcp and REST at /v1 on this computer
    Serve {
        #[arg(long, default_value = "127.0.0.1:7979", value_parser = loopback)]
        address: SocketAddr,
        /// Bearer token that every request must send
        #[arg(long, env = "OPENASSESSOR_TOKEN", hide_env_values = true, value_parser = NonEmptyStringValueParser::new())]
        token: String,
    },
    /// Run one tool and print its reply
    Call {
        /// lookup_property, check_coverage, list_layers, query_layer or describe_schema
        tool: String,
        /// A JSON object. Read from standard input when left out
        #[arg(long)]
        arguments: Option<String>,
    },
}

fn loopback(text: &str) -> Result<SocketAddr, &'static str> {
    text.parse::<SocketAddr>()
        .ok()
        .filter(|address| address.ip().is_loopback())
        .ok_or("expected a loopback address and port")
}

fn main() -> anyhow::Result<ExitCode> {
    let command = Arguments::parse().command;
    let lookup = Lookup::with_embedded_sources(ProxySetting::from_env()?)?;
    let runtime = tokio::runtime::Runtime::new()?;
    match command {
        Command::Mcp => runtime.block_on(serve_stdio(lookup))?,
        Command::Serve { address, token } => {
            runtime.block_on(serve(lookup, ServerOptions { address, token }))?;
        }
        Command::Call { tool, arguments } => {
            let text = match arguments {
                Some(text) => text,
                None if stdin().is_terminal() => String::new(),
                None => read_to_string(stdin())?,
            };
            let arguments = if text.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(&text)?
            };
            let reply = runtime.block_on(call(&lookup, &tool, &arguments));
            println!("{}", reply.body);
            if reply.is_error {
                return Ok(ExitCode::FAILURE);
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}
