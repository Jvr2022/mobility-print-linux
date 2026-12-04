use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use reqwest::header::CONTENT_LENGTH;
use reqwest::{Client, Method, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, timeout};
use url::Url;
use webrtc::api::APIBuilder;
use webrtc::data_channel::data_channel_state::RTCDataChannelState;
use webrtc::data_channel::{RTCDataChannel, data_channel_message::DataChannelMessage};
use webrtc::ice_transport::ice_candidate::RTCIceCandidateInit;
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;

use super::turn::{Relay, RelayEndpoint};
use webrtc::peer_connection::{RTCPeerConnection, configuration::RTCConfiguration};

const CHANNEL_NAMES: [&str; 6] = [
    "SERVERINFO",
    "PRINTER",
    "CAPABILITIES",
    "TOKEN",
    "JOBDETAILS",
    "JOB",
];
const REPLY_LIMIT: usize = 2 * 1024 * 1024;
const ANSWER_TIMEOUT: Duration = Duration::from_secs(18);
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionReply {
    id: String,
    ice_config: IceConfig,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IceConfig {
    #[serde(default)]
    servers: Vec<IceServer>,
    #[serde(default)]
    max_chunk_size: Option<usize>,
}

#[derive(Deserialize)]
struct IceServer {
    #[serde(deserialize_with = "server_urls")]
    urls: Vec<String>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    credential: Option<String>,
}

fn server_urls<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Urls {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Urls::deserialize(input)? {
        Urls::One(url) => vec![url],
        Urls::Many(urls) => urls,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Answer {
    ice_answer: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Candidates {
    #[serde(default)]
    ice_candidates: Option<Vec<String>>,
    updated: Option<Value>,
}

pub struct Broker<'a> {
    http: Client,
    session_endpoint: Url,
    token: &'a str,
    client_id: &'a str,
}

impl<'a> Broker<'a> {
    pub fn new(base: &Url, token: &'a str, client_id: &'a str) -> Result<Self> {
        Ok(Self {
            http: Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(8))
                .user_agent(concat!("MobilityPrintLinux/", env!("CARGO_PKG_VERSION")))
                .build()?,
            session_endpoint: base.join("/client/v1/session")?,
            token,
            client_id,
        })
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &[&str],
        body: Option<Value>,
        since: Option<&str>,
    ) -> Result<Option<T>> {
        let mut endpoint = self.session_endpoint.clone();
        endpoint
            .path_segments_mut()
            .map_err(|_| anyhow::anyhow!("Invalid Cloud Print endpoint."))?
            .extend(path);
        if let Some(since) = since {
            endpoint.query_pairs_mut().append_pair("since", since);
        }

        let mut request = self
            .http
            .request(method.clone(), endpoint)
            .bearer_auth(self.token)
            .header("X-PaperCut-Client-Id", self.client_id);
        if let Some(body) = body {
            request = request.json(&body);
        } else if method == Method::POST {
            // The broker requires Content-Length even when creating a session with no body.
            request = request.header(CONTENT_LENGTH, "0");
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("Could not reach the PaperCut Cloud Print service."))?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND && path.last() == Some(&"answer") {
            return Ok(None);
        }
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            bail!(
                "PaperCut rejected the Cloud Print token. Ask your school for a current invitation."
            );
        }
        ensure!(
            status.is_success(),
            "PaperCut Cloud Print returned HTTP {status}."
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| anyhow::anyhow!("The Cloud Print response was interrupted."))?
        {
            ensure!(
                bytes.len() + chunk.len() <= REPLY_LIMIT,
                "The Cloud Print response is too large."
            );
            bytes.extend_from_slice(&chunk);
        }
        if bytes.is_empty() {
            return Ok(None);
        }
        serde_json::from_slice(&bytes)
            .ok()
            .map(Some)
            .context("PaperCut returned an invalid Cloud Print response.")
    }

    pub async fn open(&self) -> Result<Connection> {
        let reply: SessionReply = self
            .request(Method::POST, &[], None, None)
            .await?
            .context("PaperCut did not create a Cloud Print session.")?;
        ensure!(
            !reply.id.is_empty() && reply.id.len() <= 256,
            "Invalid Cloud Print session ID."
        );
        let result = self.negotiate(&reply).await;
        if result.is_err() {
            self.delete(&reply.id).await;
        }
        result
    }

    async fn negotiate(&self, reply: &SessionReply) -> Result<Connection> {
        let mut relays = Vec::new();
        let mut ice_servers = Vec::new();
        for server in &reply.ice_config.servers {
            let mut urls = Vec::new();
            for url in &server.urls {
                if let Some(endpoint) = RelayEndpoint::parse(url) {
                    if let Ok((relay, local_url)) = Relay::open(endpoint).await {
                        relays.push(relay);
                        urls.push(local_url);
                    }
                } else {
                    urls.push(url.clone());
                }
            }
            if urls.is_empty() {
                continue;
            }
            ice_servers.push(RTCIceServer {
                urls,
                username: server.username.clone().unwrap_or_default(),
                credential: server.credential.clone().unwrap_or_default(),
            });
        }

        let peer = APIBuilder::new()
            .build()
            .new_peer_connection(RTCConfiguration {
                ice_servers,
                ..Default::default()
            })
            .await
            .context("Could not start the Cloud Print WebRTC connection.")?;
        let result = self.open_channels(&peer, &reply.id).await;
        match result {
            Ok(channels) => Ok(Connection {
                peer,
                channels,
                session: reply.id.clone(),
                _relays: relays,
                chunk_size: reply
                    .ice_config
                    .max_chunk_size
                    .filter(|size| *size > 0)
                    .unwrap_or(16_384)
                    .min(16_384),
            }),
            Err(error) => {
                let _ = peer.close().await;
                Err(error)
            }
        }
    }

    async fn open_channels(
        &self,
        peer: &RTCPeerConnection,
        id: &str,
    ) -> Result<BTreeMap<&'static str, Channel>> {
        let (sender, mut local) = mpsc::channel(64);
        peer.on_ice_candidate(Box::new(move |candidate| {
            let sender = sender.clone();
            Box::pin(async move {
                if let Some(candidate) = candidate
                    && let Ok(value) = candidate.to_json()
                    && let Ok(encoded) = serde_json::to_string(&value)
                {
                    let _ = sender.try_send(encoded);
                }
            })
        }));
        let mut channels = BTreeMap::new();
        for name in CHANNEL_NAMES {
            channels.insert(
                name,
                Channel::new(peer.create_data_channel(name, None).await?),
            );
        }

        let offer = peer.create_offer(None).await?;
        peer.set_local_description(offer.clone()).await?;
        let encoded = STANDARD.encode(serde_json::to_vec(&offer)?);
        self.request::<Value>(
            Method::PUT,
            &[id, "offer"],
            Some(json!({ "iceOffer": encoded })),
            None,
        )
        .await?;

        let answer = timeout(ANSWER_TIMEOUT, async {
            loop {
                if let Some(answer) = self
                    .request::<Answer>(Method::GET, &[id, "answer"], None, None)
                    .await?
                {
                    return Ok::<_, anyhow::Error>(answer);
                }
                sleep(Duration::from_millis(350)).await;
            }
        })
        .await
        .map_err(|_| {
            anyhow::anyhow!("The school printer server did not answer the Cloud Print request.")
        })??;
        let answer = STANDARD
            .decode(answer.ice_answer)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<RTCSessionDescription>(&bytes).ok())
            .context("PaperCut returned an invalid WebRTC answer.")?;
        // Parse through the WebRTC constructor so the SDP cache is filled.
        peer.set_remote_description(RTCSessionDescription::answer(answer.sdp)?)
            .await?;

        timeout(
            CONNECTION_TIMEOUT,
            self.connect_channels(peer, id, &channels, &mut local),
        )
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "The school printer server answered, but the encrypted connection timed out."
            )
        })??;
        Ok(channels)
    }

    async fn connect_channels(
        &self,
        peer: &RTCPeerConnection,
        id: &str,
        channels: &BTreeMap<&'static str, Channel>,
        local: &mut mpsc::Receiver<String>,
    ) -> Result<()> {
        let mut since = "0".to_owned();
        let mut received = HashSet::new();
        loop {
            match peer.connection_state() {
                RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => {
                    bail!("The encrypted connection to the school printer server failed.");
                }
                _ => {}
            }
            let candidates: Vec<_> = std::iter::from_fn(|| local.try_recv().ok()).collect();
            if !candidates.is_empty() {
                self.request::<Value>(
                    Method::POST,
                    &[id, "candidate"],
                    Some(json!({ "iceCandidates": candidates })),
                    None,
                )
                .await?;
            }
            if channels
                .values()
                .all(|c| c.data.ready_state() == RTCDataChannelState::Open)
            {
                return Ok(());
            }
            if let Some(reply) = self
                .request::<Candidates>(Method::GET, &[id, "servercandidates"], None, Some(&since))
                .await?
            {
                if let Some(value) = reply.updated {
                    since = value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_owned);
                }
                for candidate in reply.ice_candidates.unwrap_or_default() {
                    if received.insert(candidate.clone()) {
                        let decoded: RTCIceCandidateInit = serde_json::from_str(&candidate)
                            .ok()
                            .context("PaperCut returned an invalid WebRTC candidate.")?;
                        peer.add_ice_candidate(decoded).await?;
                    }
                }
            }
            sleep(Duration::from_millis(350)).await;
        }
    }

    pub async fn close(&self, connection: Connection) {
        let _ = connection.peer.close().await;
        self.delete(&connection.session).await;
    }

    async fn delete(&self, id: &str) {
        let _ = timeout(
            Duration::from_secs(2),
            self.request::<Value>(Method::DELETE, &[id], None, None),
        )
        .await;
    }
}

