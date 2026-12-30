//! Lets a new client in with a short code.
//!
//! Whoever shows the code also checks it and writes the list of clients. The network part,
//! which strangers can reach, only passes a few messages on. It never learns the code, and on
//! an installed host it may not change the list. The two find each other through a file next
//! to the key, which only somebody who may change the list can write.

use std::{
    error::Error,
    fs,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{Mutex, PoisonError},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use flow_core::{
    connection::Stranger,
    identity::Fingerprint,
    pairing::{Code, EXCHANGE_LIMIT, LIFE, Role, TRIES, Token, Try, tidy_name},
    rights::Rights,
};
use flow_proto::control::Message;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};

use crate::{keys::Keys, system};

/// A token and a key, both as text.
const GREETING: usize = 128;
/// More than any message of this needs.
const MAX_MESSAGE: usize = 2048;
/// Clients that are looked at at once. Others have to try again.
const MAX_GUESTS: usize = 4;
/// While waiting for a client, this is how often to see whether the code is over.
const GLANCE: Duration = Duration::from_millis(100);
const BUSY: &str = "too many computers are pairing, try again";
const OVER: &str = "the code is not valid any more";
const WRONG: &str = "the code is wrong";

/// Where to find whoever shows a code.
struct Note {
    port: u16,
    token: Token,
    /// Seconds since 1970. If the program is killed, the file is still there.
    ends: u64,
}

fn seconds() -> u64 {
    let time = SystemTime::now().duration_since(UNIX_EPOCH);
    time.map_or(0, |time| time.as_secs())
}

impl Note {
    /// `None` if nobody shows a code.
    fn read(keys: &Keys) -> Option<Self> {
        let text = fs::read_to_string(keys.pairing()).ok()?;
        let mut words = text.split_whitespace();
        let note = Self {
            port: words.next()?.parse().ok()?,
            token: words.next()?.parse().ok()?,
            ends: words.next()?.parse().ok()?,
        };
        let now = seconds();
        // A clock that was changed must not make it last longer.
        let valid = now < note.ends && note.ends <= now + LIFE.as_secs();
        valid.then_some(note)
    }

    fn address(&self) -> SocketAddr {
        (Ipv4Addr::LOCALHOST, self.port).into()
    }
}

/// Whether somebody shows a code now.
pub fn is_open(keys: &Keys) -> bool {
    Note::read(keys).is_some()
}

/// For the network part: passes the messages of a client on to whoever shows the code, and
/// the answers back. Returns what to write down.
pub async fn relay(keys: &Keys, mut guest: Stranger) -> &'static str {
    let result = timeout(EXCHANGE_LIMIT, pass_on(keys, &mut guest)).await;
    match result {
        Ok(Ok(last)) => {
            let paired = matches!(last, Message::Proof(_));
            guest.end(&last).await;
            if paired { "paired" } else { "did not pair" }
        }
        Ok(Err(_)) | Err(_) => {
            let reason = "pairing was interrupted".to_owned();
            guest.end(&Message::Refused { reason }).await;
            "did not finish pairing"
        }
    }
}

/// Returns the last message for the client.
async fn pass_on(
    keys: &Keys,
    guest: &mut Stranger,
) -> Result<Message, Box<dyn Error + Send + Sync>> {
    let over = || Message::Refused {
        reason: OVER.into(),
    };
    let Some(note) = Note::read(keys) else {
        return Ok(over());
    };
    let Ok(mut desk) = tokio::net::TcpStream::connect(note.address()).await else {
        return Ok(over());
    };
    let greeting = format!("{}{}", note.token, guest.key);
    desk.write_all(greeting.as_bytes()).await?;
    let mut buffer = Vec::new();
    // Strictly in turns, so that nobody can fill anything.
    for last in [false, true] {
        let message = guest.receiver.next().await?;
        if !matches!(message, Message::Pair { .. } | Message::Proof(_)) {
            return Err("something else than pairing".into());
        }
        let bytes = message.to_bytes().map_err(|e| e.to_string())?;
        desk.write_all(&bytes).await?;
        let answer = loop {
            if let Some(answer) = take(&mut buffer)? {
                break answer;
            }
            let mut data = [0; 512];
            let count = desk.read(&mut data).await?;
            if count == 0 {
                return Err("nobody shows the code any more".into());
            }
            buffer.extend_from_slice(&data[..count]);
        };
        if last || matches!(answer, Message::Refused { .. }) {
            return Ok(answer);
        }
        guest.sender.send(&answer).await?;
    }
    unreachable!("the second answer is the last one")
}

