use serde::{Deserialize, Serialize};
use url::Url;
use zeroize::Zeroizing;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudQueue {
    pub server_id: String,
    pub client_id: String,
    pub print_token: Zeroizing<String>,
    pub auth_mode: AuthMode,
    pub capabilities: Capabilities,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthMode {
    StandaloneNone,
    #[serde(rename = "none", alias = "guest-none")]
    GuestNone,
    #[default]
    PerPrinter,
    PerJob,
    PerServer,
}

impl AuthMode {
    pub fn requires_account(self) -> bool {
        !matches!(self, Self::StandaloneNone | Self::GuestNone)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Capabilities {
    pub media_sizes: Vec<Media>,
    pub color: Vec<String>,
    pub duplex: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Media {
    pub name: String,
    pub width_microns: u32,
    pub height_microns: u32,
    #[serde(default)]
    pub is_default: bool,
}

impl CloudQueue {
    pub fn printer_uri(&self, name: &str) -> Option<Url> {
        if self.server_id.is_empty()
            || self.server_id.len() > 96
            || !self
                .server_id
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
            || name.trim().is_empty()
            || name.chars().any(char::is_control)
            || matches!(name, "." | "..")
        {
            return None;
        }
        let mut uri = Url::parse(&format!("mobilitycloud://{}/printers", self.server_id)).ok()?;
        uri.path_segments_mut().ok()?.push(name);
        Some(uri)
    }
}
