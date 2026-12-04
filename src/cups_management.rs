use std::ffi::{CStr, CString, c_char, c_double, c_int, c_void};
use std::path::Path;
use std::process::{Command, Stdio};
use std::ptr::{self, NonNull};

use anyhow::{Context, Result, bail, ensure};
use mobility_print_linux::printer::display_name;
use mobility_print_linux::setup_protocol::{
    InstalledQueue, JobState, PrintJob, PrintStatus, PrinterOverview, QueueAction, QueueState,
};
use serde::{Deserialize, Serialize};
use url::Url;
use zeroize::Zeroizing;

use crate::ipp_job::{NAME, OPERATION, URI, cupsGetOption, ippAddString, ippDelete, ippNewRequest};

pub const SOCKET: &str = "/run/cups/cups.sock";
const CUPS_PRINTER_DISCOVERED: u32 = 0x01000000;
const IPP_OK_CONFLICTING: c_int = 0x0002;
const IPP_NOT_FOUND: c_int = 0x0406;
const IPP_PAUSE_PRINTER: c_int = 0x0010;
const IPP_RESUME_PRINTER: c_int = 0x0011;
const IPP_GET_JOB_ATTRIBUTES: c_int = 0x0009;
const IPP_TEXT: c_int = 0x41;
const IPP_KEYWORD: c_int = 0x44;
const CUPS_DELETE_PRINTER: c_int = 0x4004;
const CUPS_AUTHENTICATE_JOB: c_int = 0x400e;

#[derive(Serialize, Deserialize)]
pub struct AdminRequest {
    pub queue: String,
    pub action: QueueAction,
}

#[repr(C)]
struct Dest {
    name: *const c_char,
    instance: *const c_char,
    is_default: c_int,
    num_options: c_int,
    options: *mut c_void,
}

#[repr(C)]
struct Job {
    id: c_int,
    destination: *const c_char,
    title: *const c_char,
    user: *const c_char,
    format: *const c_char,
    state: c_int,
    size: c_int,
    priority: c_int,
    completed: libc::time_t,
    created: libc::time_t,
    processing: libc::time_t,
}

#[link(name = "cups")]
unsafe extern "C" {
    fn httpConnect2(
        host: *const c_char,
        port: c_int,
        addresses: *mut c_void,
        family: c_int,
        encryption: c_int,
        blocking: c_int,
        millis: c_int,
        cancel: *mut c_int,
    ) -> *mut c_void;
    fn httpClose(http: *mut c_void);
    fn httpSetTimeout(
        http: *mut c_void,
        seconds: c_double,
        callback: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
        data: *mut c_void,
    );
    fn cupsGetDests2(http: *mut c_void, dests: *mut *mut Dest) -> c_int;
    fn cupsGetNamedDest(
        http: *mut c_void,
        name: *const c_char,
        instance: *const c_char,
    ) -> *mut Dest;
    fn cupsFreeDests(count: c_int, dests: *mut Dest);
    fn cupsPrintFile2(
        http: *mut c_void,
        name: *const c_char,
        filename: *const c_char,
        title: *const c_char,
        num_options: c_int,
        options: *mut c_void,
    ) -> c_int;
    fn cupsGetJobs2(
        http: *mut c_void,
        jobs: *mut *mut Job,
        name: *const c_char,
        my_jobs: c_int,
        which_jobs: c_int,
    ) -> c_int;
    fn cupsFreeJobs(count: c_int, jobs: *mut Job);
    fn cupsCancelJob2(http: *mut c_void, name: *const c_char, id: c_int, purge: c_int) -> c_int;
    fn cupsDoRequest(
        http: *mut c_void,
        request: *mut c_void,
        resource: *const c_char,
    ) -> *mut c_void;
    fn cupsUser() -> *const c_char;
    fn cupsLastError() -> c_int;
    fn cupsLastErrorString() -> *const c_char;
    fn ippAddStrings(
        request: *mut c_void,
        group: c_int,
        tag: c_int,
        name: *const c_char,
        count: c_int,
        language: *const c_char,
        values: *const *const c_char,
    ) -> *mut c_void;
    fn ippFindAttribute(request: *mut c_void, name: *const c_char, tag: c_int) -> *mut c_void;
    fn ippContainsString(attribute: *mut c_void, value: *const c_char) -> c_int;
    fn ippGetInteger(attribute: *mut c_void, index: c_int) -> c_int;
    fn ippGetString(
        attribute: *mut c_void,
        index: c_int,
        language: *mut *const c_char,
    ) -> *const c_char;
}