/// The first whole message.
fn take(buffer: &mut Vec<u8>) -> io::Result<Option<Message>> {
    let wrong = |what| io::Error::new(io::ErrorKind::InvalidData, what);
    if buffer.len() > MAX_MESSAGE {
        return Err(wrong("a message is too long"));
    }
    let parsed = Message::parse(buffer).map_err(|_| wrong("not a message"))?;
    Ok(parsed.map(|(message, len)| {
        buffer.drain(..len);
        message
    }))
}

/// Who has paired, and what they may do now.
#[derive(Debug, PartialEq, Eq)]
pub struct Guest {
    pub key: Fingerprint,
    pub name: String,
    pub rights: Rights,
}

/// What to do with a client that knows the code.
pub struct Wishes {
    /// Instead of the name that the client has for itself.
    pub name: Option<String>,
    /// A client that is on the list already keeps its rights without this.
    pub rights: Option<Rights>,
}

struct State {
    tries: u32,
    rights: Option<Rights>,
    /// Set as soon as one has paired, or could have.
    result: Option<Result<Guest, String>>,
    /// Nobody gets in any more, whatever they know.
    over: bool,
}

impl State {
    fn is_over(&self) -> bool {
        self.over || self.tries == 0 || self.result.is_some()
    }
}

/// Shows that there is a code, and waits for the client that knows it. Dropping it ends that.
pub struct Desk {
    keys: Keys,
    host: Fingerprint,
    /// What clients call this host.
    name: String,
    /// What the user calls the client.
    wished: Option<String>,
    code: Code,
    token: Token,
    listener: TcpListener,
    file: PathBuf,
    end: Instant,
    state: Mutex<State>,
}

impl Desk {
    /// Fails if another one is open, or if this user may not change the list of clients.
    pub fn open(keys: &Keys, name: String, wishes: Wishes) -> Result<Self, Box<dyn Error>> {
        if let Some(note) = Note::read(keys)
            && TcpStream::connect(note.address()).is_ok()
        {
            return Err("this host shows a code already".into());
        }
        let host = keys.identity()?.fingerprint();
        // A list that cannot be read would only be noticed when the client is there.
        keys.clients()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let (token, file) = (Token::new(), keys.pairing());
        let end = Instant::now() + LIFE;
        let ends = seconds() + LIFE.as_secs();
        let note = format!("{} {token} {ends}\n", listener.local_addr()?.port());
        let _ = fs::remove_file(&file);
        let about = |e: io::Error| format!("{}: {e}", file.display());
        let mut created = system::create_private_file(&file).map_err(about)?;
        created.write_all(note.as_bytes()).map_err(about)?;
        Ok(Self {
            keys: keys.clone(),
            host,
            name: tidy_name(&name),
            wished: wishes.name,
            code: Code::new(),
            token,
            listener,
            file,
            end,
            state: Mutex::new(State {
                tries: TRIES,
                rights: wishes.rights,
                result: None,
                over: false,
            }),
        })
    }

    pub fn code(&self) -> &Code {
        &self.code
    }

    /// Changes what the client may do, until one has paired.
    pub fn allow(&self, rights: Rights) {
        self.state().rights = Some(rights);
    }

    /// How many wrong codes may still come.
    pub fn tries(&self) -> u32 {
        self.state().tries
    }

    pub fn left(&self) -> Duration {
        self.end.saturating_duration_since(Instant::now())
    }

    /// Ends the code at once.
    pub fn close(&self) {
        // Nobody who has the right code already gets in after this.
        self.state().over = true;
        // Another one may have come after this was closed.
        let ours = Note::read(&self.keys).is_none_or(|note| note.token.is(&self.token));
        if ours {
            let _ = fs::remove_file(&self.file);
        }
    }

