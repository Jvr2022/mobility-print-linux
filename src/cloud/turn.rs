use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_rustls::{TlsConnector, rustls};
use url::Url;

pub struct RelayEndpoint {
    host: String,
    port: u16,
    tls: bool,
}

impl RelayEndpoint {
    pub fn parse(url: &str) -> Option<Self> {
        let (scheme, address) = url.split_once(':')?;
        if !matches!(scheme, "turn" | "turns") {
            return None;
        }
        let address = Url::parse(&format!("ice://{address}")).ok()?;
        let transport = address.query_pairs().find(|(key, _)| key == "transport");
        let tls = scheme == "turns";
        if !transport.map_or(tls, |(_, protocol)| protocol == "tcp") {
            return None;
        }
        let host = address.host_str()?.trim_matches(['[', ']']).to_owned();
        let port = address.port().unwrap_or(if tls { 5349 } else { 3478 });
        Some(Self { host, port, tls })
    }

    async fn connect(self, socket: UdpSocket) -> io::Result<()> {
        let tcp = timeout(
            Duration::from_secs(8),
            TcpStream::connect((self.host.as_str(), self.port)),
        )
        .await??;
        tcp.set_nodelay(true)?;
        if self.tls {
            let name =
                rustls::pki_types::ServerName::try_from(self.host).map_err(io::Error::other)?;
            let stream = timeout(Duration::from_secs(8), tls_config().connect(name, tcp)).await??;
            forward(socket, stream).await
        } else {
            forward(socket, tcp).await
        }
    }
}

pub struct Relay(JoinHandle<()>);

impl Relay {
    // webrtc-ice supports TURN over UDP. A loopback socket passes its TURN
    // datagrams to the broker's TCP or TLS relay with RFC 8656 framing.
    pub async fn open(endpoint: RelayEndpoint) -> io::Result<(Self, String)> {
        let socket = UdpSocket::bind("127.0.0.1:0").await?;
        let url = format!("turn:{}?transport=udp", socket.local_addr()?);
        let task = tokio::spawn(async move {
            let _ = endpoint.connect(socket).await;
        });
        Ok((Self(task), url))
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn tls_config() -> &'static TlsConnector {
    static CONFIG: OnceLock<TlsConnector> = OnceLock::new();
    CONFIG.get_or_init(|| {
        let mut roots = rustls::RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        let config = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        TlsConnector::from(Arc::new(config))
    })
}

async fn forward(socket: UdpSocket, stream: impl AsyncRead + AsyncWrite) -> io::Result<()> {
    let (mut reader, mut writer) = tokio::io::split(stream);
    let mut outbound = vec![0; 65_536];
    let client = loop {
        let (len, sender) = socket.recv_from(&mut outbound).await?;
        // ICE also sends STUN Binding probes to TURN addresses from a
        // separate socket. The Allocate request owns this TCP connection.
        if len >= 20 && outbound[..2] == [0, 3] && outbound[4..8] == [0x21, 0x12, 0xa4, 0x42] {
            write_frame(&mut writer, &outbound[..len]).await?;
            break sender;
        }
    };
    tokio::select! {
        result = forward_to_stream(&socket, client, writer, outbound) => result,
        result = forward_to_socket(&socket, client, &mut reader) => result,
    }
}

async fn forward_to_stream(
    socket: &UdpSocket,
    client: SocketAddr,
    mut writer: impl AsyncWrite + Unpin,
    mut outbound: Vec<u8>,
) -> io::Result<()> {
    loop {
        let (len, sender) = socket.recv_from(&mut outbound).await?;
        if sender == client {
            write_frame(&mut writer, &outbound[..len]).await?;
        }
    }
}

async fn forward_to_socket(
    socket: &UdpSocket,
    client: SocketAddr,
    reader: &mut (impl AsyncRead + Unpin),
) -> io::Result<()> {
    let mut inbound = vec![0; 65_556];
    loop {
        reader.read_exact(&mut inbound[..4]).await?;
        let (len, padding) = frame_size(&inbound[..4])?;
        reader.read_exact(&mut inbound[4..len + padding]).await?;
        socket.send_to(&inbound[..len], client).await?;
    }
}

fn frame_size(header: &[u8]) -> io::Result<(usize, usize)> {
    if header.len() < 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "short TURN frame",
        ));
    }
    let len = usize::from(u16::from_be_bytes([header[2], header[3]]));
    match header[0] >> 6 {
        0 => Ok((20 + len, 0)),
        1 => Ok((4 + len, (4 - len % 4) % 4)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid TURN frame",
        )),
    }
}

async fn write_frame(writer: &mut (impl AsyncWrite + Unpin), packet: &[u8]) -> io::Result<()> {
    let (len, padding) = frame_size(packet)?;
    if packet.len() < len || packet.len() > len + padding {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid TURN frame length",
        ));
    }
    writer.write_all(&packet[..len]).await?;
    writer.write_all(&[0; 3][..padding]).await
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn relays_turn_frames_for_the_allocation_socket() -> io::Result<()> {
        let tcp = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("turn:{}?transport=tcp", tcp.local_addr()?);
        let (_relay, local) = Relay::open(RelayEndpoint::parse(&url).unwrap()).await?;
        let address = local.trim_start_matches("turn:").split('?').next().unwrap();
        let probe = UdpSocket::bind("127.0.0.1:0").await?;
        let client = UdpSocket::bind("127.0.0.1:0").await?;
        let mut binding = [0; 20];
        binding[..8].copy_from_slice(&[0, 1, 0, 0, 0x21, 0x12, 0xa4, 0x42]);
        let mut allocate = binding;
        allocate[1] = 3;
        let mut response = binding;
        response[..2].copy_from_slice(&[1, 3]);

        timeout(Duration::from_secs(3), async {
            probe.send_to(&binding, address).await?;
            client.send_to(&allocate, address).await?;
            let (mut stream, _) = tcp.accept().await?;
            let mut received = [0; 20];
            stream.read_exact(&mut received).await?;
            assert_eq!(received, allocate);
            stream.write_all(&response).await?;
            assert_eq!(client.recv(&mut received).await?, response.len());
            assert_eq!(received, response);

            probe.send_to(&binding, address).await?;
            let frame = [0x40, 0, 0, 3, 10, 20, 30];
            client.send_to(&frame, address).await?;
            let mut padded = [0; 8];
            stream.read_exact(&mut padded).await?;
            assert_eq!(&padded[..7], &frame);
            assert_eq!(padded[7], 0);
            stream.write_all(&padded).await?;
            assert_eq!(client.recv(&mut received).await?, frame.len());
            assert_eq!(&received[..7], &frame);
            Ok(())
        })
        .await?
    }
}
