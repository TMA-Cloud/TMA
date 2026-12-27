//! Who may use the drive. The NFS library answers every account on this computer alike, so its
//! server is reached through this one, which passes on only what the drive's owner asks.

use std::io;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio::task::JoinSet;

/// Requests and answers carry at most 128 KiB of a file.
const MAX_RECORD: usize = 4 * 1024 * 1024;
const LAST_FRAGMENT: u32 = 1 << 31;
const NFS: u32 = 100_003;
const AUTH_UNIX: u32 = 1;
const NFS3ERR_ACCES: u32 = 13;
/// How many empty attributes follow the status in a refusal, by NFSv3 procedure.
const ATTRIBUTES: [u8; 22] = [0, 0, 2, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 4, 3, 1, 1, 1, 1, 1, 2];

/// The big-endian numbers a request is made of.
struct Words<'a>(&'a [u8]);

impl Words<'_> {
    fn next(&mut self) -> Option<u32> {
        let (word, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(u32::from_be_bytes(*word))
    }

    /// Skip a string, which is filled up to whole numbers.
    fn skip_text(&mut self) -> Option<()> {
        let len = self.next()? as usize;
        self.0 = self.0.get(len.checked_next_multiple_of(4)?..)?;
        Some(())
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Verdict {
    Pass,
    /// Answer with this instead.
    Refuse(Vec<u8>),
    /// Not a request at all.
    Hangup,
}

/// The kernel names the account behind each request. Root is let through: it asks on the
/// owner's behalf, and could read the owner's files anyway.
pub(super) fn judge(record: &[u8], owner: u32) -> Verdict {
    let mut words = Words(record);
    let mut head = || Some([words.next()?, words.next()?, words.next()?, words.next()?, words.next()?, words.next()?]);
    let Some([xid, 0, _rpc, program, _version, procedure]) = head() else { return Verdict::Hangup };
    if program != NFS || procedure == 0 {
        return Verdict::Pass;
    }
    let mut asker = || {
        let (flavor, _len, _stamp) = (words.next()?, words.next()?, words.next()?);
        words.skip_text()?;
        words.next().filter(|_| flavor == AUTH_UNIX)
    };
    if asker().is_some_and(|uid| uid == owner || uid == 0) {
        return Verdict::Pass;
    }
    let Some(attributes) = ATTRIBUTES.get(procedure as usize) else { return Verdict::Hangup };
    // An accepted reply, no verifier, done; then the refusal itself.
    let mut answer = vec![xid, 1, 0, 0, 0, 0, NFS3ERR_ACCES];
    answer.resize(answer.len() + usize::from(*attributes), 0);
    Verdict::Refuse(answer.into_iter().flat_map(u32::to_be_bytes).collect())
}

/// One whole request or answer, which may come in pieces.
async fn read_record(from: &mut OwnedReadHalf) -> io::Result<Vec<u8>> {
    let mut record = Vec::new();
    loop {
        let header = from.read_u32().await?;
        let start = record.len();
        let end = start + (header & !LAST_FRAGMENT) as usize;
        if end > MAX_RECORD {
            return Err(io::ErrorKind::InvalidData.into());
        }
        record.resize(end, 0);
        from.read_exact(&mut record[start..]).await?;
        if header & LAST_FRAGMENT != 0 {
            return Ok(record);
        }
    }
}

async fn write_record(to: &Mutex<OwnedWriteHalf>, record: &[u8]) -> io::Result<()> {
    let header = LAST_FRAGMENT | record.len() as u32;
    // In one go: half a header would hold the rest back for a while.
    to.lock().await.write_all(&[&header.to_be_bytes(), record].concat()).await
}

async fn connection(client: TcpStream, server: u16, owner: u32) -> io::Result<()> {
    let server = TcpStream::connect(("127.0.0.1", server)).await?;
    client.set_nodelay(true)?;
    server.set_nodelay(true)?;
    let ((mut asks, client), (mut answers, server)) = (client.into_split(), server.into_split());
    let (client, server) = (Arc::new(Mutex::new(client)), Mutex::new(server));
    let requests = async {
        loop {
            let record = read_record(&mut asks).await?;
            match judge(&record, owner) {
                Verdict::Pass => write_record(&server, &record).await?,
                Verdict::Refuse(answer) => write_record(&client, &answer).await?,
                Verdict::Hangup => return Err(io::ErrorKind::InvalidData.into()),
            }
        }
    };
    let replies = async {
        loop {
            let record = read_record(&mut answers).await?;
            write_record(&client, &record).await?;
        }
    };
    tokio::select! {
        ended = requests => ended,
        ended = replies => ended,
    }
}

/// Take connections for the server on port `server` until dropped, and with it every connection.
pub(super) async fn run(listener: TcpListener, server: u16, owner: u32) {
    let mut open = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((client, _)) => {
                    open.spawn(connection(client, server, owner));
                }
                Err(err) => {
                    log::warn!("[drive] a connection was not taken: {err}");
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            },
            Some(_) = open.join_next() => {}
        }
    }
}