    /// Returns the client that has paired, or why there is none. `stop` ends it early.
    pub fn wait(&self, stop: impl Fn() -> bool) -> Result<Guest, String> {
        thread::scope(|scope| {
            let mut guests = Vec::new();
            loop {
                if let Some(result) = self.result(stop()) {
                    return result;
                }
                guests.retain(|guest: &thread::ScopedJoinHandle<'_, ()>| !guest.is_finished());
                match self.listener.accept() {
                    Ok((stream, _)) if guests.len() < MAX_GUESTS => {
                        guests.push(scope.spawn(|| {
                            // Whatever went wrong, the client hears that it did not work.
                            let _ = self.receive(stream);
                        }));
                    }
                    Ok((mut stream, _)) => drop(refuse(&mut stream, BUSY)),
                    Err(_) => thread::sleep(Duration::from_millis(50)),
                }
            }
        })
    }

    /// How it has ended, if it has. Nobody gets in after that, not even somebody who is
    /// about to.
    fn result(&self, stopped: bool) -> Option<Result<Guest, String>> {
        let mut state = self.state();
        let result = if let Some(result) = state.result.take() {
            result
        } else if state.tries == 0 {
            Err(format!("there were {TRIES} wrong codes"))
        } else if Instant::now() >= self.end {
            Err("nobody has used the code in time".into())
        } else if stopped || state.over {
            Err("stopped".into())
        } else {
            return None;
        };
        state.over = true;
        Some(result)
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn receive(&self, stream: TcpStream) -> Result<(), Box<dyn Error>> {
        // Windows lets this inherit it from the listener.
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(GLANCE))?;
        stream.set_write_timeout(Some(EXCHANGE_LIMIT))?;
        let mut line = Line {
            desk: self,
            stream,
            buffer: Vec::new(),
            until: Instant::now() + EXCHANGE_LIMIT,
        };
        while line.buffer.len() < GREETING {
            line.more()?;
        }
        let greeting: Vec<_> = line.buffer.drain(..GREETING).collect();
        let (token, key) = str::from_utf8(&greeting)?
            .split_at_checked(GREETING / 2)
            .ok_or("no greeting")?;
        if !self.token.is(&token.parse()?) {
            return Err("this is not the network part".into());
        }
        let key: Fingerprint = key.parse()?;

        let Message::Pair { name, share } = line.next()? else {
            return Err("something else than pairing".into());
        };
        let (own, ours) = Try::begin(Role::Host, self.host, key, &self.code);
        let Some(proofs) = own.answer(&share) else {
            return Err("nonsense instead of a share".into());
        };
        let answer = Message::Pair {
            name: self.name.clone(),
            share: ours,
        };
        write(&mut line.stream, &answer)?;
        let Message::Proof(proof) = line.next()? else {
            return Err("something else than a proof".into());
        };
        let mut stream = line.stream;
        // From here to the end, only one at a time, so that nobody gets another try.
        let mut state = self.state();
        if state.is_over() || Instant::now() >= self.end {
            return Ok(refuse(&mut stream, OVER)?);
        }
        if !proofs.check(&proof) {
            state.tries -= 1;
            return Ok(refuse(&mut stream, WRONG)?);
        }
        let result = self
            .admit(key, &name, state.rights)
            .map_err(|e| e.to_string());
        let answer = match &result {
            Ok(_) => Message::Proof(proofs.own()),
            Err(_) => Message::Refused {
                reason: "the host could not write its list of clients".into(),
            },
        };
        let sent = write(&mut stream, &answer);
        state.result = Some(result);
        Ok(sent?)
    }

    fn admit(
        &self,
        key: Fingerprint,
        name: &str,
        rights: Option<Rights>,
    ) -> Result<Guest, Box<dyn Error>> {
        let known = self.keys.clients()?.into_iter().find(|c| c.key == key);
        let known = known.map(|c| c.name).filter(|name| !name.is_empty());
        let wished = self.wished.clone().or(known);
        let name = wished.unwrap_or_else(|| tidy_name(name));
        let rights = self.keys.approve(key, Some(&name), rights)?;
        Ok(Guest { key, name, rights })
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        self.close();
    }
}

/// What comes from one client.
struct Line<'a> {
    desk: &'a Desk,
    stream: TcpStream,
    buffer: Vec<u8>,
    /// However slowly it comes, no longer than this.
    until: Instant,
}

