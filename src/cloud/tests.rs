use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use reqwest::StatusCode;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio::time::{Duration, timeout};
use webrtc::api::APIBuilder;
use webrtc::ice_transport::ice_candidate::RTCIceCandidateInit;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;

use super::*;

const PRINTER: &str = "Library / Color & Copy";
const INVITATION_TOKEN: &str =
    "header.eyJzdWIiOiJ0b2tlbkNyZWF0aW9uIiwic3J2IjoidGVzdC1zZXJ2ZXIifQ.signature";
const PRINT_TOKEN: &str = "header.eyJzdWIiOiJwcmludCJ9.signature";

#[test]
fn validates_cloud_link_scope_and_expiry() {
    let token = URL_SAFE_NO_PAD.encode(br#"{"sub":"tokenCreation","srv":"test-server","exp":1}"#);
    let expired = Url::parse(&format!(
        "https://mp.cloud.papercut.com/windows?token=header.{token}.signature"
    ))
    .unwrap();
    assert!(
        matches!(Invitation::parse(&expired), Err(error) if error.to_string().contains("expired"))
    );
    for link in [
        format!("mobilityprint://elsewhere.example/?token={INVITATION_TOKEN}"),
        format!("https://mp.cloud.papercut.com:444/?token={INVITATION_TOKEN}"),
        format!("mobilityprint://mp.cloud.papercut.com/?token={INVITATION_TOKEN}&token=duplicate"),
    ] {
        assert!(Invitation::parse(&Url::parse(&link).unwrap()).is_err());
    }
}

#[tokio::test]
async fn redeems_invitation_and_sends_only_an_accepted_job() -> Result<()> {
    let broker = Arc::new(Fixture::default());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = Url::parse(&format!("http://{}/", listener.local_addr()?))?;
    let fixture = broker.clone();
    let server = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            fixture.handle(stream).await.unwrap();
        }
    });

    let invite = Url::parse(&format!(
        "mobilityprint://mp.cloud.papercut.com/?token={INVITATION_TOKEN}"
    ))?;
    let mut printers = discover_at(Invitation::parse(&invite)?, &base).await?;
    assert_eq!(printers.len(), 1);
    let printer = printers.pop().unwrap();
    assert_eq!(printer.name, PRINTER);
    assert!(printer.authentication);
    let queue = printer.cloud.unwrap();
    let mut file = tempfile::tempfile()?;
    let pdf = [b"%PDF-1.7\n".as_slice(), &vec![b'X'; 48_001], b"\n%%EOF\n"].concat();
    file.write_all(&pdf)?;
    for password in ["wrong-password", "fixture-password"] {
        file.rewind()?;
        let details = job_details(
            &queue,
            PRINTER,
            "Library worksheet",
            2,
            "sides=two-sided-long-edge ColorModel=RGB print-color-mode=monochrome media=iso_a4_210x297mm",
            Some(("fixture-student".into(), Zeroizing::new(password.into()))),
            pdf.len() as u64,
        );
        let result = submit_at(&queue, &base, &mut file, details).await;
        if password == "wrong-password" {
            assert!(matches!(result, Err(error) if error.is::<JobAuthenticationRequired>()));
            assert!(broker.document.lock().await.is_empty());
        } else {
            result?;
        }
    }
    timeout(Duration::from_secs(3), async {
        while broker.document.lock().await.len() < pdf.len() {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert_eq!(*broker.document.lock().await, pdf);
    assert_eq!(broker.deleted.load(Ordering::Relaxed), 3);
    server.abort();
    Ok(())
}

#[derive(Default)]
struct Fixture {
    peer: Mutex<Option<RTCPeerConnection>>,
    answer: Mutex<String>,
    client_id: Mutex<String>,
    document: Arc<Mutex<Vec<u8>>>,
    deleted: AtomicUsize,
}

impl Fixture {
    async fn handle(&self, stream: TcpStream) -> Result<()> {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await?;
        let (method, path) = line.split_once(' ').unwrap();
        let method = method.to_owned();
        let path = path.split_whitespace().next().unwrap().to_owned();
        let mut content_length: Option<usize> = None;
        let mut bearer = String::new();
        let mut client = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).await? == 0 || line == "\r\n" {
                break;
            }
            let (key, value) = line.trim_end().split_once(':').unwrap();
            match key.to_ascii_lowercase().as_str() {
                "content-length" => content_length = Some(value.trim().parse()?),
                "authorization" => bearer = value.trim().strip_prefix("Bearer ").unwrap().into(),
                "x-papercut-client-id" => client = value.trim().into(),
                _ => {}
            }
        }
        let mut bytes = vec![0; content_length.unwrap_or_default()];
        reader.read_exact(&mut bytes).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        let root = "/client/v1/session";
        assert!(matches!(bearer.as_str(), INVITATION_TOKEN | PRINT_TOKEN));
        if bearer == INVITATION_TOKEN {
            self.client_id.lock().await.clone_from(&client);
        }
        assert_eq!(*self.client_id.lock().await, client);
        let route = path.strip_prefix(root).unwrap();
        let (status, response) = match (method.as_str(), route) {
            ("POST", "") if content_length.is_none() => (StatusCode::LENGTH_REQUIRED, json!({})),
            ("POST", "") => (
                StatusCode::OK,
                json!({"id":"fixture","iceConfig":{"servers":[],"maxChunkSize":5120}}),
            ),
            ("PUT", "/fixture/offer") => {
                self.offer(body).await?;
                (StatusCode::OK, json!({}))
            }
            ("GET", "/fixture/answer") => (
                StatusCode::OK,
                json!({"iceAnswer": *self.answer.lock().await}),
            ),
            ("POST", "/fixture/candidate") => {
                let peer = self.peer.lock().await;
                let peer = peer.as_ref().unwrap();
                for candidate in body["iceCandidates"].as_array().unwrap() {
                    let candidate: RTCIceCandidateInit =
                        serde_json::from_str(candidate.as_str().unwrap())?;
                    peer.add_ice_candidate(candidate).await?;
                }
                (StatusCode::OK, json!({}))
            }
            ("GET", path) if path.starts_with("/fixture/servercandidates?since=") => {
                (StatusCode::OK, json!({"iceCandidates":[],"updated":1}))
            }
            ("DELETE", "/fixture") => {
                self.deleted.fetch_add(1, Ordering::Relaxed);
                if let Some(peer) = self.peer.lock().await.take() {
                    peer.close().await?;
                }
                (StatusCode::OK, json!({}))
            }
            _ => panic!("unexpected broker request {method} {route}"),
        };
        let response = response.to_string();
        let mut stream = reader.into_inner();
        stream.write_all(format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len()
        ).as_bytes()).await?;
        Ok(())
    }

    async fn offer(&self, body: Value) -> Result<()> {
        let offer: RTCSessionDescription =
            serde_json::from_slice(&STANDARD.decode(body["iceOffer"].as_str().unwrap())?)?;
        let peer = APIBuilder::new()
            .build()
            .new_peer_connection(Default::default())
            .await?;
        let document = self.document.clone();
        peer.on_data_channel(Box::new(move |channel| {
            let document = document.clone();
            Box::pin(async move {
                let send = Arc::downgrade(&channel);
                channel.on_message(Box::new(move |message| {
                    let send = send.clone();
                    let document = document.clone();
                    Box::pin(async move {
                        let Some(channel) = send.upgrade() else { return };
                        let response = match channel.label() {
                            "TOKEN" => {
                                assert_eq!(message.data.as_ref(), INVITATION_TOKEN.as_bytes());
                                PRINT_TOKEN.into()
                            }
                            "PRINTER" => {
                                assert_eq!(message.data.as_ref(), PRINT_TOKEN.as_bytes());
                                json!([{"name":PRINTER,"authMode":"per-job","capabilities":{
                                    "mediaSizes":[{"name":"A4","widthMicrons":210000,"heightMicrons":297000,"isDefault":true}],
                                    "color":["STANDARD_COLOR","STANDARD_MONOCHROME"],
                                    "duplex":["NO_DUPLEX","LONG_EDGE"]
                                }}]).to_string()
                            }
                            "JOBDETAILS" => {
                                let details: Value = serde_json::from_slice(&message.data).unwrap();
                                let params = &details["params"];
                                assert_eq!(details["printerUrl"], "http://localhost:9163/printers/Library%20%2F%20Color%20%26%20Copy");
                                assert_eq!(details["printToken"], PRINT_TOKEN);
                                assert_eq!(details["printerUrl"], params["printerName"]);
                                assert_eq!(params["documentName"], "Library worksheet");
                                assert_eq!(params["copies"], "2");
                                assert_eq!(params["duplex"], "LONG_EDGE");
                                assert_eq!(params["color"], "STANDARD_COLOR");
                                assert_eq!(params["mediaWidthMicrons"], "210000");
                                assert_eq!(params["mediaHeightMicrons"], "297000");
                                assert_eq!(params["credentials"]["username"], "fixture-student");
                                if params["credentials"]["password"] == "fixture-password" { "{}".into() } else { "ERROR: Invalid password".into() }
                            }
                            "JOB" => {
                                assert!(!message.is_string);
                                assert!(message.data.len() <= 5120);
                                document.lock().await.extend_from_slice(&message.data);
                                return;
                            }
                            other => panic!("unexpected Cloud Print channel {other}"),
                        };
                        channel.send(&Bytes::from(response)).await.unwrap();
                        channel.send_text("FINISH").await.unwrap();
                    })
                }));
            })
        }));
        peer.set_remote_description(RTCSessionDescription::offer(offer.sdp)?)
            .await?;
        let mut gathered = peer.gathering_complete_promise().await;
        peer.set_local_description(peer.create_answer(None).await?)
            .await?;
        gathered.recv().await;
        *self.answer.lock().await = STANDARD.encode(serde_json::to_vec(
            &peer.local_description().await.unwrap(),
        )?);
        *self.peer.lock().await = Some(peer);
        Ok(())
    }
}
