use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use url::Url;

use mobility_print_linux::printer::{Printer, ipp_uri, printer_name};

pub fn local(timeout: u16) -> Result<Vec<Printer>> {
    let output = Command::new("ippfind")
        .args([
            "-T",
            &timeout.to_string(),
            "_ipps._tcp.local.",
            "_ipp._tcp.local.",
            "--port",
            "9163-9164",
            "--exec",
            "/usr/bin/printf",
            "%s\\t%s\\n",
            "{service_uri}",
            "{txt_air}",
            ";",
        ])
        .env("LC_ALL", "C")
        .output()
        .context("could not run ippfind; install CUPS")?;

    if output.status.code() == Some(1) {
        return Ok(Vec::new());
    }
    ensure!(
        output.status.success(),
        "mDNS discovery failed; check avahi-daemon or use --server: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );

    let mut printers = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some((address, auth)) = line.split_once('\t') else {
            continue;
        };
        let Ok(uri) = ipp_uri(address) else { continue };
        if uri.path().starts_with("/printers/") {
            printers.push(Printer {
                name: printer_name(&uri),
                uri,
                authentication: auth.split(',').any(|value| value == "password"),
                cloud: None,
            });
        }
    }
    Ok(printers)
}

pub fn known_host(input: &str, ca_file: Option<&Path>, timeout: u16) -> Result<Vec<Printer>> {
    list_server(server_origin(input)?, ca_file, timeout)
}

pub fn list_server(mut server: Url, ca_file: Option<&Path>, timeout: u16) -> Result<Vec<Printer>> {
    ensure!(
        ca_file.is_none() || server.scheme() == "https",
        "--ca-file requires an HTTPS server"
    );
    server.set_path("/printers");

    let mut command = Command::new("curl");
    command.args([
        "--disable",
        "--globoff",
        "--fail",
        "--silent",
        "--show-error",
        "--noproxy",
        "*",
        "--max-filesize",
        "16777216",
        "--max-time",
        &timeout.to_string(),
    ]);
    if let Some(path) = ca_file {
        command.arg("--cacert").arg(path);
    }
    let output = command
        .arg(server.as_str())
        .output()
        .context("could not run curl; install curl")?;
    ensure!(
        output.status.success(),
        "could not get printers from {}: {}",
        server.host_str().unwrap_or_default(),
        String::from_utf8_lossy(&output.stderr).trim()
    );

    parse_printers(&server, &output.stdout)
}

pub enum WizardLink {
    Local,
    Server(Url),
    Cloud(crate::cloud::Invitation),
}

pub fn wizard_link(input: &str) -> Result<WizardLink> {
    classify_wizard_link(input, true)
}

fn tinyurl_destination(link: &Url) -> Result<String> {
    // Read one redirect without opening its destination. Cloud invitations
    // carry a token that must stay out of command arguments and diagnostics.
    let output = Command::new("curl")
        .args([
            "--disable",
            "--silent",
            "--head",
            "--output",
            "/dev/null",
            "--write-out",
            "%{redirect_url}",
            "--max-time",
            "8",
            "--",
            link.as_str(),
        ])
        .output()
        .context("Could not check the shortened setup link.")?;
    ensure!(
        output.status.success() && !output.stdout.is_empty(),
        "Could not resolve the shortened setup link. Check the link or ask your school for the original."
    );
    String::from_utf8(output.stdout)
        .context("The shortened setup link returned an invalid address.")
}

fn classify_wizard_link(input: &str, allow_short_link: bool) -> Result<WizardLink> {
    let link =
        Url::parse(input).context("Paste the full setup link you received from your school.")?;
    if allow_short_link
        && link.scheme() == "https"
        && matches!(link.host_str(), Some("tinyurl.com" | "www.tinyurl.com"))
        && link.port().is_none()
        && link.username().is_empty()
        && link.password().is_none()
        && link.query().is_none()
        && link.fragment().is_none()
    {
        return classify_wizard_link(&tinyurl_destination(&link)?, false);
    }
    if link.scheme() == "mobility-print" {
        ensure!(
            link.host_str() == Some("setup")
                && matches!(link.path(), "" | "/")
                && !link.authority().contains('@')
                && link.fragment().is_none(),
            "Invalid setup link."
        );
        let mut fields = link.query_pairs();
        let (key, value) = fields
            .next()
            .context("The printer setup link is missing.")?;
        ensure!(
            key == "url"
                && fields.next().is_none()
                && (value.starts_with("https://") || value.starts_with("http://")),
            "Invalid printer setup link."
        );
        return classify_wizard_link(&value, allow_short_link);
    }
    let host = link.host_str().unwrap_or_default();
    let path = link.path();
    if link.scheme() == "https"
        && matches!(host, "papercut.com" | "www.papercut.com")
        && path.starts_with("/help/manuals/mobility-print/")
    {
        return Ok(WizardLink::Local);
    }
    if mobility_print_linux::setup_protocol::is_cloud_invitation(&link) {
        return Ok(WizardLink::Cloud(crate::cloud::Invitation::parse(&link)?));
    }
    ensure!(
        matches!(path, "/" | "/setup" | "/setup/") || path.starts_with("/client-setup/known-host/"),
        "Use the local Mobility Print setup link from your school."
    );
    // Retain the original spelling of the authority for explicit :443 and :80.
    let origin = input.split(['?', '#']).next().unwrap_or(input);
    let authority = origin.find("://").and_then(|index| {
        let rest = &origin[index + 3..];
        rest.find('/').map(|end| index + 3 + end)
    });
    let source = authority.map_or(origin, |end| &origin[..end]);
    Ok(WizardLink::Server(server_origin(source)?))
}