impl Line<'_> {
    fn next(&mut self) -> io::Result<Message> {
        loop {
            if let Some(message) = take(&mut self.buffer)? {
                return Ok(message);
            }
            self.more()?;
        }
    }

    /// Waits for more data, but not after the code is over.
    fn more(&mut self) -> io::Result<()> {
        let mut data = [0; 512];
        loop {
            if self.desk.state().is_over() {
                refuse(&mut self.stream, OVER)?;
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            if Instant::now() >= self.until {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match self.stream.read(&mut data) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(count) => {
                    self.buffer.extend_from_slice(&data[..count]);
                    return Ok(());
                }
                // The first two are the time limit, on Linux and on Windows.
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(e),
            }
        }
    }
}

fn write(stream: &mut TcpStream, message: &Message) -> io::Result<()> {
    let bytes = message.to_bytes();
    stream.write_all(&bytes.map_err(|_| io::ErrorKind::InvalidInput)?)
}

fn refuse(stream: &mut TcpStream, reason: &str) -> io::Result<()> {
    let reason = reason.to_owned();
    write(stream, &Message::Refused { reason })
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use flow_core::{
        connection::{Error as Lost, Host, Offer, Visit, connect, connect_to_pair},
        identity::Identity,
        pairing::pair,
    };
    use flow_proto::control::Capability;
    use tokio::runtime::Runtime;

    use super::*;

    fn identity() -> Identity {
        Identity::generate().unwrap().0
    }

    /// A host with a network part, and settings of its own.
    struct Place {
        keys: Keys,
        folder: PathBuf,
        address: SocketAddr,
        runtime: Runtime,
        host: Arc<Host>,
    }

    impl Place {
        fn new(name: &str) -> Self {
            let folder = format!("flow-pairing-{name}-{}", std::process::id());
            let folder = std::env::temp_dir().join(folder);
            let _ = fs::remove_dir_all(&folder);
            let keys = Keys::new(Some(folder.clone())).unwrap();
            let runtime = Runtime::new().unwrap();
            let inside = runtime.enter();
            let list = keys.clone();
            let offers = move |key: &Fingerprint| {
                let clients = list.clients().ok()?;
                let known = clients.iter().any(|c| c.key == *key);
                known.then(|| Offer::new(vec![Capability::HEVC]))
            };
            let local = (Ipv4Addr::LOCALHOST, 0).into();
            let host = Host::listen_with(local, keys.identity().unwrap(), offers).unwrap();
            let list = keys.clone();
            let host = Arc::new(host.pairs_while(move || is_open(&list)));
            let address = host.address().unwrap();
            let (accepting, list) = (host.clone(), keys.clone());
            runtime.spawn(async move {
                while let Some(attempt) = accepting.next().await {
                    let list = list.clone();
                    tokio::spawn(async move {
                        match attempt.meet().await {
                            Ok(Visit::Pairing(guest)) => drop(relay(&list, guest).await),
                            // Long enough for the client to notice.
                            Ok(Visit::Session(session)) => drop(session.datagrams.closed().await),
                            Err(_) => {}
                        }
                    });
                }
            });
            drop(inside);
            Self {
                keys,
                folder,
                address,
                runtime,
                host,
            }
        }

        fn desk(&self) -> Desk {
            let wishes = Wishes {
                name: None,
                rights: None,
            };
            Desk::open(&self.keys, "griffon".into(), wishes).unwrap()
        }

        fn pair(&self, client: &Identity, code: &Code) -> Result<String, Lost> {
            let paired = self
                .runtime
                .block_on(pair(self.address, client, "laptop", code))?;
            assert_eq!(paired.host, self.keys.identity().unwrap().fingerprint());
            Ok(paired.name)
        }

        fn connect(&self, client: &Identity) -> Result<(), Lost> {
            let host = self.keys.identity().unwrap().fingerprint();
            let offer = Offer::new(vec![]);
            let session = connect(self.address, host, client, &offer);
            self.runtime.block_on(session).map(|s| s.datagrams.close())
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            self.host.close();
            let _ = fs::remove_dir_all(&self.folder);
        }
    }

    fn other_than(code: &Code) -> Code {
        loop {
            let other = Code::new();
            if other != *code {
                return other;
            }
        }
    }

    fn reason(result: Result<String, Lost>) -> String {
        match result {
            Err(Lost::Refused(reason)) => reason,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_right_code_lets_a_client_in() {
        let place = Place::new("right");
        let client = identity();
        assert!(matches!(
            place.pair(&client, &Code::new()),
            Err(Lost::NotPairing)
        ));
        assert!(matches!(place.connect(&client), Err(Lost::NotApproved)));

        let desk = place.desk();
        // Only one at a time.
        let wishes = Wishes {
            name: None,
            rights: None,
        };
        assert!(Desk::open(&place.keys, String::new(), wishes).is_err());
        let guest = thread::scope(|scope| {
            let waiting = scope.spawn(|| desk.wait(|| false));
            // The code opens nothing else.
            assert!(matches!(place.connect(&client), Err(Lost::NotApproved)));
            assert_eq!(reason(place.pair(&client, &other_than(desk.code()))), WRONG);
            assert!(matches!(place.connect(&client), Err(Lost::NotApproved)));
            assert_eq!(place.pair(&client, desk.code()).unwrap(), "griffon");
            waiting.join().unwrap().unwrap()
        });
        assert_eq!(guest.key, client.fingerprint());
        assert_eq!(guest.name, "laptop");
        assert_eq!(guest.rights, Rights::ALL);
        place.connect(&client).unwrap();

        // It works once.
        let code = desk.code().clone();
        drop(desk);
        assert!(!place.keys.pairing().exists());
        assert!(matches!(
            place.pair(&identity(), &code),
            Err(Lost::NotPairing)
        ));
    }

    #[test]
    fn guessing_ends_after_a_few_tries_even_at_the_same_time() {
        let place = Place::new("guess");
        let desk = place.desk();
        let wrong = other_than(desk.code());
        let (answers, result) = thread::scope(|scope| {
            let waiting = scope.spawn(|| desk.wait(|| false));
            let guesses: Vec<_> = (0..12)
                .map(|_| scope.spawn(|| place.pair(&identity(), &wrong)))
                .collect();
            let answers: Vec<_> = guesses.into_iter().map(|g| g.join().unwrap()).collect();
            (answers, waiting.join().unwrap())
        });
        assert!(result.unwrap_err().contains("wrong codes"));
        let told = |a: &&Result<String, Lost>| matches!(a, Err(Lost::Refused(r)) if r == WRONG);
        assert_eq!(answers.iter().filter(told).count(), TRIES as usize);
        assert!(answers.iter().all(Result::is_err));
        // The right one comes too late.
        assert!(place.pair(&identity(), desk.code()).is_err());
        assert!(place.keys.clients().unwrap().is_empty());
    }

    #[test]
    fn a_code_ends_after_its_time() {
        let place = Place::new("late");
        let mut desk = place.desk();
        desk.end = Instant::now();
        assert!(desk.wait(|| false).unwrap_err().contains("in time"));
        // What a killed program leaves does not count for long, whatever the clock does.
        let token = Token::new();
        for (ends, open) in [
            (seconds() + 60, true),
            (seconds() - 1, false),
            (seconds() + 3600, false),
        ] {
            fs::write(place.keys.pairing(), format!("9 {token} {ends}\n")).unwrap();
            assert_eq!(is_open(&place.keys), open);
        }
        for damaged in ["", "9", "9 abc 5", "99999 1 1", "\u{0}\u{0}"] {
            fs::write(place.keys.pairing(), damaged).unwrap();
            assert!(!is_open(&place.keys), "{damaged:?}");
        }
    }

    #[test]
    fn a_computer_in_the_middle_gets_nothing() {
        let place = Place::new("middle");
        let (client, middle) = (identity(), identity());
        let desk = place.desk();
        let result = thread::scope(|scope| {
            let waiting =
                scope.spawn(|| desk.wait(|| place.keys.pairing().with_extension("stop").exists()));
            let result = place.runtime.block_on(async {
                let local = (Ipv4Addr::LOCALHOST, 0).into();
                let fake = Host::listen(local, middle.clone(), Offer::new(vec![]), |_| false);
                let fake = fake.unwrap().pairs_while(|| true);
                let address = fake.address().unwrap();
                let pass_on = async {
                    let Ok(Visit::Pairing(mut victim)) = fake.next().await.unwrap().meet().await
                    else {
                        panic!("the client wants to pair");
                    };
                    let mut host = connect_to_pair(place.address, &middle).await.unwrap();
                    loop {
                        let Ok(message) = victim.receiver.next().await else {
                            return;
                        };
                        host.sender.send(&message).await.unwrap();
                        let answer = host.receiver.next().await.unwrap();
                        let _ = victim.sender.send(&answer).await;
                    }
                };
                tokio::join!(pair(address, &client, "laptop", desk.code()), pass_on).0
            });
            fs::write(place.keys.pairing().with_extension("stop"), "").unwrap();
            assert!(waiting.join().unwrap().is_err());
            result
        });
        assert!(matches!(result, Err(Lost::Refused(reason)) if reason == WRONG));
        assert!(place.keys.clients().unwrap().is_empty());
    }

    #[test]
    fn a_client_that_pairs_again_gets_no_new_rights() {
        let place = Place::new("again");
        let client = identity();
        let watch = Some(Rights::WATCH);
        place
            .keys
            .approve(client.fingerprint(), Some("tv"), watch)
            .unwrap();
        let desk = place.desk();
        let guest = thread::scope(|scope| {
            let waiting = scope.spawn(|| desk.wait(|| false));
            place.pair(&client, desk.code()).unwrap();
            waiting.join().unwrap().unwrap()
        });
        assert_eq!((&*guest.name, guest.rights), ("tv", Rights::WATCH));
    }

    #[test]
    fn the_window_decides_until_the_end() {
        let place = Place::new("window");
        let client = identity();
        let desk = place.desk();
        desk.allow(Rights::ALL);
        desk.allow(Rights::WATCH);
        let guest = thread::scope(|scope| {
            let waiting = scope.spawn(|| desk.wait(|| false));
            place.pair(&client, desk.code()).unwrap();
            waiting.join().unwrap().unwrap()
        });
        assert_eq!(guest.rights, Rights::WATCH);
        assert_eq!(place.keys.clients().unwrap()[0].rights, Rights::WATCH);
        drop(desk);

        // After closing it, a code is worth nothing, although the program still runs.
        let desk = place.desk();
        desk.close();
        assert!(place.pair(&identity(), desk.code()).is_err());
        assert!(desk.wait(|| false).is_err());
        // An old one that ends later does not take the new one away.
        let new = place.desk();
        drop(desk);
        assert!(is_open(&place.keys));
        drop(new);
        assert_eq!(place.keys.clients().unwrap().len(), 1);
    }

    /// A client that has done everything but show that it knows the code.
    async fn almost(place: &Place, client: &Identity, code: &Code) -> (Stranger, Message) {
        let mut host = connect_to_pair(place.address, client).await.unwrap();
        let (ours, share) = Try::begin(Role::Client, client.fingerprint(), host.key, code);
        let name = "slow".into();
        let first = Message::Pair { name, share };
        host.sender.send(&first).await.unwrap();
        let Message::Pair { share, .. } = host.receiver.next().await.unwrap() else {
            panic!("the host has to answer");
        };
        let proof = Message::Proof(ours.answer(&share).unwrap().own());
        (host, proof)
    }

    #[test]
    fn nobody_gets_in_after_it_was_stopped_and_nobody_holds_it_up() {
        let place = Place::new("stop");
        let stop = AtomicBool::new(false);
        for late in [false, true] {
            let mut desk = place.desk();
            if late {
                desk.end = Instant::now() + Duration::from_secs(1);
            }
            stop.store(false, Ordering::Relaxed);
            thread::scope(|scope| {
                let waiting = scope.spawn(|| {
                    let result = desk.wait(|| stop.load(Ordering::Relaxed));
                    (result, Instant::now())
                });
                let client = identity();
                let meeting = almost(&place, &client, desk.code());
                let (mut host, proof) = place.runtime.block_on(meeting);
                stop.store(!late, Ordering::Relaxed);
                let ends = if late { desk.end } else { Instant::now() };
                thread::sleep(ends.saturating_duration_since(Instant::now()));
                thread::sleep(Duration::from_millis(300));
                let answer = place.runtime.block_on(async {
                    let _ = host.sender.send(&proof).await;
                    host.receiver.next().await
                });
                assert!(!matches!(answer, Ok(Message::Proof(_))), "{answer:?}");
                let (result, ended) = waiting.join().unwrap();
                assert!(result.is_err());
                assert!(ended - ends < Duration::from_secs(1), "{:?}", ended - ends);
            });
            assert!(place.keys.clients().unwrap().is_empty());
        }
    }

    #[test]
    fn strange_clients_change_nothing() {
        let place = Place::new("strange");
        let desk = place.desk();
        let guest = thread::scope(|scope| {
            let waiting = scope.spawn(|| desk.wait(|| false));
            let pair_message = || Message::Pair {
                name: "\u{202e}\n".repeat(99),
                share: [9; 32],
            };
            let nothing: Vec<Message> = Vec::new();
            place.runtime.block_on(async {
                for messages in [
                    nothing,
                    vec![Message::Proof([0; 32])],
                    vec![Message::Proof([0; 32]), pair_message()],
                    vec![pair_message(), pair_message()],
                    vec![Message::Refused {
                        reason: "x".repeat(1024),
                    }],
                    vec![
                        pair_message(),
                        Message::Refused {
                            reason: String::new(),
                        },
                    ],
                ] {
                    // Once with an end, and once without a word.
                    for polite in [true, false] {
                        let client = identity();
                        let mut host = connect_to_pair(place.address, &client).await.unwrap();
                        for message in &messages {
                            let _ = host.sender.send(message).await;
                        }
                        if polite {
                            while let Ok(answer) = host.receiver.next().await {
                                assert!(!matches!(answer, Message::Proof(_)));
                                if matches!(answer, Message::Refused { .. }) {
                                    break;
                                }
                            }
                        }
                        host.datagrams.close();
                    }
                }
            });
            assert!(place.keys.clients().unwrap().is_empty());
            assert_eq!(desk.tries(), TRIES);
            place.pair(&identity(), desk.code()).unwrap();
            waiting.join().unwrap()
        });
        assert_eq!(guest.unwrap().name, "laptop");
    }

    #[test]
    fn nonsense_at_the_desk_changes_nothing() {
        let place = Place::new("nonsense");
        let desk = place.desk();
        let note = Note::read(&place.keys).unwrap();
        let client = identity();
        let guest = thread::scope(|scope| {
            let waiting = scope.spawn(|| desk.wait(|| false));
            let key = client.fingerprint();
            let greeting = format!("{}{key}", note.token);
            let stranger = format!("{}{key}", Token::new());
            let share = Message::Pair {
                name: "x".into(),
                share: [2; 32],
            };
            let share = share.to_bytes().unwrap();
            let mut seed = 7_u32;
            for round in 0..60 {
                let mut stream = TcpStream::connect(note.address()).unwrap();
                let mut data = match round % 3 {
                    0 => [stranger.as_bytes(), &share].concat(),
                    1 => [greeting.as_bytes(), &share].concat(),
                    _ => [greeting.as_bytes(), &[0xff; 4000]].concat(),
                };
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let at = seed as usize % data.len();
                data[at] ^= 1 << (seed >> 29);
                let _ = stream.write_all(&data);
                let _ = stream.shutdown(std::net::Shutdown::Write);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.read_to_end(&mut Vec::new());
            }
            assert!(place.keys.clients().unwrap().is_empty());
            // None of that has used up a try.
            assert_eq!(desk.state().tries, TRIES);
            place.pair(&client, desk.code()).unwrap();
            waiting.join().unwrap()
        });
        assert_eq!(guest.unwrap().key, client.fingerprint());
    }
}
