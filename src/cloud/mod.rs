#[cfg(test)]
mod tests;
mod transport;
mod turn;

use std::ffi::OsString;
use std::io::{self, Read, Seek};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use mobility_print_linux::cloud_queue::{AuthMode, Capabilities, CloudQueue};
use mobility_print_linux::printer::Printer;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

use transport::{Broker, Connection};

const BROKER: &str = "https://mp.cloud.papercut.com/";
const MAX_FILE_SIZE: u64 = 512 * 1024 * 1024;

#[derive(Deserialize)]
struct InvitationClaims {
    sub: String,
    srv: String,
    exp: Option<u64>,
}

pub struct Invitation {
    token: Zeroizing<String>,
    server_id: String,
}

impl Invitation {
    pub fn parse(link: &Url) -> Result<Self> {
        ensure!(
            matches!(link.scheme(), "https" | "mobilityprint")
                && link.host_str() == Some("mp.cloud.papercut.com")
                && link.port().is_none()
                && link.username().is_empty()
                && link.password().is_none(),
            "Use the PaperCut Cloud Print invitation from your school."
        );
        let mut tokens = link.query_pairs().filter(|(key, _)| key == "token");
        let (_, token) = tokens
            .next()
            .context("The Cloud Print invitation does not contain a token.")?;
        ensure!(
            tokens.next().is_none(),
            "The Cloud Print invitation contains multiple tokens."
        );
        let token = Zeroizing::new(token.into_owned());
        let claims: InvitationClaims =
            jwt_payload(&token).context("The Cloud Print invitation is invalid.")?;
        ensure!(
            claims.sub == "tokenCreation",
            "This token is not a Cloud Print invitation."
        );
        if let Some(expiry) = claims.exp {
            let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
            ensure!(
                time < expiry,
                "The Cloud Print invitation has expired. Ask your school for a new link."
            );
        }
        Ok(Self {
            token,
            server_id: claims.srv,
        })
    }
}

fn jwt_payload<T: serde::de::DeserializeOwned>(token: &str) -> Option<T> {
    if token.len() > 16_384
        || !token
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'.' | b'-' | b'_'))
    {
        return None;
    }
    let mut fields = token.split('.');
    let header = fields.next()?;
    let payload = fields.next()?;
    let signature = fields.next()?;
    if header.is_empty() || signature.is_empty() || fields.next().is_some() {
        return None;
    }
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemotePrinter {
    name: String,
    #[serde(default)]
    auth_mode: AuthMode,
    #[serde(default)]
    capabilities: Capabilities,
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}

pub fn discover(invitation: Invitation) -> Result<Vec<Printer>> {
    runtime()?.block_on(discover_at(invitation, &Url::parse(BROKER)?))
}

async fn discover_at(invitation: Invitation, base: &Url) -> Result<Vec<Printer>> {
    let client_id = URL_SAFE_NO_PAD.encode(Uuid::new_v4().as_bytes());
    let broker = Broker::new(base, &invitation.token, &client_id)?;
    let mut peer = broker.open().await?;
    let result = fetch_printers(&mut peer, &invitation, &client_id).await;
    broker.close(peer).await;
    result
}

async fn fetch_printers(
    peer: &mut Connection,
    invitation: &Invitation,
    client_id: &str,
) -> Result<Vec<Printer>> {
    let token = peer.exchange("TOKEN", invitation.token.to_string()).await?;
    let token = Zeroizing::new(
        String::from_utf8(token)
            .ok()
            .context("Invalid Cloud Print token response.")?,
    );
    ensure!(
        !token.starts_with("ERROR:") && jwt_payload::<Value>(&token).is_some(),
        "The school print server could not accept this Cloud Print invitation."
    );
    let reply = peer.exchange("PRINTER", token.to_string()).await?;
    let printers: Vec<RemotePrinter> = serde_json::from_slice(&reply)
        .ok()
        .context("The school server returned an invalid Cloud Print printer list.")?;
    printers
        .into_iter()
        .map(|printer| {
            let cloud = CloudQueue {
                server_id: invitation.server_id.clone(),
                client_id: client_id.to_owned(),
                print_token: token.clone(),
                auth_mode: printer.auth_mode,
                capabilities: printer.capabilities,
            };
            let uri = cloud
                .printer_uri(&printer.name)
                .context("Invalid Cloud Print printer name or server ID.")?;
            Ok(Printer {
                name: printer.name,
                uri,
                authentication: printer.auth_mode.requires_account(),
                cloud: Some(cloud),
            })
        })
        .collect()
}

#[derive(Debug)]
pub struct JobAuthenticationRequired;

impl std::fmt::Display for JobAuthenticationRequired {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.write_str("Sign in with your school account to print.")
    }
}

impl std::error::Error for JobAuthenticationRequired {}

