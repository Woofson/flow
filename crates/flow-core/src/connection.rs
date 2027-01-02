//! The encrypted connection between a host and a client, over QUIC.
//!
//! Both sides prove who they are with their key while the connection is set up. A
//! client that the host has not approved is turned away before it can send or receive
//! anything, and a client does not talk to a host with another key than expected.

use std::{
    fmt, io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use flow_proto::{
    clipboard::Clip,
    control::{Capability, MAX_TEXT, Message, VERSION, Version},
    input::Input,
};
use quinn::{
    ConnectionError, Endpoint, EndpointConfig, SendDatagramError, TokioRuntime, TransportConfig,
    TransportErrorCode, VarInt,
    crypto::rustls::{HandshakeData, QuicClientConfig, QuicServerConfig},
};
use rustls::{
    AlertDescription, CertificateError, DigitallySignedStruct, DistinguishedName, SignatureScheme,
    client::{
        AlwaysResolvesClientRawPublicKeys, Resumption,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{
        CryptoProvider,
        aws_lc_rs::{self, kx_group::X25519MLKEM768},
        verify_tls13_signature_with_raw_key,
    },
    pki_types::{CertificateDer, ServerName, SubjectPublicKeyInfoDer, UnixTime},
    server::{
        AlwaysResolvesServerRawPublicKeys, NoServerSessionStorage,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
    version::TLS13,
};
use socket2::SockRef;
use tokio::time::{sleep, timeout};

use crate::{
    bitrate::Path,
    congestion,
    identity::{Fingerprint, Identity},
};

const PROTOCOL: &[u8] = b"flow";
/// For a client that has the code of a host, and nothing else yet.
const PAIRING: &[u8] = b"flow-pair";
/// Ends a connection with a client that is not approved.
const NOT_APPROVED: u32 = 1;
/// From the first packet until both sides have said hello.
const SETUP_LIMIT: Duration = Duration::from_secs(5);
/// Without any sign of life for this long, the connection is over.
const SILENCE_LIMIT: Duration = Duration::from_secs(5);
/// A packet counts as lost when this many later ones have arrived.
const REORDERED: u32 = 64;
const FAREWELL_LIMIT: Duration = Duration::from_secs(1);
const KEEP_ALIVE: Duration = Duration::from_secs(1);
/// Connections that can be waiting for `Host::next` at once.
const MAX_WAITING: usize = 64;
/// Room for a very large frame. The sender has to stop long before this is full.
const SEND_BUFFER: usize = 4 * 1024 * 1024;
/// Room for packets that the client has not taken from the system yet. Windows gives 64 kB,
/// which 50 Mbit/s fill in 10 ms, and throws away what does not fit.
const RECEIVE_BUFFER: usize = 4 * 1024 * 1024;

#[derive(Debug)]
pub enum Error {
    /// The address cannot be used on this computer.
    Address(io::Error),
    /// The other side did not answer in time.
    TimedOut,
    /// Seen by a client: the host has not approved this client.
    NotApproved,
    /// Seen by a client: the host shows no code.
    NotPairing,
    /// Seen by a host: this client is not approved. It claims to have this key, and
    /// was turned away before it had to prove that.
    UnknownClient(Fingerprint),
    /// The computer that answered has another key than the host should have.
    WrongHost(Fingerprint),
    /// The other side ended the connection and says why.
    Refused(String),
    /// The other side runs a version that this one does not understand.
    Version(Version),
    /// The other side sent something that is not allowed.
    Protocol(&'static str),
    /// The other side does not know this connection any more. It gave up during a long
    /// silence, or it was started again.
    Forgotten,
    /// The connection broke or was closed.
    Lost(ConnectionError),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Address(error) if error.kind() == io::ErrorKind::AddrInUse => {
                f.write_str("this address is in use already, maybe because the host is running")
            }
            Self::Address(error) => write!(f, "cannot use this address: {error}"),
            Self::TimedOut => write!(f, "the other computer did not answer in time"),
            Self::NotApproved => write!(f, "the host has not approved this computer"),
            Self::NotPairing => write!(f, "the host does not show a code at the moment"),
            Self::UnknownClient(key) => write!(f, "a client that is not approved, key {key}"),
            Self::WrongHost(key) => write!(f, "this is another host than expected, key {key}"),
            Self::Refused(reason) => write!(f, "refused: {reason}"),
            Self::Version(v) => {
                write!(
                    f,
                    "the other computer runs version {}.{}, ",
                    v.major, v.minor
                )?;
                write!(
                    f,
                    "which does not work with {}.{}",
                    VERSION.major, VERSION.minor
                )
            }
            Self::Protocol(what) => write!(f, "unexpected data: {what}"),
            Self::Forgotten => {
                write!(
                    f,
                    "there was silence for too long, or the other computer started again"
                )
            }
            Self::Lost(error) => write!(f, "the connection ended: {error}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<ConnectionError> for Error {
    fn from(error: ConnectionError) -> Self {
        let denied = TransportErrorCode::crypto(AlertDescription::AccessDenied.into());
        let other = TransportErrorCode::crypto(AlertDescription::NoApplicationProtocol.into());
        match error {
            ConnectionError::TimedOut => Self::TimedOut,
            ConnectionError::Reset => Self::Forgotten,
            ConnectionError::ConnectionClosed(close) if close.error_code == denied => {
                Self::NotApproved
            }
            ConnectionError::ConnectionClosed(close) if close.error_code == other => {
                Self::NotPairing
            }
            // The host itself sees it like this.
            ConnectionError::TransportError(e) if e.code == other => Self::NotPairing,
            ConnectionError::ApplicationClosed(close)
                if close.error_code == VarInt::from_u32(NOT_APPROVED) =>
            {
                Self::NotApproved
            }
            error => Self::Lost(error),
        }
    }
}

/// What this side tells the other one about itself.
#[derive(Clone, Debug)]
pub struct Offer {
    pub version: Version,
    pub capabilities: Vec<Capability>,
}

impl Offer {
    pub fn new(capabilities: Vec<Capability>) -> Self {
        Self {
            version: VERSION,
            capabilities,
        }
    }

    fn hello(&self) -> Message {
        Message::Hello {
            version: self.version,
            capabilities: self.capabilities.clone(),
        }
    }
}

/// The other side of a connection.
#[derive(Clone, Debug)]
pub struct Peer {
    pub key: Fingerprint,
    pub address: SocketAddr,
    pub version: Version,
    pub capabilities: Vec<Capability>,
}

/// A connection on which both sides have said hello.
pub struct Session {
    pub peer: Peer,
    /// What this side has offered to the other one.
    pub offered: Vec<Capability>,
    pub sender: Sender,
    pub receiver: Receiver,
    pub datagrams: Datagrams,
}

/// A connection on which only pairing is possible. The other side has shown its key, and is
/// not approved for that.
pub struct Stranger {
    pub key: Fingerprint,
    pub address: SocketAddr,
    pub sender: Sender,
    pub receiver: Receiver,
    pub datagrams: Datagrams,
}

/// Who has come to a host.
pub enum Visit {
    Session(Session),
    Pairing(Stranger),
}

/// What a client is offered, or `None` if it is not approved.
type Offers = dyn Fn(&Fingerprint) -> Option<Offer> + Send + Sync;
/// Whether the host shows a code.
type Pairs = dyn Fn() -> bool + Send + Sync;

/// Waits for clients.
pub struct Host {
    endpoint: Endpoint,
    identity: Identity,
    offers: Arc<Offers>,
    pairs: Arc<Pairs>,
}

impl Host {
    /// Offers the same to every client. `approved` is asked again for every connection.
    pub fn listen(
        address: SocketAddr,
        identity: Identity,
        offer: Offer,
        approved: impl Fn(&Fingerprint) -> bool + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        Self::listen_with(address, identity, move |key| {
            approved(key).then(|| offer.clone())
        })
    }

    /// Listens on `address` only. `offers` says what a client is offered, or nothing if it is
    /// not approved, and is asked again for every connection. Has to be called within a
    /// Tokio runtime.
    pub fn listen_with(
        address: SocketAddr,
        identity: Identity,
        offers: impl Fn(&Fingerprint) -> Option<Offer> + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        let offers: Arc<Offers> = Arc::new(offers);
        let (config, _) = host_config(&identity, &offers, false);
        let endpoint = Endpoint::server(config, address).map_err(Error::Address)?;
        Ok(Self {
            endpoint,
            identity,
            offers,
            pairs: Arc::new(|| false),
        })
    }

    /// Lets everybody in for pairing, and for nothing else, while `pairs` says so. It is
    /// asked again for every connection.
    pub fn pairs_while(mut self, pairs: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.pairs = Arc::new(pairs);
        self
    }

    pub fn address(&self) -> Result<SocketAddr, Error> {
        self.endpoint.local_addr().map_err(Error::Address)
    }

    /// The next computer that tries to connect. `None` after `close`.
    pub async fn next(&self) -> Option<Attempt> {
        let incoming = self.endpoint.accept().await?;
        let (config, claimed) = host_config(&self.identity, &self.offers, (self.pairs)());
        Some(Attempt {
            incoming,
            config,
            claimed,
            offers: self.offers.clone(),
        })
    }

    /// Ends all connections.
    pub fn close(&self) {
        self.endpoint
            .close(VarInt::from_u32(0), b"the host stopped");
    }
}

/// Somebody who wants to connect, and has not shown yet who they are.
pub struct Attempt {
    incoming: quinn::Incoming,
    config: quinn::ServerConfig,
    claimed: Rejected,
    offers: Arc<Offers>,
}

impl Attempt {
    pub fn address(&self) -> SocketAddr {
        self.incoming.remote_address()
    }

    /// As [`Self::meet`], for hosts that do not pair.
    pub async fn finish(self) -> Result<Session, Error> {
        match self.meet().await? {
            Visit::Session(session) => Ok(session),
            Visit::Pairing(_) => Err(Error::Protocol("pairing")),
        }
    }

    /// Lets the client in if it is approved, or if it wants to pair and may. Run this in a
    /// task of its own: a client can take its time, and must not hold up others.
    pub async fn meet(self) -> Result<Visit, Error> {
        let Self {
            incoming,
            config,
            claimed,
            offers,
        } = self;
        let setup = async {
            let connection = incoming.accept_with(Arc::new(config))?.await?;
            let key = peer_key(&connection)?;
            if protocol(&connection).as_deref() == Some(PAIRING) {
                let (send, receive) = connection.accept_bi().await?;
                return Ok(Visit::Pairing(Stranger::new(
                    connection, key, send, receive,
                )));
            }
            // The list may have changed since the check, which also lets everybody in while
            // the host pairs.
            let Some(offer) = offers(&key) else {
                connection.close(VarInt::from_u32(NOT_APPROVED), b"");
                return Err(Error::UnknownClient(key));
            };
            let (send, receive) = connection.accept_bi().await?;
            let (mut sender, mut receiver) = (Sender(send), Receiver::new(receive));
            let (version, capabilities) = receiver.hello().await?;
            if !offer.version.works_with(version) {
                let Version { major, minor } = offer.version;
                let reason = format!(
                    "the host runs version {major}.{minor} and the client {}.{}",
                    version.major, version.minor
                );
                sender.send(&Message::Refused { reason }).await?;
                let _ = sender.0.finish();
                // The client hangs up when it has read this.
                connection.closed().await;
                return Err(Error::Version(version));
            }
            sender.send(&offer.hello()).await?;
            let session = Session::new(connection, &offer, sender, receiver, version, capabilities);
            session.map(Visit::Session)
        };
        let result = timeout(SETUP_LIMIT, setup)
            .await
            .unwrap_or(Err(Error::TimedOut));
        result.map_err(|error| claimed.take().map_or(error, Error::UnknownClient))
    }
}

fn protocol(connection: &quinn::Connection) -> Option<Vec<u8>> {
    let data = connection.handshake_data()?;
    data.downcast::<HandshakeData>().ok()?.protocol
}

/// Who the other side is, which it has proved.
fn peer_key(connection: &quinn::Connection) -> Result<Fingerprint, Error> {
    let identity = connection.peer_identity();
    let keys = identity.and_then(|i| i.downcast::<Vec<CertificateDer<'static>>>().ok());
    let key = keys.and_then(|keys| Fingerprint::from_der(keys.first()?));
    key.ok_or(Error::Protocol("key"))
}

fn client_socket(address: SocketAddr) -> io::Result<UdpSocket> {
    let socket = UdpSocket::bind(address)?;
    // Linux gives less if its own limit is lower. A small buffer works too, so a system
    // that refuses is no reason to give up.
    let _ = SockRef::from(&socket).set_recv_buffer_size(RECEIVE_BUFFER);
    Ok(socket)
}

fn client_endpoint(address: SocketAddr) -> Result<Endpoint, Error> {
    let any = match address {
        SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        SocketAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let socket = client_socket(any).map_err(Error::Address)?;
    let runtime = Arc::new(TokioRuntime);
    Endpoint::new(EndpointConfig::default(), None, socket, runtime).map_err(Error::Address)
}

/// Connects to whatever host is at `address`, only for pairing. Its key says nothing until
/// it has shown that it knows the code.
pub async fn connect_to_pair(address: SocketAddr, identity: &Identity) -> Result<Stranger, Error> {
    let endpoint = client_endpoint(address)?;
    let (config, _) = client_config_for(identity, PAIRING, |_| true, provider());
    let connecting = endpoint.connect_with(config, address, "flow");
    let connection = connecting.map_err(|_| Error::Protocol("address"))?.await?;
    let key = peer_key(&connection)?;
    let (send, receive) = connection.open_bi().await?;
    Ok(Stranger::new(connection, key, send, receive))
}

impl Stranger {
    fn new(
        connection: quinn::Connection,
        key: Fingerprint,
        send: quinn::SendStream,
        receive: quinn::RecvStream,
    ) -> Self {
        Self {
            key,
            address: connection.remote_address(),
            sender: Sender(send),
            receiver: Receiver::new(receive),
            datagrams: Datagrams(connection),
        }
    }

    /// Sends the last message, and ends the connection when the other side has read it or
    /// takes too long.
    pub async fn end(mut self, message: &Message) {
        self.sender.last(message, &self.datagrams).await;
    }
}

/// Connects to the host at `address`, which must have the key `host`. Has to be called
/// within a Tokio runtime.
pub async fn connect(
    address: SocketAddr,
    host: Fingerprint,
    identity: &Identity,
    offer: &Offer,
) -> Result<Session, Error> {
    let endpoint = client_endpoint(address)?;
    let (config, other) = client_config(identity, host, provider());
    let setup = async {
        // The name is not used, because the key says who the host is.
        let connecting = endpoint.connect_with(config, address, "flow");
        let connecting = connecting.map_err(|_| Error::Protocol("address"))?;
        let connection = connecting.await?;
        let (send, receive) = connection.open_bi().await?;
        let (mut sender, mut receiver) = (Sender(send), Receiver::new(receive));
        sender.send(&offer.hello()).await?;
        // The host decides after the connection looks ready to us, so only its answer
        // shows that we are in.
        let (version, capabilities) = receiver.hello().await?;
        if !offer.version.works_with(version) {
            return Err(Error::Version(version));
        }
        Session::new(connection, offer, sender, receiver, version, capabilities)
    };
    let result = timeout(SETUP_LIMIT, setup)
        .await
        .unwrap_or(Err(Error::TimedOut));
    result.map_err(|error| other.take().map_or(error, Error::WrongHost))
}

impl Session {
    fn new(
        connection: quinn::Connection,
        offer: &Offer,
        sender: Sender,
        receiver: Receiver,
        version: Version,
        capabilities: Vec<Capability>,
    ) -> Result<Self, Error> {
        let peer = Peer {
            key: peer_key(&connection)?,
            address: connection.remote_address(),
            version,
            capabilities,
        };
        Ok(Self {
            peer,
            offered: offer.capabilities.clone(),
            sender,
            receiver,
            datagrams: Datagrams(connection),
        })
    }
}

impl Session {
    /// Ends the connection and tells the other side why.
    pub async fn refuse(mut self, reason: &str) {
        self.sender.refuse(reason, &self.datagrams).await;
    }
}

/// Sends control messages, which arrive in order and without gaps.
pub struct Sender(quinn::SendStream);

impl Sender {
    /// Says why the connection ends, and ends it when the other side has read that or
    /// takes too long.
    pub async fn refuse(&mut self, reason: &str, datagrams: &Datagrams) {
        let fits = |end: &usize| reason.is_char_boundary(*end);
        let end = (0..=reason.len().min(MAX_TEXT)).rev().find(fits);
        let reason = reason[..end.unwrap_or(0)].to_owned();
        self.last(&Message::Refused { reason }, datagrams).await;
    }

    async fn last(&mut self, message: &Message, datagrams: &Datagrams) {
        let farewell = async {
            if self.send(message).await.is_ok() {
                let _ = self.0.finish();
                let _ = self.0.stopped().await;
            }
        };
        let _ = timeout(FAREWELL_LIMIT, farewell).await;
        datagrams.close();
    }

    pub async fn send(&mut self, message: &Message) -> Result<(), Error> {
        let bytes = message
            .to_bytes()
            .map_err(|_| Error::Protocol("own message"))?;
        self.0.write_all(&bytes).await.map_err(|error| match error {
            quinn::WriteError::ConnectionLost(error) => error.into(),
            _ => Error::Protocol("the control stream was stopped"),
        })
    }
}

/// Receives control messages.
pub struct Receiver {
    stream: quinn::RecvStream,
    /// At most one message and one read more.
    buffer: Vec<u8>,
}

impl Receiver {
    fn new(stream: quinn::RecvStream) -> Self {
        Self {
            stream,
            buffer: Vec::new(),
        }
    }

    /// The next message that this version knows. Nothing is lost if this is cancelled,
    /// for example in `select!`.
    pub async fn next(&mut self) -> Result<Message, Error> {
        loop {
            match Message::parse(&self.buffer) {
                Ok(Some((message, len))) => {
                    self.buffer.drain(..len);
                    if !matches!(message, Message::Unknown(_)) {
                        return Ok(message);
                    }
                }
                Ok(None) => {
                    let mut data = [0; 4096];
                    let count = self
                        .stream
                        .read(&mut data)
                        .await
                        .map_err(|error| match error {
                            quinn::ReadError::ConnectionLost(error) => error.into(),
                            _ => Error::Protocol("the control stream was reset"),
                        })?;
                    let count = count.ok_or(Error::Protocol("the control stream ended"))?;
                    self.buffer.extend_from_slice(&data[..count]);
                }
                Err(_) => return Err(Error::Protocol("control message")),
            }
        }
    }

    async fn hello(&mut self) -> Result<(Version, Vec<Capability>), Error> {
        match self.next().await? {
            Message::Hello {
                version,
                capabilities,
            } => Ok((version, capabilities)),
            Message::Refused { reason } => Err(Error::Refused(reason)),
            _ => Err(Error::Protocol("something else than hello")),
        }
    }
}

/// Sends and receives single packets, which can get lost.
#[derive(Clone)]
pub struct Datagrams(quinn::Connection);

impl Datagrams {
    /// Never waits. If the network cannot keep up, the oldest unsent ones are dropped.
    pub fn send(&self, datagram: Vec<u8>) -> Result<(), Error> {
        self.0
            .send_datagram(datagram.into())
            .map_err(|error| match error {
                SendDatagramError::ConnectionLost(error) => error.into(),
                SendDatagramError::TooLarge => Error::Protocol("own datagram is too large"),
                _ => Error::Protocol("the other side takes no datagrams"),
            })
    }

    /// Nothing is lost if this is cancelled.
    pub async fn receive(&self) -> Result<impl AsRef<[u8]> + use<>, Error> {
        Ok(self.0.read_datagram().await?)
    }

    /// Opens the stream for keys and buttons. Only for clients, and only if the host has
    /// said that it takes input.
    pub(crate) async fn open_input(&self) -> Result<InputSender, Error> {
        let stream = self.0.open_uni().await?;
        // Keys must not wait behind anything else.
        let _ = stream.set_priority(1);
        Ok(InputSender(stream))
    }

    /// Waits until the client opens that stream.
    pub(crate) async fn accept_input(&self) -> Result<InputReceiver, Error> {
        Ok(InputReceiver {
            stream: self.0.accept_uni().await?,
            buffer: Vec::new(),
        })
    }

    /// Opens the stream for copied texts. Only for clients, and only if both sides have
    /// offered that.
    pub(crate) async fn open_clips(&self) -> Result<(ClipSender, ClipReceiver), Error> {
        Ok(self.clips(self.0.open_bi().await?))
    }

    /// Waits until the client opens that stream.
    pub(crate) async fn accept_clips(&self) -> Result<(ClipSender, ClipReceiver), Error> {
        Ok(self.clips(self.0.accept_bi().await?))
    }

    fn clips(
        &self,
        (send, receive): (quinn::SendStream, quinn::RecvStream),
    ) -> (ClipSender, ClipReceiver) {
        // Everything else comes first: a long text can wait.
        let _ = send.set_priority(-1);
        let sender = ClipSender {
            stream: send,
            network: self.clone(),
        };
        let receiver = ClipReceiver {
            stream: receive,
            buffer: Vec::new(),
        };
        (sender, receiver)
    }

    /// The largest datagram that fits now. It can change while connected.
    pub fn max_len(&self) -> usize {
        self.0.max_datagram_size().unwrap_or(0)
    }

    /// Bytes that were given to `send` and have not left this computer yet.
    pub fn unsent(&self) -> usize {
        SEND_BUFFER.saturating_sub(self.0.datagram_send_buffer_space())
    }

    /// What the network can take at the moment, as far as is known.
    pub fn path(&self) -> Path {
        let path = self.0.stats().path;
        Path {
            window: path.cwnd,
            travel: path.rtt,
        }
    }

    /// Packets that were sent so far, and how many of them were lost.
    pub fn packets(&self) -> (u64, u64) {
        let path = self.0.stats().path;
        (path.sent_packets, path.lost_packets)
    }

    /// Why the connection has ended, if it has.
    pub fn end_reason(&self) -> Option<Error> {
        self.0.close_reason().map(Error::from)
    }

    /// Ends the connection.
    pub fn close(&self) {
        self.0.close(VarInt::from_u32(0), b"");
    }

    /// Returns when the connection has ended, and why.
    pub async fn closed(&self) -> Error {
        self.0.closed().await.into()
    }
}

/// Sends keys and buttons, which arrive in order and without gaps.
pub(crate) struct InputSender(quinn::SendStream);

impl InputSender {
    pub async fn send(&mut self, input: &Input) -> Result<(), Error> {
        let bytes = input.to_bytes().map_err(|_| Error::Protocol("own input"))?;
        self.0.write_all(&bytes).await.map_err(|error| match error {
            quinn::WriteError::ConnectionLost(error) => error.into(),
            _ => Error::Protocol("the input stream was stopped"),
        })
    }
}

/// Receives keys and buttons.
pub(crate) struct InputReceiver {
    stream: quinn::RecvStream,
    /// At most one message and one read more.
    buffer: Vec<u8>,
}

impl InputReceiver {
    /// The next one that this version knows. Nothing is lost if this is cancelled.
    pub async fn next(&mut self) -> Result<Input, Error> {
        loop {
            match Input::parse(&self.buffer) {
                Ok(Some((input, len))) => {
                    self.buffer.drain(..len);
                    if !matches!(input, Input::Unknown(_)) {
                        return Ok(input);
                    }
                }
                Ok(None) => {
                    let mut data = [0; 1024];
                    let count = self.stream.read(&mut data).await;
                    let count = count.map_err(|error| match error {
                        quinn::ReadError::ConnectionLost(error) => error.into(),
                        _ => Error::Protocol("the input stream was reset"),
                    })?;
                    let count = count.ok_or(Error::Protocol("the input stream ended"))?;
                    self.buffer.extend_from_slice(&data[..count]);
                }
                Err(_) => return Err(Error::Protocol("input message")),
            }
        }
    }
}

/// So much of a long text leaves at once.
const CLIP_PIECE: usize = 8 * 1024;
/// The longest text takes about half a second with this many bytes per second.
const CLIP_RATE: f64 = 2e6;
const SLOWEST_CLIP_RATE: f64 = 5e4;

/// How long to wait after a piece of a long text. All of it at once would fill the network,
/// and the pictures would be late.
fn pause(path: Path) -> Duration {
    let possible = path.window as f64 / path.travel.as_secs_f64().max(1e-6);
    let rate = (possible / 4.0).clamp(SLOWEST_CLIP_RATE, CLIP_RATE);
    Duration::from_secs_f64(CLIP_PIECE as f64 / rate)
}

/// Sends what was copied.
pub(crate) struct ClipSender {
    stream: quinn::SendStream,
    network: Datagrams,
}

impl ClipSender {
    pub async fn send(&mut self, clip: &Clip) -> Result<(), Error> {
        let bytes = clip.to_bytes().map_err(|_| Error::Protocol("own text"))?;
        for (number, piece) in bytes.chunks(CLIP_PIECE).enumerate() {
            if number > 0 {
                sleep(pause(self.network.path())).await;
            }
            let sent = self.stream.write_all(piece).await;
            sent.map_err(|error| match error {
                quinn::WriteError::ConnectionLost(error) => error.into(),
                _ => Error::Protocol("the stream for copied texts was stopped"),
            })?;
        }
        Ok(())
    }
}

/// Receives what was copied.
pub(crate) struct ClipReceiver {
    stream: quinn::RecvStream,
    /// At most one message and one read more.
    buffer: Vec<u8>,
}

impl ClipReceiver {
    /// The next one. Nothing is lost if this is cancelled.
    pub async fn next(&mut self) -> Result<Clip, Error> {
        loop {
            match Clip::parse(&self.buffer) {
                Ok(Some((clip, len))) => {
                    self.buffer.drain(..len);
                    if self.buffer.is_empty() {
                        // A long text does not keep its memory.
                        self.buffer = Vec::new();
                    }
                    return Ok(clip);
                }
                Ok(None) => {
                    let mut data = [0; 16 * 1024];
                    let count = self.stream.read(&mut data).await;
                    let count = count.map_err(|error| match error {
                        quinn::ReadError::ConnectionLost(error) => error.into(),
                        _ => Error::Protocol("the stream for copied texts was reset"),
                    })?;
                    let ended = Error::Protocol("the stream for copied texts ended");
                    self.buffer.extend_from_slice(&data[..count.ok_or(ended)?]);
                }
                Err(_) => return Err(Error::Protocol("copied text")),
            }
        }
    }
}

fn transport() -> Arc<TransportConfig> {
    let mut config = TransportConfig::default();
    config.congestion_controller_factory(Arc::new(congestion::Config));
    config.datagram_send_buffer_size(SEND_BUFFER);
    // Packets that come in another order are not lost. By default, three later ones or an
    // eighth of the travel time are enough to give a packet up, and that would make a
    // slightly irregular network look like a full one.
    config.packet_threshold(REORDERED);
    config.time_threshold(1.5);
    // The control messages and the copied texts.
    config.max_concurrent_bidi_streams(VarInt::from_u32(2));
    // The client's keys and buttons. Clients ignore streams from a host.
    config.max_concurrent_uni_streams(VarInt::from_u32(1));
    config.keep_alive_interval(Some(KEEP_ALIVE));
    config.max_idle_timeout(Some(SILENCE_LIMIT.try_into().expect("a few seconds fit")));
    Arc::new(config)
}

/// Offers only a key exchange that resists quantum computers, so that recorded sessions
/// stay secret. It is combined with a proven older one: both would have to be broken.
fn provider() -> CryptoProvider {
    CryptoProvider {
        kx_groups: vec![X25519MLKEM768],
        ..aws_lc_rs::default_provider()
    }
}

/// A new one for every connection, so that each can tell which key it turned away.
/// While the host `pairs`, everybody gets this far, and is looked at again afterwards.
fn host_config(
    identity: &Identity,
    offers: &Arc<Offers>,
    pairs: bool,
) -> (quinn::ServerConfig, Rejected) {
    let rejected = Rejected::default();
    let offers = Arc::clone(offers);
    let check = Check {
        accept: Box::new(move |key| pairs || offers(key).is_some()),
        rejected: rejected.clone(),
    };
    let mut tls = rustls::ServerConfig::builder_with_provider(provider().into())
        .with_protocol_versions(&[&TLS13])
        .expect("the provider supports TLS 1.3")
        .with_client_cert_verifier(Arc::new(check))
        .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(
            identity.key.clone(),
        )));
    tls.alpn_protocols = vec![PROTOCOL.to_vec()];
    if pairs {
        tls.alpn_protocols.push(PAIRING.to_vec());
    }
    // A resumed session would skip the check, and let a removed client in again.
    tls.send_tls13_tickets = 0;
    tls.session_storage = Arc::new(NoServerSessionStorage {});
    let tls = QuicServerConfig::try_from(tls).expect("the provider has the first cipher");
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(tls));
    config
        .transport_config(transport())
        .max_incoming(MAX_WAITING);
    (config, rejected)
}

fn client_config(
    identity: &Identity,
    host: Fingerprint,
    provider: CryptoProvider,
) -> (quinn::ClientConfig, Rejected) {
    client_config_for(identity, PROTOCOL, move |key| *key == host, provider)
}

fn client_config_for(
    identity: &Identity,
    protocol: &[u8],
    accept: impl Fn(&Fingerprint) -> bool + Send + Sync + 'static,
    provider: CryptoProvider,
) -> (quinn::ClientConfig, Rejected) {
    let rejected = Rejected::default();
    let check = Check {
        accept: Box::new(accept),
        rejected: rejected.clone(),
    };
    let mut tls = rustls::ClientConfig::builder_with_provider(provider.into())
        .with_protocol_versions(&[&TLS13])
        .expect("the provider supports TLS 1.3")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(check))
        .with_client_cert_resolver(Arc::new(AlwaysResolvesClientRawPublicKeys::new(
            identity.key.clone(),
        )));
    tls.alpn_protocols = vec![protocol.to_vec()];
    tls.resumption = Resumption::disabled();
    let tls = QuicClientConfig::try_from(tls).expect("the provider has the first cipher");
    let mut config = quinn::ClientConfig::new(Arc::new(tls));
    config.transport_config(transport());
    (config, rejected)
}

/// The key that was turned away, if that is why a connection failed.
#[derive(Clone, Debug, Default)]
struct Rejected(Arc<Mutex<Option<Fingerprint>>>);

impl Rejected {
    fn set(&self, key: Fingerprint) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(key);
    }

    fn take(&self) -> Option<Fingerprint> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// Decides by the key alone who the other side is. That it really has the secret part
/// is checked by the signature, which rustls verifies for us.
struct Check {
    accept: Box<dyn Fn(&Fingerprint) -> bool + Send + Sync>,
    rejected: Rejected,
}

impl fmt::Debug for Check {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Check")
    }
}

impl Check {
    fn key(&self, der: &CertificateDer<'_>) -> Result<(), rustls::Error> {
        let key = Fingerprint::from_der(der).ok_or(CertificateError::BadEncoding)?;
        if (self.accept)(&key) {
            return Ok(());
        }
        self.rejected.set(key);
        Err(CertificateError::ApplicationVerificationFailure.into())
    }
}

fn verify_signature(
    message: &[u8],
    key: &CertificateDer<'_>,
    signature: &DigitallySignedStruct,
) -> Result<HandshakeSignatureValid, rustls::Error> {
    let algorithms = aws_lc_rs::default_provider().signature_verification_algorithms;
    let key = SubjectPublicKeyInfoDer::from(key.as_ref());
    verify_tls13_signature_with_raw_key(message, &key, signature, &algorithms)
}

/// Only TLS 1.3 is switched on, so this is never used.
fn no_tls12() -> Result<HandshakeSignatureValid, rustls::Error> {
    Err(rustls::Error::General("TLS 1.2 is not supported".into()))
}

impl ServerCertVerifier for Check {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.key(end_entity)
            .map(|()| ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        no_tls12()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ML_DSA_65]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

impl ClientCertVerifier for Check {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        self.key(end_entity)
            .map(|()| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        no_tls12()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ML_DSA_65]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use rustls::{
        crypto::{SupportedKxGroup, aws_lc_rs::kx_group},
        sign::CertifiedKey,
    };

    use super::*;

    fn identity() -> Identity {
        Identity::generate().unwrap().0
    }

    /// Shows the public key of `victim`, but only has a secret key of its own.
    fn impostor(victim: &Identity) -> Identity {
        let mut impostor = victim.clone();
        let own = identity().key.key.clone();
        impostor.key = Arc::new(CertifiedKey::new(victim.key.cert.clone(), own));
        impostor
    }

    /// What the host and the client get if both expect the key that they are shown.
    async fn meet(host: &Identity, client: &Identity) -> [Result<Session, Error>; 2] {
        let (offer, approved) = (Offer::new(Vec::new()), client.fingerprint());
        let local = (Ipv4Addr::LOCALHOST, 0).into();
        let listening = Host::listen(local, host.clone(), offer.clone(), move |k| *k == approved);
        let listening = listening.unwrap();
        let address = listening.address().unwrap();
        let (at_host, at_client) = tokio::join!(
            async { listening.next().await.unwrap().finish().await },
            connect(address, host.fingerprint(), client, &offer)
        );
        [at_host, at_client]
    }

    #[tokio::test]
    async fn knowing_a_public_key_is_not_enough() {
        let (host, client) = (identity(), identity());
        assert!(meet(&host, &client).await.iter().all(Result::is_ok));
        assert!(
            meet(&host, &impostor(&client))
                .await
                .iter()
                .all(Result::is_err)
        );
        assert!(
            meet(&impostor(&host), &client)
                .await
                .iter()
                .all(Result::is_err)
        );
    }

    #[test]
    fn the_client_has_as_much_room_for_packets_as_the_system_allows() {
        let any: SocketAddr = (Ipv4Addr::UNSPECIFIED, 0).into();
        let room = |socket: &UdpSocket| SockRef::from(socket).recv_buffer_size().unwrap();
        let ours = room(&client_socket(any).unwrap());
        let other = UdpSocket::bind(any).unwrap();
        assert!(ours >= room(&other));
        let _ = SockRef::from(&other).set_recv_buffer_size(RECEIVE_BUFFER);
        assert_eq!(ours, room(&other));
    }

    /// Whether a client that offers only this key exchange gets a connection.
    async fn connects_with(group: &'static dyn SupportedKxGroup) -> bool {
        let (host, client) = (identity(), identity());
        let local = (Ipv4Addr::LOCALHOST, 0).into();
        let listening = Host::listen(local, host.clone(), Offer::new(Vec::new()), |_| true);
        let listening = listening.unwrap();
        let address = listening.address().unwrap();
        let provider = CryptoProvider {
            kx_groups: vec![group],
            ..aws_lc_rs::default_provider()
        };
        let (config, _) = client_config(&client, host.fingerprint(), provider);
        let endpoint = Endpoint::client(local).unwrap();
        let connecting = endpoint.connect_with(config, address, "flow").unwrap();
        tokio::select! {
            result = connecting => result.is_ok(),
            _ = async { listening.next().await.unwrap().finish().await } => false,
        }
    }

    #[tokio::test]
    async fn only_a_quantum_resistant_key_exchange_is_accepted() {
        assert!(connects_with(X25519MLKEM768).await);
        for old in [kx_group::X25519, kx_group::SECP256R1, kx_group::SECP384R1] {
            assert!(!connects_with(old).await, "{old:?}");
        }
    }

    #[tokio::test]
    async fn a_huge_message_is_refused_when_it_is_announced() {
        let [at_host, at_client] = meet(&identity(), &identity()).await;
        let (mut at_host, mut at_client) = (at_host.unwrap(), at_client.unwrap());
        // 2 GB
        at_client
            .sender
            .0
            .write_all(&[0, 9, 0x80, 0, 0, 0])
            .await
            .unwrap();
        assert!(matches!(
            at_host.receiver.next().await,
            Err(Error::Protocol(_))
        ));
        assert!(at_host.receiver.buffer.len() <= 6);
    }
}
