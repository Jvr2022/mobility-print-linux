use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::cups;
use crate::cups_management::{self, AdminRequest};
use crate::enrollment::validate_token;
use mobility_print_linux::cloud_queue::CloudQueue;
use mobility_print_linux::printer::{Printer, ipp_uri};
use mobility_print_linux::setup_protocol::{InstallResult, QueueAction};

pub const APP: &str = "/usr/bin/mobility-print";
const BACKEND: &str = "/usr/lib/cups/backend/mobility";
const STATE_DIR: &str = "/var/lib/mobility-print";
const MAX_REQUEST: u64 = 512 * 1024;
pub const MAX_QUEUES: usize = 20;

#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct SetupRequest {
    pub name: String,
    pub public_uri: String,
    pub queue: String,
    pub token: Option<String>,
    #[serde(default)]
    #[zeroize(skip)]
    pub cloud: Option<CloudQueue>,
}

#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
struct Enrollment {
    owner: String,
    uri: String,
    #[serde(default)]
    token: String,
    #[serde(default)]
    #[zeroize(skip)]
    cloud: Option<CloudQueue>,
}

pub fn provision(batch: bool) -> Result<()> {
    ensure!(
        unsafe { libc::geteuid() } == 0,
        "Local administrator permission is required."
    );
    if !batch {
        return install(read_json(io::stdin().lock())?);
    }
    let requests: Vec<SetupRequest> = read_json(io::stdin().lock())?;
    ensure!(
        (1..=MAX_QUEUES).contains(&requests.len()),
        "Too many printers selected."
    );
    let results: Vec<_> = requests
        .into_iter()
        .map(|request| {
            let name = request.name.clone();
            let queue = request.queue.clone();
            let error = install(request).err().map(|error| error.to_string());
            InstallResult { name, queue, error }
        })
        .collect();
    serde_json::to_writer(io::stdout().lock(), &results)?;
    Ok(())
}

pub fn manage_queue() -> Result<()> {
    ensure!(
        unsafe { libc::geteuid() } == 0,
        "Local administrator permission is required."
    );
    let request: AdminRequest = read_json(io::stdin().lock())?;
    cups_management::validate_name(&request.queue)?;
    let directory = Path::new(STATE_DIR);
    let _lock = lock_setup(directory)?;
    let enrollment = if matches!(request.action, QueueAction::Remove)
        && cups::validate_queue(&request.queue).is_ok()
        && device_matches(
            &request.queue,
            &format!("mobility://localhost/{}", request.queue),
            Some(cups_management::SOCKET),
        )? {
        Some(directory.join(&request.queue))
    } else {
        None
    };
    cups_management::manage(request)?;
    if let Some(path) = enrollment
        && let Err(error) = fs::remove_file(path)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error)
            .context("The printer was removed, but its saved sign-in could not be cleared.");
    }
    Ok(())
}

fn install(request: SetupRequest) -> Result<()> {
    cups::validate_queue(&request.queue)?;
    ensure!(
        !request.name.trim().is_empty() && !request.name.chars().any(char::is_control),
        "Invalid printer name."
    );
    if let Some(cloud) = &request.cloud {
        return install_cloud(&request, cloud);
    }
    let uri = ipp_uri(&request.public_uri)?;
    let printer = Printer {
        name: request.name.clone(),
        uri,
        authentication: false,
        cloud: None,
    };
    let queue = &request.queue;
    let directory = Path::new(STATE_DIR);
    let _lock = lock_setup(directory)?;
    let exists = cups::queue_exists(queue)?;
    let Some(token) = &request.token else {
        if exists {
            ensure!(
                device_matches(queue, printer.uri.as_str(), None)?,
                "This queue belongs to another printer."
            );
            return Ok(());
        }
        return cups::install(&printer, queue, None);
    };
    ensure!(
        Path::new(BACKEND).is_file(),
        "Install the Mobility Print package first."
    );
    validate_token(&printer.uri, token)?;
    let owner = local_user()?;
    let file = directory.join(queue);
    let enrollment = Enrollment {
        owner: owner.clone(),
        uri: printer.uri.as_str().into(),
        token: token.clone(),
        cloud: None,
    };

    let mut pending = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(pending.as_file_mut(), &enrollment)?;
    pending.as_file_mut().flush()?;
    pending.as_file().sync_all()?;
    if exists {
        let previous: Enrollment =
            read_json(fs::File::open(&file).context("This printer queue already exists.")?)?;
        ensure!(
            previous.owner == owner && previous.uri == printer.uri.as_str(),
            "This queue belongs to another printer or user."
        );
        ensure!(
            device_matches(queue, &format!("mobility://localhost/{queue}"), None)?,
            "The existing queue uses a different printing service."
        );
        pending.persist(&file).map_err(|error| error.error)?;
        return Ok(());
    }

    // Write the private enrollment first. A disabled queue can then be created
    // with the public IPP capabilities and switched to the private backend.
    pending.persist(&file).map_err(|error| error.error)?;
    let device_uri = format!("mobility://localhost/{queue}");
    if let Err(error) = cups::install(&printer, queue, Some(&owner)) {
        if cups::queue_exists(queue).unwrap_or(false) {
            let _ = cups::remove(queue);
        }
        let _ = fs::remove_file(&file);
        return Err(error);
    }
    if let Err(error) = cups::set_backend(queue, &device_uri) {
        let _ = cups::remove(queue);
        let _ = fs::remove_file(&file);
        return Err(error);
    }
    Ok(())
}

