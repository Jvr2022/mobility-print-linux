use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use mobility_print_linux::setup_protocol::{MAX_SETUP_LINK, Request};
use serde::de::DeserializeOwned;
use slint::winit_030::winit::platform::wayland::WindowAttributesExtWayland;
use slint::winit_030::winit::platform::x11::WindowAttributesExtX11;
use zeroize::Zeroizing;

#[path = "wizard/auth.rs"]
mod auth;
#[path = "wizard/manager.rs"]
mod manager;
#[path = "wizard/setup.rs"]
mod setup;

slint::include_modules!();

#[derive(Clone, Parser)]
struct Options {
    backend: PathBuf,
    #[arg(long)]
    link: Option<String>,
    #[arg(long, hide = true, conflicts_with = "link")]
    read_link: bool,
    #[arg(long, hide = true, conflicts_with_all = ["link", "read_link"])]
    authenticate_job: Option<i32>,
    #[arg(long)]
    ca_file: Option<PathBuf>,
}

fn main() -> ExitCode {
    match run(Options::parse()) {
        Ok(status) => status,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run(mut options: Options) -> Result<ExitCode> {
    let app_id = match options.authenticate_job {
        Some(id) => format!("org.mobility_print.SignIn.Job{id}"),
        None => "org.mobility_print.Setup".into(),
    };
    slint::BackendSelector::new()
        .with_winit_window_attributes_hook(move |attributes| {
            let attributes = WindowAttributesExtWayland::with_name(attributes, &app_id, "");
            WindowAttributesExtX11::with_name(attributes, &app_id, "")
        })
        .renderer_name("software".into())
        .select()?;

    if let Some(id) = options.authenticate_job {
        return auth::run(options, id);
    }
    let link = if options.read_link {
        Some(read_setup_link()?)
    } else {
        options.link.take().map(Zeroizing::new)
    };
    setup::run(options, link)?;
    Ok(ExitCode::SUCCESS)
}

fn run_background<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    on_complete: impl FnOnce(Option<T>) + 'static,
) {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = sender.send(work());
    });
    let _ = slint::spawn_local(async move { on_complete(receiver.await.ok()) });
}

fn call_worker<T: DeserializeOwned>(options: &Options, mut request: Request) -> Result<T> {
    let encoded = serde_json::to_vec(&request);
    if let Request::Install { password, .. } = &mut request {
        zeroize::Zeroize::zeroize(password);
    }
    drop(request);
    let payload = Zeroizing::new(encoded?);
    let mut command = Command::new(&options.backend);
    command.arg("gui-worker");
    if let Some(ca_file) = options.ca_file.as_ref() {
        command.arg("--ca-file").arg(ca_file);
    }
    let mut worker = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Could not start the printer setup service.")?;
    let sent = worker.stdin.take().unwrap().write_all(&payload);
    let output = worker.wait_with_output()?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        let message = message.trim().trim_start_matches("Error: ");
        if message.is_empty() {
            bail!("The setup service could not complete the request.");
        }
        bail!("{message}");
    }
    sent?;
    serde_json::from_slice(&output.stdout).context("Could not read the printer setup response.")
}

fn read_setup_link() -> Result<Zeroizing<String>> {
    let mut link = Zeroizing::new(String::new());
    io::stdin()
        .lock()
        .take((MAX_SETUP_LINK + 1) as u64)
        .read_to_string(&mut link)?;
    ensure!(link.len() <= MAX_SETUP_LINK, "The setup link is too long.");
    Ok(link)
}