pub fn overview() -> Result<PrinterOverview> {
    let cups = Connection::open()?;
    let queues = cups.queues()?;
    let jobs = cups.jobs_with_authentication(&queues)?;
    Ok(PrinterOverview { queues, jobs })
}

pub fn authentication_job(id: i32) -> Result<PrintJob> {
    let cups = Connection::open()?;
    cups.jobs_with_authentication(&cups.queues()?)?
        .into_iter()
        .find(|job| job.id == id && job.needs_password)
        .context("This print job is no longer waiting for sign-in.")
}

pub fn print_status(id: i32) -> Result<PrintStatus> {
    ensure!(id > 0, "Invalid print job.");
    Connection::open()?.print_status(id)
}

pub fn print_test_page(queue: &str) -> Result<i32> {
    validate_name(queue)?;
    let page = [
        c"/usr/share/cups/data/default-testpage.pdf",
        c"/usr/share/cups/data/testprint",
    ]
    .into_iter()
    .find(|file| file.to_str().is_ok_and(|path| Path::new(path).is_file()))
    .context("The CUPS test page is missing.")?;
    let cups = Connection::open()?;
    let name = CString::new(queue)?;
    let http = cups.0.as_ptr();
    let dest = NonNull::new(unsafe { cupsGetNamedDest(http, name.as_ptr(), ptr::null()) })
        .context("Could not find the printer in CUPS.")?;
    let id = unsafe {
        let options = dest.as_ref();
        let id = cupsPrintFile2(
            http,
            name.as_ptr(),
            page.as_ptr(),
            c"Mobility Print Test Page".as_ptr(),
            options.num_options,
            options.options,
        );
        cupsFreeDests(1, dest.as_ptr());
        id
    };
    ensure!(
        id > 0,
        "Could not submit the test page. {}",
        owned_text(unsafe { cupsLastErrorString() })
    );
    Ok(id)
}

pub fn held_jobs() -> Result<Vec<PrintJob>> {
    let cups = Connection::open()?;
    let jobs = cups.jobs()?;
    if jobs.iter().all(|job| job.state != JobState::Held) {
        return Ok(jobs);
    }
    Ok(cups.with_authentication(jobs, &cups.queues()?))
}

