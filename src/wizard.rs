use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use anyhow::{Context, Result, bail, ensure};
use zeroize::Zeroizing;

use crate::backend::{self, APP, SetupRequest};
use crate::cups_management::{self, AdminRequest};
use crate::discovery;
use crate::enrollment;
use mobility_print_linux::printer::{Printer, display_name, ipp_uri, queue_name};
use mobility_print_linux::setup_protocol::{InstallResult, MAX_SETUP_LINK, QueueAction, Request};

const UI: &str = "/usr/lib/mobility-print-linux/wizard";

pub fn run(link: Option<String>, ca_file: Option<PathBuf>) -> Result<()> {
    let mut command = desktop_wizard()?;
    if let Some(path) = ca_file {
        command.arg("--ca-file").arg(path);
    }
    if let Some(link) = &link {
        ensure!(link.len() <= MAX_SETUP_LINK, "The setup link is too long.");
        command.arg("--read-link").stdin(Stdio::piped());
    }
    let mut child = command.spawn().context(
        "Could not start the desktop wizard. Install the package or build both binaries.",
    )?;
    if let Some(link) = link {
        let link = Zeroizing::new(link);
        child
            .stdin
            .take()
            .context("Could not open the setup link.")?
            .write_all(link.as_bytes())?;
        return Ok(());
    }
    let status = child.wait()?;
    ensure!(status.success(), "The desktop wizard exited with {status}.");
    Ok(())
}

fn desktop_wizard() -> Result<Command> {
    let packaged = Path::new(UI);
    let executable = std::env::current_exe()?;
    let sibling = executable.with_file_name("mobility-print-wizard");
    let wizard = if packaged.is_file() {
        packaged
    } else {
        &sibling
    };
    let mut command = Command::new(wizard);
    command.arg(executable);
    Ok(command)
}

pub fn sign_in_prompt(id: i32) -> Result<Child> {
    desktop_wizard()?
        .args(["--authenticate-job", &id.to_string()])
        .stdin(Stdio::null())
        .spawn()
        .context("Could not open the print sign-in window.")
}

pub fn worker(ca_file: Option<&Path>) -> Result<()> {
    let mut input = Zeroizing::new(Vec::new());
    io::stdin().lock().take(524_289).read_to_end(&mut input)?;
    ensure!(input.len() <= 524_288, "The setup request is too large.");
    match serde_json::from_slice::<Request>(&input)
        .ok()
        .context("Invalid setup request.")?
    {
        Request::Discover { address } => {
            let mut printers = discover(address.trim(), ca_file)?;
            printers.sort_by(|left, right| {
                left.name
                    .to_lowercase()
                    .cmp(&right.name.to_lowercase())
                    .then_with(|| left.uri.cmp(&right.uri))
            });
            printers.dedup_by(|left, right| left.uri == right.uri);
            for printer in &mut printers {
                printer.name = display_name(&printer.name);
            }
            serde_json::to_writer(io::stdout().lock(), &printers)?;
        }
        Request::Install {
            printers,
            username,
            password,
        } => {
            let password = Zeroizing::new(password);
            let result = install(printers, &username, &password, ca_file)?;
            serde_json::to_writer(io::stdout().lock(), &result)?;
        }
        Request::TestPage { queue } => {
            serde_json::to_writer(
                io::stdout().lock(),
                &cups_management::print_test_page(&queue)?,
            )?;
        }
        Request::PrinterOverview => {
            serde_json::to_writer(io::stdout().lock(), &cups_management::overview()?)?;
        }
        Request::ManageQueue { queue, operation } => {
            if matches!(operation, QueueAction::SetDefault) {
                cups_management::set_default(&queue)?;
            } else {
                manage_queue(AdminRequest {
                    queue,
                    action: operation,
                })?;
            }
            serde_json::to_writer(io::stdout().lock(), &cups_management::overview()?)?;
        }
        Request::CancelJob { id } => {
            cups_management::cancel(id)?;
            serde_json::to_writer(io::stdout().lock(), &cups_management::overview()?)?;
        }
        Request::AuthenticationJob { id } => {
            serde_json::to_writer(
                io::stdout().lock(),
                &cups_management::authentication_job(id)?,
            )?;
        }
        Request::AuthenticateJob {
            id,
            username,
            password,
        } => {
            cups_management::authenticate(id, username.trim(), &password)?;
            drop(password);
            serde_json::to_writer(io::stdout().lock(), &true)?;
        }
        Request::PrintJobStatus { id } => {
            serde_json::to_writer(io::stdout().lock(), &cups_management::print_status(id)?)?;
        }
    }
    Ok(())
}

