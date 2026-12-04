use std::ffi::{CString, c_char, c_int, c_void};
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::process::{Command, Stdio};
use std::ptr;

use anyhow::{Context, Result, bail, ensure};
use url::Url;
use zeroize::Zeroizing;

const IPP_PRINT_JOB: c_int = 0x0002;
pub(crate) const OPERATION: c_int = 0x01;
const JOB: c_int = 0x02;
pub(crate) const NAME: c_int = 0x42;
pub(crate) const URI: c_int = 0x45;
const MIME: c_int = 0x49;
const IPP_DATA: c_int = 3;

#[link(name = "cups")]
unsafe extern "C" {
    pub(crate) fn ippNewRequest(operation: c_int) -> *mut c_void;
    pub(crate) fn ippDelete(request: *mut c_void);
    pub(crate) fn ippAddString(
        request: *mut c_void,
        group: c_int,
        tag: c_int,
        name: *const c_char,
        language: *const c_char,
        value: *const c_char,
    ) -> *mut c_void;
    fn ippWriteFile(fd: c_int, request: *mut c_void) -> c_int;
    fn cupsParseOptions(input: *const c_char, count: c_int, options: *mut *mut c_void) -> c_int;
    fn cupsAddOption(
        name: *const c_char,
        value: *const c_char,
        count: c_int,
        options: *mut *mut c_void,
    ) -> c_int;
    fn cupsEncodeOptions2(request: *mut c_void, count: c_int, options: *mut c_void, group: c_int);
    fn cupsFreeOptions(count: c_int, options: *mut c_void);
}

struct Request(*mut c_void);

impl Drop for Request {
    fn drop(&mut self) {
        unsafe { ippDelete(self.0) };
    }
}

impl Request {
    fn new(
        uri: &Url,
        user: &str,
        title: &str,
        format: &str,
        copies: &str,
        options: &str,
    ) -> Result<Self> {
        let request = Self(unsafe { ippNewRequest(IPP_PRINT_JOB) });
        ensure!(!request.0.is_null(), "Could not prepare the print job.");
        for (name, tag, value) in [
            (c"printer-uri", URI, uri.as_str()),
            (c"requesting-user-name", NAME, user),
            (c"job-name", NAME, title),
            (c"document-format", MIME, format),
        ] {
            let value = Zeroizing::new(CString::new(value)?.into_bytes_with_nul());
            let attr = unsafe {
                ippAddString(
                    request.0,
                    OPERATION,
                    tag,
                    name.as_ptr(),
                    ptr::null(),
                    value.as_ptr().cast(),
                )
            };
            ensure!(!attr.is_null(), "Invalid print settings.");
        }

        let options = CString::new(options)?;
        let copies = CString::new(copies)?;
        // CUPS supplies a PPD option string. Let libcups translate supported
        // values such as media, duplex and color into typed IPP attributes.
        unsafe {
            let mut parsed = ptr::null_mut();
            let count = cupsParseOptions(options.as_ptr(), 0, &mut parsed);
            let count = cupsAddOption(c"copies".as_ptr(), copies.as_ptr(), count, &mut parsed);
            cupsEncodeOptions2(request.0, count, parsed, JOB);
            cupsFreeOptions(count, parsed);
        }
        Ok(request)
    }
}

pub fn submit(uri: &Url, args: &[std::ffi::OsString]) -> Result<()> {
    let format = std::env::var("FINAL_CONTENT_TYPE").unwrap_or_default();
    let format = match format.as_str() {
        "image/urf" => "image/urf",
        "application/pdf" | "application/vnd.cups-pdf" | "" => "application/pdf",
        _ => bail!("CUPS produced an unsupported print format."),
    };
    let values: Vec<_> = args.iter().map(|arg| arg.to_string_lossy()).collect();
    let request = Request::new(uri, &values[1], &values[2], format, &values[3], &values[4])?;
    let mut document: Box<dyn io::Read> = match args.get(5) {
        Some(path) => Box::new(File::open(path).context("Could not open the print file.")?),
        None => Box::new(io::stdin().lock()),
    };
    let endpoint = Zeroizing::new(format!(
        "https://{}",
        uri.as_str().strip_prefix("ipps://").unwrap()
    ));
    // The anonymous config descriptor carries the bearer URL. It stays out
    // of command arguments, queue attributes, and on-disk temporary files.
    let fd = unsafe { libc::memfd_create(c"mobility-print".as_ptr(), 0) };
    ensure!(fd >= 0, "Could not prepare the connection to the printer.");
    let mut config = unsafe { File::from_raw_fd(fd) };
    let quoted = Zeroizing::new(serde_json::to_string(&*endpoint)?);
    writeln!(config, "url = {}", *quoted)?;
    std::io::Seek::rewind(&mut config)?;
    let mut child = Command::new("/usr/bin/curl")
        .args([
            "--disable",
            "--config",
            &format!("/proc/self/fd/{fd}"),
            "--globoff",
            "--noproxy",
            "*",
            "--silent",
            "--max-time",
            "300",
            "--connect-timeout",
            "10",
            "--max-filesize",
            "65536",
            "--http1.1",
            "--request",
            "POST",
            "--header",
            "Content-Type: application/ipp",
            "--upload-file",
            "-",
            "--write-out",
            "%{http_code}",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("Could not connect to the school printer.")?;
    drop(config);
    let mut input = child.stdin.take().unwrap();
    let written = unsafe { ippWriteFile(input.as_raw_fd(), request.0) };
    let uploaded = written == IPP_DATA && io::copy(&mut document, &mut input).is_ok();
    drop(input);
    let mut output = child.wait_with_output()?;
    let response = Zeroizing::new(std::mem::take(&mut output.stdout));
    ensure!(
        output.status.success() && response.len() >= 3,
        "The print connection was interrupted. Check your school network and try again."
    );
    let (body, http_status) = response.split_at(response.len() - 3);
    if matches!(http_status, b"401" | b"403") {
        bail!("Open Mobility Print, add the printer again, and resubmit the print job.");
    }
    ensure!(
        uploaded && http_status == b"200" && body.len() >= 9 && matches!(body[0], 1 | 2),
        "The school server did not confirm the print job."
    );
    match u16::from_be_bytes([body[2], body[3]]) {
        0x0000..=0x00ff => Ok(()),
        0x0401..=0x0403 => {
            bail!("Open Mobility Print, add the printer again, and resubmit the print job.")
        }
        status => bail!("The school printer rejected the job (IPP {status:#06x})."),
    }
}

#[link(name = "cups")]
unsafe extern "C" {
    pub(crate) fn cupsGetOption(
        name: *const c_char,
        count: c_int,
        options: *mut c_void,
    ) -> *const c_char;
}

pub(crate) fn option_value(
    options: &str,
    preferred: Option<&str>,
    fallback: &str,
) -> Option<String> {
    let options = CString::new(options).ok()?;
    let mut parsed = ptr::null_mut();
    let count = unsafe { cupsParseOptions(options.as_ptr(), 0, &mut parsed) };
    let value = preferred.into_iter().chain([fallback]).find_map(|name| {
        let name = CString::new(name).ok()?;
        let value = unsafe { cupsGetOption(name.as_ptr(), count, parsed) };
        if value.is_null() {
            return None;
        }
        Some(
            unsafe { std::ffi::CStr::from_ptr(value) }
                .to_string_lossy()
                .into_owned(),
        )
    });
    unsafe { cupsFreeOptions(count, parsed) };
    value
}
