use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::printer::Printer;

pub const MAX_SETUP_LINK: usize = 32_768;
pub const SIGN_IN_DISMISSED: u8 = 2;

pub fn is_cloud_invitation(link: &url::Url) -> bool {
    link.scheme() == "mobilityprint"
        || (link.scheme() == "https" && link.host_str() == Some("mp.cloud.papercut.com"))
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Request {
    Discover {
        address: String,
    },
    Install {
        printers: Vec<Printer>,
        username: String,
        password: String,
    },
    TestPage {
        queue: String,
    },
    PrinterOverview,
    ManageQueue {
        queue: String,
        operation: QueueAction,
    },
    CancelJob {
        id: i32,
    },
    AuthenticationJob {
        id: i32,
    },
    AuthenticateJob {
        id: i32,
        username: String,
        password: Zeroizing<String>,
    },
    PrintJobStatus {
        id: i32,
    },
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueAction {
    SetDefault,
    Pause,
    Resume,
    Remove,
}

#[derive(Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrinterOverview {
    pub queues: Vec<InstalledQueue>,
    pub jobs: Vec<PrintJob>,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledQueue {
    pub name: String,
    pub description: String,
    pub state: QueueState,
    pub is_default: bool,
    pub accepting_jobs: bool,
    #[serde(default)]
    pub accepts_password: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueState {
    Ready,
    Printing,
    Paused,
    Unknown,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
pub struct PrintJob {
    pub id: i32,
    pub queue: String,
    pub title: String,
    pub state: JobState,
    #[serde(default)]
    pub needs_password: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Pending,
    Held,
    Printing,
    Stopped,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrintStatus {
    Queued,
    Sending,
    NeedsPassword,
    Held,
    Canceled,
    Failed,
    Sent,
}

#[derive(Serialize, Deserialize)]
pub struct InstallResult {
    pub name: String,
    pub queue: String,
    pub error: Option<String>,
}