fn install_cloud(request: &SetupRequest, cloud: &CloudQueue) -> Result<()> {
    ensure!(
        Path::new(BACKEND).is_file(),
        "Install the Mobility Print package first."
    );
    let uri = cloud
        .printer_uri(&request.name)
        .context("Invalid Cloud Print printer.")?;
    ensure!(
        uri.as_str() == request.public_uri,
        "Invalid Cloud Print queue address."
    );
    let directory = Path::new(STATE_DIR);
    let _lock = lock_setup(directory)?;
    let owner = local_user()?;
    let queue = &request.queue;
    let file = directory.join(queue);
    let exists = cups::queue_exists(queue)?;
    if exists {
        let previous: Enrollment =
            read_json(fs::File::open(&file).context("This queue already exists.")?)?;
        ensure!(
            previous.owner == owner
                && previous.uri == uri.as_str()
                && previous.cloud.is_some()
                && device_matches(queue, &format!("mobility://localhost/{queue}"), None)?,
            "This queue belongs to another printer or user."
        );
    }
    let enrollment = Enrollment {
        owner: owner.clone(),
        uri: uri.as_str().into(),
        token: String::new(),
        cloud: Some(cloud.clone()),
    };
    let mut pending = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(pending.as_file_mut(), &enrollment)?;
    pending.as_file_mut().sync_all()?;
    if exists {
        cups::install_cloud(&request.name, queue, &owner, cloud)?;
        pending.persist(&file).map_err(|error| error.error)?;
        return Ok(());
    }

    pending.persist(&file).map_err(|error| error.error)?;
    if let Err(error) = cups::install_cloud(&request.name, queue, &owner, cloud) {
        if cups::queue_exists(queue).unwrap_or(false) {
            let _ = cups::remove(queue);
        }
        let _ = fs::remove_file(&file);
        return Err(error);
    }
    Ok(())
}

fn device_matches(queue: &str, uri: &str, server: Option<&str>) -> Result<bool> {
    let mut command = Command::new("/usr/bin/lpstat");
    if let Some(server) = server {
        command.args(["-h", server]);
    }
    let output = command.args(["-v", queue]).env("LC_ALL", "C").output()?;
    Ok(output.status.success()
        && String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .ends_with(&format!(": {uri}")))
}

fn lock_setup(directory: &Path) -> Result<File> {
    match DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let metadata = directory.symlink_metadata()?;
    ensure!(
        metadata.is_dir() && metadata.uid() == 0 && metadata.mode() & 0o077 == 0,
        "The print token directory has unsafe permissions."
    );
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(directory.join(".setup.lock"))?;
    lock.lock()?;
    Ok(lock)
}

fn local_user() -> Result<String> {
    let uid = std::env::var("PKEXEC_UID")
        .or_else(|_| std::env::var("SUDO_UID"))
        .context("Open Mobility Print from your apps menu as a regular user.")?;
    let uid: u32 = uid.parse().context("Invalid local user.")?;
    ensure!(uid != 0, "Sign in as a regular local user.");
    let output = Command::new("/usr/bin/getent")
        .args(["passwd", &uid.to_string()])
        .output()?;
    ensure!(
        output.status.success(),
        "The local user account could not be found."
    );
    let text = std::str::from_utf8(&output.stdout)?;
    let (user, _) = text.split_once(':').context("Invalid local user.")?;
    ensure!(
        !user.is_empty()
            && user
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-' | b'.')),
        "Invalid local user."
    );
    Ok(user.to_owned())
}

fn read_json<T: serde::de::DeserializeOwned>(reader: impl Read) -> Result<T> {
    let mut buffer = Zeroizing::new(Vec::new());
    reader.take(MAX_REQUEST + 1).read_to_end(&mut buffer)?;
    ensure!(
        buffer.len() as u64 <= MAX_REQUEST,
        "The printer setup data is too large."
    );
    serde_json::from_slice(&buffer)
        .ok()
        .context("Invalid printer setup data.")
}

pub fn run() -> i32 {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.is_empty() {
        return 0;
    }
    match send_job(&args) {
        Ok(code) => code,
        Err(error) if error.is::<crate::cloud::JobAuthenticationRequired>() => {
            eprintln!("ATTR: auth-info-required=username,password");
            eprintln!("ERROR: {error}");
            2 // CUPS_BACKEND_AUTH_REQUIRED
        }
        Err(error) => {
            eprintln!("ERROR: {error}");
            3 // CUPS_BACKEND_HOLD
        }
    }
}

fn send_job(args: &[std::ffi::OsString]) -> Result<i32> {
    ensure!(args.len() == 5 || args.len() == 6, "Invalid print job.");
    let device_uri =
        std::env::var("DEVICE_URI").context("The printer queue address is missing.")?;
    let queue = device_uri
        .strip_prefix("mobility://localhost/")
        .context("Invalid printer queue.")?;
    cups::validate_queue(queue)?;
    let enrollment: Enrollment = read_json(
        fs::File::open(Path::new(STATE_DIR).join(queue))
            .context("Open Mobility Print and add the printer again.")?,
    )?;
    ensure!(
        args[1] == enrollment.owner.as_str(),
        "This queue is reserved for the local account that set it up."
    );
    if let Some(cloud) = &enrollment.cloud {
        let uri = url::Url::parse(&enrollment.uri)?;
        crate::cloud::submit(
            cloud,
            &mobility_print_linux::printer::printer_name(&uri),
            args,
        )?;
        return Ok(0);
    }
    validate_token(&ipp_uri(&enrollment.uri)?, &enrollment.token)?;

    crate::ipp_job::submit(&ipp_uri(&enrollment.token)?, args)?;
    Ok(0)
}