fn manage_queue(request: AdminRequest) -> Result<()> {
    cups_management::validate_name(&request.queue)?;
    let mut child = Command::new("/usr/bin/pkexec")
        .args(["--disable-internal-agent", APP, "manage-queue"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Could not request administrator permission.")?;
    let sent = serde_json::to_writer(child.stdin.take().unwrap(), &request);
    let output = child.wait_with_output()?;
    match output.status.code() {
        Some(0) => Ok(sent?),
        Some(126) => bail!("The printer change was canceled."),
        Some(127) => bail!("Administrator permission is required to change this printer."),
        _ => {
            let message = String::from_utf8_lossy(&output.stderr);
            bail!("{}", message.trim().trim_start_matches("Error: "));
        }
    }
}

fn install(
    printers: Vec<Printer>,
    username: &str,
    password: &str,
    ca_file: Option<&Path>,
) -> Result<Vec<InstallResult>> {
    ensure!(
        (1..=backend::MAX_QUEUES).contains(&printers.len()),
        "Select between 1 and {} printers.",
        backend::MAX_QUEUES
    );
    let origin = printers[0].uri.authority();
    ensure!(
        printers
            .iter()
            .all(|printer| printer.uri.authority() == origin
                && printer.uri.scheme() == printers[0].uri.scheme()),
        "Install printers from one server at a time."
    );
    ensure!(
        Path::new(APP).is_file(),
        "Install the Mobility Print package before adding printers."
    );
    let mut requests = Vec::new();
    for printer in printers {
        let token = if let Some(cloud) = &printer.cloud {
            ensure!(
                cloud.printer_uri(&printer.name).as_ref() == Some(&printer.uri),
                "Invalid Cloud Print printer."
            );
            None
        } else if printer.authentication {
            ipp_uri(printer.uri.as_str())?;
            Some(enrollment::sign_in(
                &printer,
                username.trim(),
                password,
                ca_file,
            )?)
        } else {
            ipp_uri(printer.uri.as_str())?;
            None
        };
        requests.push(SetupRequest {
            queue: queue_name(&printer.name),
            name: printer.name,
            public_uri: printer.uri.as_str().into(),
            token: token.as_ref().map(|secret| secret.to_string()),
            cloud: printer.cloud,
        });
    }

    let mut child = Command::new("/usr/bin/pkexec")
        .args(["--disable-internal-agent", APP, "register-batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Could not request permission to add the printers.")?;
    let sent = serde_json::to_writer(child.stdin.take().unwrap(), &requests);
    let output = child.wait_with_output()?;
    match output.status.code() {
        Some(0) => {
            sent?;
            serde_json::from_slice(&output.stdout)
                .context("Could not read the printer installation results.")
        }
        Some(126) => bail!("Installation was canceled. Select Install Printers to try again."),
        Some(127) => {
            bail!("Permission was denied. Ask this computer’s administrator to add the printers.")
        }
        _ => bail!(
            "Could not install the printers. {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    }
}

fn discover(address: &str, ca_file: Option<&Path>) -> Result<Vec<Printer>> {
    if address.is_empty() {
        return discovery::local(5);
    }
    match discovery::wizard_link(address)? {
        discovery::WizardLink::Local => discovery::local(5),
        discovery::WizardLink::Cloud(invitation) => crate::cloud::discover(invitation),
        discovery::WizardLink::Server(url) => {
            if url.scheme() == "http" && url.port() == Some(9163) {
                let mut secure = url.clone();
                secure
                    .set_scheme("https")
                    .expect("HTTP can be upgraded to HTTPS");
                secure.set_port(Some(9164)).expect("HTTPS accepts a port");
                if let Ok(printers) = discovery::list_server(secure, ca_file, 5) {
                    return Ok(printers);
                }
            }
            discovery::list_server(url, ca_file, 8)
        }
    }
}