pub fn submit(queue: &CloudQueue, name: &str, args: &[OsString]) -> Result<()> {
    let format = std::env::var("FINAL_CONTENT_TYPE").unwrap_or_default();
    ensure!(
        matches!(
            format.as_str(),
            "" | "application/pdf" | "application/vnd.cups-pdf"
        ),
        "Cloud Print requires a PDF from CUPS."
    );
    let user = std::env::var("AUTH_USERNAME").unwrap_or_default();
    let password = Zeroizing::new(std::env::var("AUTH_PASSWORD").unwrap_or_default());
    let credentials = if !user.is_empty() && !password.is_empty() {
        Some((user, password))
    } else if queue.auth_mode.requires_account() {
        return Err(JobAuthenticationRequired.into());
    } else {
        None
    };
    let mut file = match args.get(5) {
        Some(path) => {
            std::fs::File::open(Path::new(path)).context("Could not open the print job.")?
        }
        None => {
            let mut file = tempfile::tempfile()?;
            io::copy(&mut io::stdin().lock().take(MAX_FILE_SIZE + 1), &mut file)?;
            file.rewind()?;
            file
        }
    };
    let size = file.metadata()?.len();
    ensure!(
        (1..=MAX_FILE_SIZE).contains(&size),
        "Cloud Print accepts jobs up to 512 MiB."
    );
    let title = args[2].to_string_lossy();
    let copies = args[3].to_string_lossy().parse::<u16>().unwrap_or(1);
    let details = job_details(
        queue,
        name,
        &title,
        copies,
        &args[4].to_string_lossy(),
        credentials,
        size,
    );
    // The queue contains the broker-issued print token, never the invitation
    // or the account password. Credentials for this job only go over DTLS.
    runtime()?.block_on(async { submit_at(queue, &Url::parse(BROKER)?, &mut file, details).await })
}

async fn submit_at(
    queue: &CloudQueue,
    base: &Url,
    file: &mut std::fs::File,
    details: JobDetails,
) -> Result<()> {
    let broker = Broker::new(base, &queue.print_token, &queue.client_id)?;
    let mut peer = broker.open().await?;
    let result = send_job(&mut peer, file, details).await;
    broker.close(peer).await;
    result
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JobDetails {
    client_version: &'static str,
    printer_url: String,
    print_token: Zeroizing<String>,
    params: JobParameters,
    file_size: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JobParameters {
    printer_name: String,
    document_name: String,
    copies: String,
    duplex: &'static str,
    color: &'static str,
    media_width_microns: String,
    media_height_microns: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    credentials: Option<Credentials>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remember: Option<&'static str>,
}

#[derive(Serialize)]
struct Credentials {
    username: String,
    password: Zeroizing<String>,
}

fn job_details(
    queue: &CloudQueue,
    name: &str,
    title: &str,
    copies: u16,
    options: &str,
    credentials: Option<(String, Zeroizing<String>)>,
    file_size: u64,
) -> JobDetails {
    let printer_url = format!(
        "http://localhost:9163/printers/{}",
        url::form_urlencoded::byte_serialize(name.as_bytes())
            .collect::<String>()
            .replace('+', "%20"),
    );
    let duplex = crate::ipp_job::option_value(options, Some("sides"), "Duplex");
    let duplex = match duplex.as_deref() {
        Some("two-sided-long-edge" | "DuplexNoTumble") => "LONG_EDGE",
        Some("two-sided-short-edge" | "DuplexTumble") => "SHORT_EDGE",
        _ => "NO_DUPLEX",
    };
    // CUPS sets an IPP color mode even for a job that uses a PPD color choice.
    let color = crate::ipp_job::option_value(options, None, "ColorModel")
        .filter(|value| value != "Auto")
        .or_else(|| crate::ipp_job::option_value(options, None, "print-color-mode"));
    let color = match color.as_deref() {
        Some("monochrome" | "Gray") => "STANDARD_MONOCHROME",
        Some("color" | "RGB") => "STANDARD_COLOR",
        _ => "AUTO",
    };
    let media = crate::ipp_job::option_value(options, Some("media"), "PageSize");
    let (width, height) = super::cups::cloud_media(&queue.capabilities, media.as_deref());
    let remember = credentials.as_ref().map(|_| "false");
    JobDetails {
        client_version: concat!("MobilityPrintLinux/", env!("CARGO_PKG_VERSION")),
        print_token: queue.print_token.clone(),
        params: JobParameters {
            printer_name: printer_url.clone(),
            document_name: title.to_owned(),
            copies: copies.max(1).to_string(),
            duplex,
            color,
            media_width_microns: width.to_string(),
            media_height_microns: height.to_string(),
            credentials: credentials.map(|(username, password)| Credentials { username, password }),
            remember,
        },
        printer_url,
        file_size,
    }
}

async fn send_job(
    peer: &mut Connection,
    file: &mut std::fs::File,
    details: JobDetails,
) -> Result<()> {
    let size = details.file_size;
    let request = serde_json::to_string(&details)?;
    drop(details);
    let acceptance = peer.exchange("JOBDETAILS", request).await?;
    if acceptance.starts_with(b"ERROR:") {
        let error = String::from_utf8_lossy(&acceptance).to_ascii_lowercase();
        if error.contains("auth") || error.contains("password") || error.contains("credentials") {
            return Err(JobAuthenticationRequired.into());
        }
        bail!(
            "The school server rejected the Cloud Print job. Check that the printer is still shared."
        );
    }

    let mut file = tokio::fs::File::from_std(file.try_clone()?);
    peer.upload(&mut file, size).await
}