pub struct Connection {
    peer: RTCPeerConnection,
    channels: BTreeMap<&'static str, Channel>,
    session: String,
    _relays: Vec<Relay>,
    pub chunk_size: usize,
}

impl Connection {
    pub async fn exchange(&mut self, channel: &str, request: String) -> Result<Vec<u8>> {
        let channel = self
            .channels
            .get_mut(channel)
            .context("The Cloud Print channel is unavailable.")?;
        timeout(CONNECTION_TIMEOUT, channel.exchange(request))
            .await
            .context("The school printer server did not respond.")?
    }

    pub async fn upload(&self, file: &mut tokio::fs::File, size: u64) -> Result<()> {
        use tokio::io::AsyncReadExt;
        let channel = &self.channels["JOB"].data;
        let deadline = Instant::now() + Duration::from_secs(300);
        let mut remaining = size;
        let mut buffer = vec![0; self.chunk_size];
        while remaining > 0 {
            let amount = remaining.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..amount]).await?;
            while channel.buffered_amount().await > 1024 * 1024 {
                ensure!(
                    Instant::now() < deadline && channel.ready_state() == RTCDataChannelState::Open,
                    "The print transfer stopped."
                );
                sleep(Duration::from_millis(30)).await;
            }
            timeout(
                deadline.saturating_duration_since(Instant::now()),
                channel.send(&Bytes::copy_from_slice(&buffer[..amount])),
            )
            .await
            .context("The print transfer timed out.")??;
            remaining -= amount as u64;
        }
        while channel.buffered_amount().await != 0 {
            ensure!(
                Instant::now() < deadline && channel.ready_state() == RTCDataChannelState::Open,
                "The print transfer stopped before delivery was confirmed."
            );
            sleep(Duration::from_millis(30)).await;
        }
        Ok(())
    }
}

struct Channel {
    data: Arc<RTCDataChannel>,
    replies: mpsc::Receiver<DataChannelMessage>,
}

impl Channel {
    fn new(data: Arc<RTCDataChannel>) -> Self {
        let (sender, replies) = mpsc::channel(64);
        data.on_message(Box::new(move |message| {
            let sender = sender.clone();
            Box::pin(async move {
                let _ = sender.send(message).await;
            })
        }));
        Self { data, replies }
    }

    async fn exchange(&mut self, request: String) -> Result<Vec<u8>> {
        self.data.send_text(request).await?;
        let mut response = Vec::new();
        while let Some(message) = self.replies.recv().await {
            if message.is_string && message.data == Bytes::from_static(b"FINISH") {
                return Ok(response);
            }
            ensure!(
                response.len() + message.data.len() <= REPLY_LIMIT,
                "The school printer server returned too much data."
            );
            response.extend_from_slice(&message.data);
        }
        bail!("The school printer connection closed.")
    }
}
