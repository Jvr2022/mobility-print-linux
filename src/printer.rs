use anyhow::{Result, ensure};
use percent_encoding::percent_decode_str;
use url::Url;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Printer {
    pub name: String,
    pub uri: Url,
    pub authentication: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud: Option<crate::cloud_queue::CloudQueue>,
}

pub fn ipp_uri(input: &str) -> Result<Url> {
    let url = Url::parse(input)?;
    let (_, authority_and_path) = input.split_once("://").unwrap_or_default();
    ensure!(
        matches!(url.scheme(), "ipp" | "ipps")
            && url.host().is_some()
            && url.port() != Some(0)
            && url.path().len() > 1
            && !authority_and_path
                .split('/')
                .next()
                .unwrap_or_default()
                .contains('@')
            && !input.chars().any(char::is_control)
            && url.query().is_none()
            && url.fragment().is_none(),
        "expected an ipp:// or ipps:// printer URI without credentials, query, or fragment"
    );
    Ok(url)
}

pub fn printer_name(uri: &Url) -> String {
    let last_segment = uri.path().rsplit('/').next().unwrap_or_default();
    percent_decode_str(last_segment)
        .decode_utf8_lossy()
        .into_owned()
}

pub fn queue_name(name: &str) -> String {
    let mut result = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
            result.push(ch);
        } else if !result.ends_with('_') {
            result.push('_');
        }
    }
    let result = result.trim_matches(['_', '-']);
    if result.is_empty() {
        "mobility-printer".into()
    } else {
        result.chars().take(127).collect()
    }
}

pub fn display_name(name: &str) -> String {
    name.chars().filter(|ch| !ch.is_control()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_escaped_printer_names() {
        let uri = ipp_uri("ipps://[::1]:9164/printers/Follow%20Me%20%26%20Copy").unwrap();
        assert_eq!(printer_name(&uri), "Follow Me & Copy");
        assert_eq!(queue_name(&printer_name(&uri)), "Follow_Me_Copy");
    }

    #[test]
    fn rejects_credentials_and_non_printing_uris() {
        for uri in [
            "ipps://user:password@printer.example/printers/queue",
            "ipp://@printer.example/printers/queue",
            "ipp://printer.example:0/printers/queue",
            "file:///tmp/queue",
            "ipps://printer.example/",
            "ipps://printer.example/q?token=secret",
        ] {
            assert!(ipp_uri(uri).is_err(), "{uri}");
        }
    }
}
