use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::OpenOptions;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use mobility_print_linux::setup_protocol::SIGN_IN_DISMISSED;

use crate::{cups_management, wizard};

pub fn watch() -> Result<()> {
    ensure!(
        unsafe { libc::geteuid() } != 0,
        "Start print sign-in from your desktop session."
    );
    ensure!(
        env::var_os("WAYLAND_DISPLAY").is_some() || env::var_os("DISPLAY").is_some(),
        "Waiting for a graphical session."
    );
    let runtime =
        env::var_os("XDG_RUNTIME_DIR").context("The desktop runtime directory is unavailable.")?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .mode(0o600)
        .write(true)
        .open(PathBuf::from(runtime).join("mobility-print-auth.lock"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::WouldBlock {
            return Ok(());
        }
        return Err(error.into());
    }

    let mut prompt: Option<(i32, Child)> = None;
    let mut dismissed = HashSet::new();
    let mut retry_at = HashMap::new();
    loop {
        if let Some((id, child)) = &mut prompt
            && let Some(status) = child.try_wait()?
        {
            if status.code() == Some(i32::from(SIGN_IN_DISMISSED)) {
                dismissed.insert(*id);
            } else {
                // A password submission releases the job locally. Give the
                // backend time to return a fresh auth hold if it was rejected.
                let seconds = if status.success() { 2 } else { 10 };
                retry_at.insert(*id, Instant::now() + Duration::from_secs(seconds));
            }
            prompt = None;
        }

        if let Ok(mut jobs) = cups_management::held_jobs() {
            if let Some((id, _)) = &prompt
                && !jobs.iter().any(|job| job.id == *id)
            {
                // The window can still show the final status after the job
                // leaves the active queue. Reap it after the user closes it.
                let (_, mut child) = prompt.take().unwrap();
                thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            dismissed.retain(|id| jobs.iter().any(|job| job.id == *id));
            retry_at.retain(|id, _| jobs.iter().any(|job| job.id == *id));
            jobs.sort_by_key(|job| job.id);
            if prompt.is_none()
                && let Some(job) = jobs.into_iter().find(|job| {
                    job.needs_password
                        && !dismissed.contains(&job.id)
                        && retry_at
                            .get(&job.id)
                            .is_none_or(|time| Instant::now() >= *time)
                        && is_mobility_queue(&job.queue)
                })
            {
                match wizard::sign_in_prompt(job.id) {
                    Ok(child) => prompt = Some((job.id, child)),
                    Err(error) => {
                        eprintln!("{error}");
                        retry_at.insert(job.id, Instant::now() + Duration::from_secs(10));
                    }
                }
            }
        }
        thread::sleep(Duration::from_secs(1));
    }
}

fn is_mobility_queue(queue: &str) -> bool {
    if crate::cups::validate_queue(queue).is_err() {
        return false;
    }
    Command::new("/usr/bin/lpstat")
        .args(["-h", cups_management::SOCKET, "-v", queue])
        .env("LC_ALL", "C")
        .output()
        .is_ok_and(|output| {
            output.status.success()
                && String::from_utf8_lossy(&output.stdout)
                    .trim_end()
                    .ends_with(&format!(": mobility://localhost/{queue}"))
        })
}
