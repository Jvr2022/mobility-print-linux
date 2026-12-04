mod backend;
mod cloud;
mod cups;
mod cups_management;
mod discovery;
mod enrollment;
mod ipp_job;
mod print_auth;
mod wizard;

use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;

use anyhow::{Result, bail, ensure};
use clap::{Args, Parser, Subcommand};

use mobility_print_linux::printer::{Printer, display_name, ipp_uri, printer_name, queue_name};

#[derive(Parser)]
#[command(
    version,
    about = "Manage CUPS printers and set up PaperCut Mobility Print"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Operation>,
}

#[derive(Subcommand)]
enum Operation {
    /// Manage installed printers or open a printer setup link.
    Gui {
        link: Option<String>,
        #[arg(long)]
        ca_file: Option<PathBuf>,
    },
    #[command(hide = true)]
    Register,
    #[command(hide = true)]
    RegisterBatch,
    #[command(hide = true)]
    ManageQueue,
    /// Watch for print jobs that need your school sign-in.
    WatchAuth,
    #[command(hide = true)]
    SignInJob { id: i32 },
    #[command(hide = true)]
    GuiWorker {
        #[arg(long)]
        ca_file: Option<PathBuf>,
    },
    /// Find printers and choose a queue to add.
    Setup {
        #[command(flatten)]
        source: Source,
        #[arg(long)]
        queue: Option<String>,
    },
    /// Show the printers published by a server or on the local network.
    Discover(Source),
    /// Add a printer using an IPP or IPPS URI supplied by IT.
    Add {
        uri: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        queue: Option<String>,
        /// Ask CUPS for a username and password when printing over IPPS.
        #[arg(long)]
        auth: bool,
    },
}

#[derive(Args)]
struct Source {
    /// Mobility Print hostname or /setup URL. Without this, use local mDNS.
    #[arg(long)]
    server: Option<String>,
    /// CA certificate in PEM format for HTTPS discovery.
    #[arg(long, requires = "server")]
    ca_file: Option<PathBuf>,
    /// Time to wait for printer discovery in seconds.
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u16).range(1..=60))]
    timeout: u16,
}

fn main() {
    if std::env::current_exe()
        .is_ok_and(|path| path.file_name().is_some_and(|name| name == "mobility"))
    {
        std::process::exit(backend::run());
    }
    let command = Cli::parse().command.unwrap_or(Operation::Gui {
        link: None,
        ca_file: None,
    });
    if let Err(error) = run(command) {
        eprintln!("Error: {error:#}");
        std::process::exit(1);
    }
}

fn run(operation: Operation) -> Result<()> {
    match operation {
        Operation::Gui { link, ca_file } => wizard::run(link, ca_file),
        Operation::Register => backend::provision(false),
        Operation::RegisterBatch => backend::provision(true),
        Operation::ManageQueue => backend::manage_queue(),
        Operation::WatchAuth => print_auth::watch(),
        Operation::SignInJob { id } => {
            cups_management::authentication_job(id)?;
            wizard::sign_in_prompt(id)?.wait()?;
            Ok(())
        }
        Operation::GuiWorker { ca_file } => wizard::worker(ca_file.as_deref()),
        Operation::Discover(source) => {
            let printers = find(&source)?;
            for printer in printers {
                let auth = if printer.authentication {
                    "\tusername/password"
                } else {
                    ""
                };
                println!("{}\t{}{auth}", display_name(&printer.name), printer.uri);
            }
            Ok(())
        }
        Operation::Setup { source, queue } => {
            ensure!(
                io::stdin().is_terminal() && io::stdout().is_terminal(),
                "setup needs a terminal; use discover and add for unattended setup"
            );
            let printers = find(&source)?;
            for (index, printer) in printers.iter().enumerate() {
                let host = printer.uri.host_str().unwrap_or_default();
                println!("{}. {} ({host})", index + 1, display_name(&printer.name));
            }

            let Some(index) = select(printers.len())? else {
                return Ok(());
            };
            let printer = &printers[index];
            let queue = queue.unwrap_or_else(|| queue_name(&printer.name));
            cups::add(printer, &queue)
        }
        Operation::Add {
            uri,
            name,
            queue,
            auth,
        } => {
            let uri = ipp_uri(&uri)?;
            let name = name.unwrap_or_else(|| printer_name(&uri));
            ensure!(
                !display_name(&name).trim().is_empty(),
                "provide a name with --name"
            );
            let queue = queue.unwrap_or_else(|| queue_name(&name));
            cups::add(
                &Printer {
                    name,
                    uri,
                    authentication: auth,
                    cloud: None,
                },
                &queue,
            )
        }
    }
}

fn find(source: &Source) -> Result<Vec<Printer>> {
    let mut printers = match &source.server {
        Some(server) => discovery::known_host(server, source.ca_file.as_deref(), source.timeout)?,
        None => discovery::local(source.timeout)?,
    };
    if printers.is_empty() {
        bail!(
            "no Mobility Print printers found; check your network or ask IT for the Mobility Print setup address"
        );
    }
    printers.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.uri.as_str().cmp(right.uri.as_str()))
    });
    printers.dedup_by(|left, right| left.uri == right.uri);
    Ok(printers)
}

fn select(count: usize) -> Result<Option<usize>> {
    loop {
        print!("Printer number (Enter to cancel): ");
        io::stdout().flush()?;

        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        let input = input.trim();
        if input.is_empty() {
            return Ok(None);
        }
        if let Ok(number) = input.parse::<usize>()
            && (1..=count).contains(&number)
        {
            return Ok(Some(number - 1));
        }
        println!("Enter a number between 1 and {count}.");
    }
}
