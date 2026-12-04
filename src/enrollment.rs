use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use url::Url;
use zeroize::Zeroizing;

use mobility_print_linux::printer::{Printer, ipp_uri};

pub fn sign_in(
    printer: &Printer,
    username: &str,
    password: &str,
    ca_file: Option<&std::path::Path>,
) -> Result<Zeroizing<String>> {
    ensure!(
        printer.uri.scheme() == "ipps",
        "Signing in requires a trusted HTTPS link from your school."
    );
    ensure!(
        !username.is_empty()
            && !username.contains(':')
            && !username.chars().any(char::is_control)
            && !password.is_empty(),
        "Enter your school username and password."
    );
    let endpoint = endpoint(printer)?;
    let credentials = Zeroizing::new(format!("{username}:{password}"));
    let encoded = Zeroizing::new(STANDARD.encode(credentials.as_bytes()));
    let mut command = Command::new("curl");
    command.args([
        "--disable",
        "--silent",
        "--show-error",
        "--globoff",
        "--noproxy",
        "*",
        "--max-time",
        "15",
        "--max-filesize",
        "16384",
        "--header",
        "@-",
        "--write-out",
        "\n%{http_code}",
        endpoint.as_str(),
    ]);
    if let Some(path) = ca_file {
        command.arg("--cacert").arg(path);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("Could not start curl")?;
    let sent = writeln!(
        child.stdin.take().unwrap(),
        "Authorization: Basic {}",
        *encoded
    );
    let mut output = child.wait_with_output()?;
    let bytes = Zeroizing::new(std::mem::take(&mut output.stdout));
    ensure!(
        sent.is_ok() && output.status.success(),
        "Could not connect. Check your network and your school server’s certificate."
    );
    let (body, status) = std::str::from_utf8(&bytes)?
        .rsplit_once('\n')
        .context("The school server returned an invalid response.")?;
    match status {
        "200" => {}
        "401" | "403" => bail!(
            "Sign-in was rejected. Check your username, password, and access to this printer."
        ),
        _ => bail!("The school server could not authorize this printer (HTTP {status})."),
    }
    // The Windows endpoint returns an HTTPS print URL with a per-user token.
    let token = body.trim();
    let token = token
        .strip_prefix("https://")
        .context("The school server did not return a secure print link.")?;
    let uri = Zeroizing::new(format!("ipps://{token}"));
    validate_token(&printer.uri, &uri)?;
    Ok(uri)
}

fn endpoint(printer: &Printer) -> Result<Url> {
    let mut endpoint = Url::parse(&format!("https://{}/printer-url", printer.uri.authority()))?;
    endpoint
        .query_pairs_mut()
        .append_pair("printerName", &printer.name)
        .append_pair(
            "serverName",
            printer
                .uri
                .host_str()
                .context("The server address is missing.")?,
        )
        .append_pair("locale", "en")
        .append_pair("scheme", "https");
    Ok(endpoint)
}

pub fn validate_token(public: &Url, token: &str) -> Result<()> {
    // Avoid including the bearer URI in diagnostics, even when parsing fails.
    let authorized = ipp_uri(token)
        .ok()
        .context("The school server returned an invalid print link.")?;
    let suffix = authorized
        .path()
        .strip_prefix(public.path())
        .and_then(|path| path.strip_prefix("/users/"));
    let has_user_and_token = suffix
        .and_then(|path| path.split_once('/'))
        .is_some_and(|(user, token)| !user.is_empty() && !token.is_empty() && !token.contains('/'));
    ensure!(
        public.scheme() == "ipps"
            && authorized.scheme() == "ipps"
            && public.host() == authorized.host()
            && public.port().unwrap_or(443) == authorized.port().unwrap_or(443)
            && has_user_and_token,
        "The print link does not match the selected printer on the school server."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_uri_stays_on_the_selected_printer() {
        let public = ipp_uri("ipps://school.example:9164/printers/Follow%20Me").unwrap();
        assert!(
            validate_token(
                &public,
                "ipps://school.example:9164/printers/Follow%20Me/users/student/abc"
            )
            .is_ok()
        );
        for link in [
            "ipps://other.example:9164/printers/Follow%20Me/users/student/abc",
            "ipps://school.example:9164/printers/Other/users/student/abc",
            "ipp://school.example:9164/printers/Follow%20Me/users/student/abc",
        ] {
            assert!(validate_token(&public, link).is_err());
        }
    }
}