pub fn server_origin(input: &str) -> Result<Url> {
    let authority = input.split_once("://").map_or(input, |(_, rest)| rest);
    let authority = authority.split('/').next().unwrap_or_default();
    let mut server = if input.contains("://") {
        Url::parse(input)
    } else {
        Url::parse(&format!("https://{input}"))
    }
    .context("invalid Mobility Print server address")?;
    ensure!(
        matches!(server.scheme(), "http" | "https")
            && server.host().is_some()
            && server.port() != Some(0)
            && !server.authority().contains('@')
            && !authority.contains('@')
            && !input.chars().any(char::is_control)
            && server.query().is_none()
            && server.fragment().is_none()
            && matches!(server.path(), "/" | "/setup" | "/setup/"),
        "enter a hostname, an HTTP(S) origin, or a Mobility Print /setup URL"
    );
    if server.port().is_none() {
        let port = if server.scheme() == "https" {
            9164
        } else {
            9163
        };
        // URL normalizes explicit :443 and :80 away.
        let explicit_port = authority.rsplit_once(':').is_some_and(|(_, port)| {
            !port.is_empty() && port.bytes().all(|ch| ch.is_ascii_digit())
        });
        if !explicit_port {
            server.set_port(Some(port)).expect("HTTP(S) accepts ports");
        }
    }
    server.set_path("/");
    Ok(server)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PublishedPrinter {
    name: String,
    auth_mode: String,
}

fn parse_printers(server: &Url, response: &[u8]) -> Result<Vec<Printer>> {
    let entries: Vec<PublishedPrinter> = serde_json::from_slice(response)
        .context("server did not return a Mobility Print printer list")?;
    let scheme = if server.scheme() == "https" {
        "ipps"
    } else {
        "ipp"
    };
    let port = server
        .port_or_known_default()
        .context("missing server port")?;
    let mut printers = Vec::new();
    for entry in entries {
        if entry.name.trim().is_empty()
            || matches!(entry.name.as_str(), "." | "..")
            || entry.name.chars().any(char::is_control)
        {
            bail!("the server returned an invalid printer name");
        }

        let mut uri = Url::parse(&format!(
            "{scheme}://{}:{port}/printers",
            server.host().unwrap()
        ))?;
        uri.path_segments_mut()
            .expect("IPP URLs have a path")
            .push(&entry.name);
        printers.push(Printer {
            name: entry.name,
            uri,
            authentication: entry.auth_mode != "standalone-none",
            cloud: None,
        });
    }
    Ok(printers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_mobility_ports_unless_a_port_is_given() {
        for (input, expected) in [
            ("print.example", "https://print.example:9164/"),
            ("http://print.example/setup", "http://print.example:9163/"),
            ("https://print.example:443/setup", "https://print.example/"),
            ("http://[::1]:19163", "http://[::1]:19163/"),
        ] {
            assert_eq!(server_origin(input).unwrap().as_str(), expected);
        }
    }

    #[test]
    fn reads_the_printer_list_and_encodes_each_queue_name() {
        let server = server_origin("https://[::1]:19164").unwrap();
        let printers = parse_printers(
            &server,
            br#"[{"name":"Floor 2 / #1","authMode":"per-job"},{"name":"Lab","authMode":"standalone-none"}]"#,
        )
        .unwrap();
        assert!(printers[0].authentication);
        assert_eq!(
            printers[0].uri.as_str(),
            "ipps://[::1]:19164/printers/Floor%202%20%2F%20%231"
        );
        assert!(!printers[1].authentication);
    }

    #[test]
    fn opens_the_school_setup_link_and_desktop_shortcut() {
        for link in [
            "https://school.example:443/client-setup/known-host/windows.html?lang=nl",
            "mobility-print://setup?url=https%3A%2F%2Fschool.example%3A443%2Fsetup",
        ] {
            let WizardLink::Server(server) = wizard_link(link).unwrap() else {
                panic!("expected a school server");
            };
            assert_eq!(server.as_str(), "https://school.example/");
        }
        assert!(wizard_link("https://user:pass@school.example:9164/setup").is_err());
        assert!(wizard_link("mobility-print://setup?url=mobility-print%3A%2F%2Fsetup").is_err());
    }

    #[test]
    fn identifies_cloud_invites_without_exposing_their_tokens() {
        for link in [
            "mobilityprint://mp.cloud.papercut.com/?token=test-secret",
            "https://mp.cloud.papercut.com/windows?token=test-secret",
        ] {
            let Err(error) = wizard_link(link) else {
                panic!("expected to reject the invalid invitation");
            };
            let message = error.to_string();
            assert!(message.contains("Cloud Print invitation"));
            assert!(!message.contains("test-secret"));
        }
    }
}