pub fn set_default(queue: &str) -> Result<()> {
    let queue = Connection::open()?.installed_queue(queue)?;
    let output = Command::new("/usr/bin/lpoptions")
        .args(["-h", SOCKET, "-d", &queue])
        .stdin(Stdio::null())
        .output()
        .context("Could not start lpoptions.")?;
    ensure!(
        output.status.success(),
        "Could not set the default printer. {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

pub fn cancel(id: i32) -> Result<()> {
    ensure!(id > 0, "Invalid print job.");
    let cups = Connection::open()?;
    let job = cups
        .jobs()?
        .into_iter()
        .find(|job| job.id == id)
        .context("This print job is no longer active.")?;
    let name = CString::new(job.queue)?;
    let status = unsafe { cupsCancelJob2(cups.0.as_ptr(), name.as_ptr(), id, 0) };
    check_status(status, "Could not cancel the job")
}

pub fn authenticate(id: i32, username: &str, password: &str) -> Result<()> {
    ensure!(id > 0, "Invalid print job.");
    ensure!(
        !username.trim().is_empty() && !password.is_empty(),
        "Enter your printing username and password."
    );
    ensure!(
        username.len() <= 1023 && password.len() <= 1023,
        "The sign-in details are too long."
    );
    let cups = Connection::open()?;
    let job = cups
        .jobs()?
        .into_iter()
        .find(|job| job.id == id)
        .context("This print job is no longer active.")?;
    ensure!(
        job.state == JobState::Held && cups.held_for_authentication(id)?,
        "This print job is no longer waiting for sign-in."
    );
    ensure!(
        cups.queues()?
            .iter()
            .any(|queue| queue.name == job.queue && queue.accepts_password),
        "This printer uses a different sign-in method."
    );
    let username = CString::new(username)?;
    let password = Zeroizing::new(CString::new(password)?.into_bytes_with_nul());
    let credentials = [username.as_ptr(), password.as_ptr().cast()];
    let request = job_request(CUPS_AUTHENTICATE_JOB, id)?;
    let attribute = unsafe {
        ippAddStrings(
            request.as_ptr(),
            OPERATION,
            IPP_TEXT,
            c"auth-info".as_ptr(),
            2,
            ptr::null(),
            credentials.as_ptr(),
        )
    };
    if attribute.is_null() {
        unsafe { ippDelete(request.as_ptr()) };
        bail!("Could not prepare the print job sign-in.");
    }
    let response = cups.send_job_request(request, "Could not release the print job")?;
    unsafe { ippDelete(response.as_ptr()) };
    Ok(())
}

fn job_request(operation: c_int, id: i32) -> Result<NonNull<c_void>> {
    let uri = CString::new(format!("ipp://localhost/jobs/{id}"))?;
    let request = NonNull::new(unsafe { ippNewRequest(operation) })
        .context("Could not prepare the print job request.")?;
    unsafe {
        ippAddString(
            request.as_ptr(),
            OPERATION,
            URI,
            c"job-uri".as_ptr(),
            ptr::null(),
            uri.as_ptr(),
        );
        ippAddString(
            request.as_ptr(),
            OPERATION,
            NAME,
            c"requesting-user-name".as_ptr(),
            ptr::null(),
            cupsUser(),
        );
    }
    Ok(request)
}

pub fn manage(request: AdminRequest) -> Result<()> {
    let cups = Connection::open()?;
    let queue = cups.installed_queue(&request.queue)?;
    let operation = match request.action {
        QueueAction::Pause => IPP_PAUSE_PRINTER,
        QueueAction::Resume => IPP_RESUME_PRINTER,
        QueueAction::Remove => CUPS_DELETE_PRINTER,
        QueueAction::SetDefault => bail!("Set the default printer from your own account."),
    };
    let mut uri = Url::parse("ipp://localhost/printers")?;
    uri.path_segments_mut()
        .expect("IPP URL has a path")
        .push(&queue);
    let value = CString::new(uri.as_str())?;
    let message = NonNull::new(unsafe { ippNewRequest(operation) })
        .context("Could not prepare the printer operation.")?;
    unsafe {
        let request = message.as_ptr();
        ippAddString(
            request,
            OPERATION,
            URI,
            c"printer-uri".as_ptr(),
            ptr::null(),
            value.as_ptr(),
        );
        ippAddString(
            request,
            OPERATION,
            NAME,
            c"requesting-user-name".as_ptr(),
            ptr::null(),
            cupsUser(),
        );
        // CUPS takes ownership of the request.
        ippDelete(cupsDoRequest(cups.0.as_ptr(), request, c"/admin/".as_ptr()));
    }
    check_status(unsafe { cupsLastError() }, "Could not update the printer")
}

pub fn validate_name(name: &str) -> Result<()> {
    ensure!(
        (1..=127).contains(&name.len())
            && !matches!(name, "." | "..")
            && !name
                .chars()
                .any(|ch| ch.is_control() || matches!(ch, ' ' | '/' | '#')),
        "Invalid CUPS queue name."
    );
    Ok(())
}

struct Connection(NonNull<c_void>);

impl Drop for Connection {
    fn drop(&mut self) {
        unsafe { httpClose(self.0.as_ptr()) };
    }
}

impl Connection {
    fn jobs_with_authentication(&self, queues: &[InstalledQueue]) -> Result<Vec<PrintJob>> {
        Ok(self.with_authentication(self.jobs()?, queues))
    }

    fn with_authentication(
        &self,
        mut jobs: Vec<PrintJob>,
        queues: &[InstalledQueue],
    ) -> Vec<PrintJob> {
        for job in &mut jobs {
            if job.state == JobState::Held
                && queues
                    .iter()
                    .any(|queue| queue.name == job.queue && queue.accepts_password)
            {
                job.needs_password = self.held_for_authentication(job.id).unwrap_or(false);
            }
        }
        jobs
    }

    fn open() -> Result<Self> {
        let socket = CString::new(SOCKET)?;
        let handle = unsafe {
            httpConnect2(
                socket.as_ptr(),
                0,
                ptr::null_mut(),
                libc::AF_UNSPEC,
                0,
                1,
                2000,
                ptr::null_mut(),
            )
        };
        let handle = NonNull::new(handle)
            .context("CUPS is unavailable. Start the print service and try again.")?;
        unsafe { httpSetTimeout(handle.as_ptr(), 5.0, None, ptr::null_mut()) };
        Ok(Self(handle))
    }

    fn installed_queue(&self, name: &str) -> Result<String> {
        validate_name(name)?;
        self.queues()?
            .into_iter()
            .find(|queue| queue.name == name)
            .map(|queue| queue.name)
            .context("This printer is no longer installed.")
    }

    fn send_job_request(&self, request: NonNull<c_void>, message: &str) -> Result<NonNull<c_void>> {
        // CUPS owns the request after the call.
        let response =
            unsafe { cupsDoRequest(self.0.as_ptr(), request.as_ptr(), c"/jobs/".as_ptr()) };
        if let Err(error) = check_status(unsafe { cupsLastError() }, message) {
            unsafe { ippDelete(response) };
            return Err(error);
        }
        NonNull::new(response).with_context(|| message.to_owned())
    }

    fn held_for_authentication(&self, id: i32) -> Result<bool> {
        Ok(self.print_status(id)? == PrintStatus::NeedsPassword)
    }

    fn print_status(&self, id: i32) -> Result<PrintStatus> {
        let request = job_request(IPP_GET_JOB_ATTRIBUTES, id)?;
        let attributes = [
            c"job-originating-user-name".as_ptr(),
            c"job-state".as_ptr(),
            c"job-hold-until".as_ptr(),
            c"job-state-reasons".as_ptr(),
        ];
        unsafe {
            ippAddStrings(
                request.as_ptr(),
                OPERATION,
                IPP_KEYWORD,
                c"requested-attributes".as_ptr(),
                attributes.len() as c_int,
                ptr::null(),
                attributes.as_ptr(),
            );
        }
        let response = self.send_job_request(request, "Could not read the print job")?;
        let (owner, state, needs_password, completed_with_errors) = unsafe {
            let owner =
                ippFindAttribute(response.as_ptr(), c"job-originating-user-name".as_ptr(), 0);
            let owner = owned_text(ippGetString(owner, 0, ptr::null_mut()));
            let state = ippGetInteger(
                ippFindAttribute(response.as_ptr(), c"job-state".as_ptr(), 0),
                0,
            );
            let hold = ippFindAttribute(response.as_ptr(), c"job-hold-until".as_ptr(), 0);
            let needs_password =
                !hold.is_null() && ippContainsString(hold, c"auth-info-required".as_ptr()) != 0;
            let reasons = ippFindAttribute(response.as_ptr(), c"job-state-reasons".as_ptr(), 0);
            let completed_with_errors = !reasons.is_null()
                && ippContainsString(reasons, c"job-completed-with-errors".as_ptr()) != 0;
            ippDelete(response.as_ptr());
            (owner, state, needs_password, completed_with_errors)
        };
        let user = owned_text(unsafe { cupsUser() });
        ensure!(
            owner.eq_ignore_ascii_case(&user) && !owner.is_empty(),
            "This print job does not belong to your account."
        );
        match state {
            3 => Ok(PrintStatus::Queued),
            4 if needs_password => Ok(PrintStatus::NeedsPassword),
            4 | 6 => Ok(PrintStatus::Held),
            5 => Ok(PrintStatus::Sending),
            7 => Ok(PrintStatus::Canceled),
            8 => Ok(PrintStatus::Failed),
            9 if completed_with_errors => Ok(PrintStatus::Failed),
            9 => Ok(PrintStatus::Sent),
            _ => bail!("CUPS did not provide the print job status."),
        }
    }

    fn queues(&self) -> Result<Vec<InstalledQueue>> {
        let mut dests = ptr::null_mut();
        let count = unsafe { cupsGetDests2(self.0.as_ptr(), &mut dests) };
        let status = unsafe { cupsLastError() };
        if count <= 0 {
            if status != IPP_NOT_FOUND {
                check_status(status, "Could not list installed printers")?;
            }
            return Ok(Vec::new());
        }
        let mut queues = Vec::new();
        // CUPS owns the option strings until cupsFreeDests.
        for dest in unsafe { std::slice::from_raw_parts(dests, count as usize) } {
            if !dest.instance.is_null() || dest.printer_type() & CUPS_PRINTER_DISCOVERED != 0 {
                continue;
            }
            let name = owned_text(dest.name);
            if validate_name(&name).is_err() {
                continue;
            }
            let description = display_name(&dest.option(c"printer-info"));
            queues.push(InstalledQueue {
                description: if description.trim().is_empty() {
                    name.clone()
                } else {
                    description
                },
                name,
                state: match dest.option(c"printer-state").as_str() {
                    "3" => QueueState::Ready,
                    "4" => QueueState::Printing,
                    "5" => QueueState::Paused,
                    _ => QueueState::Unknown,
                },
                is_default: dest.is_default != 0,
                accepting_jobs: dest.option(c"printer-is-accepting-jobs") != "false",
                accepts_password: dest.option(c"auth-info-required") == "username,password",
            });
        }
        unsafe { cupsFreeDests(count, dests) };
        queues.sort_by_cached_key(|queue| queue.description.to_lowercase());
        Ok(queues)
    }

    fn jobs(&self) -> Result<Vec<PrintJob>> {
        let mut jobs = ptr::null_mut();
        // My jobs only, with CUPS_WHICHJOBS_ACTIVE.
        let count = unsafe { cupsGetJobs2(self.0.as_ptr(), &mut jobs, ptr::null(), 1, 0) };
        let status = unsafe { cupsLastError() };
        if count <= 0 {
            check_status(status, "Could not list print jobs")?;
            return Ok(Vec::new());
        }
        let active = unsafe { std::slice::from_raw_parts(jobs, count as usize) };
        let result = active
            .iter()
            .filter_map(|job| {
                let state = match job.state {
                    3 => JobState::Pending,
                    4 => JobState::Held,
                    5 => JobState::Printing,
                    6 => JobState::Stopped,
                    _ => return None,
                };
                Some(PrintJob {
                    id: job.id,
                    queue: owned_text(job.destination),
                    title: display_name(&owned_text(job.title)),
                    state,
                    needs_password: false,
                })
            })
            .collect();
        unsafe { cupsFreeJobs(count, jobs) };
        Ok(result)
    }
}

impl Dest {
    fn option(&self, name: &CStr) -> String {
        owned_text(unsafe { cupsGetOption(name.as_ptr(), self.num_options, self.options) })
    }

    fn printer_type(&self) -> u32 {
        self.option(c"printer-type").parse().unwrap_or_default()
    }
}

fn owned_text(value: *const c_char) -> String {
    if value.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(value) }
            .to_string_lossy()
            .into_owned()
    }
}

fn check_status(status: c_int, context: &str) -> Result<()> {
    ensure!(
        (0..=IPP_OK_CONFLICTING).contains(&status),
        "{context}. {}",
        owned_text(unsafe { cupsLastErrorString() })
    );
    Ok(())
}
