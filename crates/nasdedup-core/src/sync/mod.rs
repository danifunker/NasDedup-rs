//! One machine's index in another's: what the two say to each other, and how each keeps its side.
//! There is no network here; `nasdedup-link` carries the messages.
//!
//! - **The state is sent, not its history.** The unit is a folder with everything directly in it.
//!   The agent keeps a digest of each as the hub has it, and sends those that differ now
//!   ([`send`]). The hub compares such a folder with its own rows, and ends, adds and updates
//!   what differs ([`take`]), as a scan would have. So sending anything twice changes nothing.
//! - **Batches** are numbered, and stored in one transaction with their number. The agent
//!   remembers the last one the hub confirmed. When the two disagree, because one
//!   of them has another database than before, everything is sent again.
//! - **On the hub** each computer's index is a database of its own, which only that computer's sync
//!   writes to. [`combine`] brings them and the hub's own together, by the same
//!   means, in one more: the reports read that one, and it can be made again from the others.
//! - **A volume belongs to one machine**, the first that sent or scanned it. Another that has it
//!   too, such as a drive that was moved, is told so and leaves it out.
//! - **Network shares are not sent**: the machine they are on sends its own files, and
//!   they would look like copies of themselves.
//! - **What is sent** is names, sizes, dates, owners and checksums, what is in archives, and of
//!   songs, videos, pictures and documents their tags or title and a fingerprint. Never the contents of a file.
//! - Copies on two machines are only found where both read them. So the hub answers with the
//!   sizes ([`wanted`]) of which it knows files elsewhere, and the agent's next comparison
//!   samples its files of these.

mod incoming;
mod others;
mod outgoing;
pub mod share;

use anyhow::{bail, Result};

use serde::{Deserialize, Serialize};

use crate::db::Db;

pub use incoming::{abandon, purge, senders, take, wanted, welcome, SenderRow};
pub use others::{keep_others, others, others_known, OtherCopy, OtherSize, Others};
pub use outgoing::{reset, send, want, Sent};

/// Raised when the messages change so that an older program would misread them.
pub const PROTOCOL: u32 = 8;

/// In the hub's combined index: which of the machines is the hub itself.
pub(crate) const OWN: &str = "own_machine";

/// In a copy of that index on another computer: which of the machines that computer is.
pub(crate) const VIEWER: &str = "viewer_machine";

/// Bring what changed in one machine's index into the combined one. `own` says that it is the
/// hub's own, whose marks count for all.
pub fn combine(
    from: &mut Db,
    machine: &str,
    own: bool,
    into: &mut Db,
    stopped: &dyn Fn() -> bool,
) -> Result<Sent> {
    if own {
        into.set_meta(OWN, machine)?;
    }
    let hello = from.conn.query_row(
        "SELECT hostname, os, arch, agent_version FROM machines WHERE machine_id = ?1",
        [machine],
        |r| {
            Ok(Hello {
                protocol: PROTOCOL,
                schema: crate::db::SCHEMA_VERSION,
                machine_id: machine.to_string(),
                hostname: r.get(0)?,
                os: r.get(1)?,
                arch: r.get(2)?,
                version: r.get(3)?,
                watch: false,
            })
        },
    )?;
    let (index, received) = match welcome(into, &hello)? {
        Welcome::Ready { index, received } => (index, received),
        Welcome::Refused(why) => bail!("{why}"),
    };
    let sent = send(
        from,
        &index,
        received,
        &mut |b| take(into, machine, &b),
        stopped,
    );
    abandon(into, machine)?;
    sent
}

/// What an agent opens with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub schema: u32,
    pub machine_id: String,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub version: String,
    /// It wants to hear when the hub's index changes, and sends nothing.
    pub watch: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Welcome {
    /// The index the hub has now, and the last batch of this agent in it.
    Ready {
        index: String,
        received: u64,
    },
    Refused(String),
}

/// From the agent, after it was welcomed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Say {
    Batch(Batch),
    /// Nothing is left to send.
    Finished {
        /// The digest of what the agent knows of other machines' copies.
        others: String,
        /// Samples of files it wants to be certain of: the hub reads its own ones in full.
        confirm: Vec<String>,
    },
    /// Of one that watches: say when the hub's index is another than this one. Its stamp, empty
    /// for none.
    Wait(String),
    /// Send it. The digests of the blocks this computer has follow, as they are.
    Fetch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply {
    /// The batch is stored, and is not needed again.
    Done(Done),
    /// To [`Say::Finished`].
    Finished(Box<Findings>),
    /// Copies on other machines, if [`Findings::others`] said so: several times, and an empty one
    /// last.
    Others(Box<Others>),
    Failed(String),
    /// To [`Say::Wait`]: nothing is new yet, so the line is alive.
    Still,
    /// To [`Say::Wait`]: the index has this stamp now.
    News(String),
    /// To [`Say::Wait`]: this computer may not have it.
    NotForYou,
    /// To [`Say::Fetch`]: the blocks that differ follow as they are, several to a message and
    /// each after its length, and an empty message last.
    Share {
        stamp: String,
        size: u64,
        total: String,
    },
}

/// What the hub knows once it has all of an agent's index.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Findings {
    /// Sizes of which it has files elsewhere: the agent samples its own of them.
    pub sizes: Vec<u64>,
    /// What the agent knows of other copies is old: they follow.
    pub others: bool,
    /// It still compares files of its own, so there may be more to say soon.
    pub more_soon: bool,
    /// It is still bringing the indexes together, so nothing above says anything yet.
    #[serde(default)]
    pub busy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    pub number: u64,
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Done {
    /// Volumes the hub does not take, and why.
    pub refused: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Part {
    /// Folders of this volume follow.
    Volume(Box<VolumeState>),
    Folder(FolderState),
    /// Rolled-up folders of a volume that stand out: their folder, name, reason and detail.
    Flags(String, Vec<(String, String, String, String)>),
    /// All of the volume's folders that differ were sent.
    VolumeDone(String),
    Listing(ListingState),
    /// The names behind the owners' IDs.
    Owners(Vec<(String, String)>),
}

/// A volume and its last scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeState {
    pub volume_id: String,
    pub identified: bool,
    pub label: Option<String>,
    pub filesystem: Option<String>,
    pub mount_point: Option<String>,
    pub capacity: Option<i64>,
    pub free: Option<i64>,
    pub detected_id: Option<String>,
    pub last_seen_at: Option<i64>,
    pub root_path: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub status: String,
    pub stats: Option<String>,
    pub error_count: i64,
    /// Path, kind and message; the first of them.
    pub errors: Vec<(String, String, String)>,
    pub rules_version: String,
    pub rules: String,
    pub space: Option<SpaceState>,
    pub permanent: bool,
    /// The user's marks of the reference set: folder, and whether it is part of it.
    pub marks: Vec<(String, bool)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceState {
    pub taken_at: i64,
    pub whole_volume: bool,
    pub capacity: Option<i64>,
    pub free: Option<i64>,
    pub scanned_bytes: i64,
    pub scanned_allocated: i64,
    /// Kind, detail, bytes, whether the scan includes it, and method.
    pub items: Vec<(String, String, Option<i64>, bool, String)>,
}

/// A folder as it is now. One that is gone has no entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderState {
    pub volume_id: String,
    pub path: String,
    pub sync_provider: Option<String>,
    pub entries: Vec<EntryState>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryState {
    pub name: String,
    pub kind: String,
    pub size: i64,
    pub allocated: Option<i64>,
    pub mtime_ns: Option<i64>,
    pub created_ns: Option<i64>,
    pub file_id: Option<String>,
    pub nlink: Option<i64>,
    pub owner: Option<String>,
    pub detected_type: Option<String>,
    #[serde(with = "hash")]
    pub content: Option<Vec<u8>>,
    pub crc32: Option<i64>,
    pub level: i64,
    /// Also of a folder whose last scan was cut short.
    pub incomplete: bool,
    pub note: Option<String>,
    /// Bytes, files and bytes on disk of a rolled-up folder.
    pub rollup: Option<(i64, i64, i64)>,
    #[serde(with = "hash")]
    pub sample: Option<Vec<u8>>,
    /// Glob, tag and reason.
    pub tags: Vec<(String, String, String)>,
}

/// What is in an archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListingState {
    #[serde(with = "hash")]
    pub content: Option<Vec<u8>>,
    pub handler: String,
    pub version: i64,
    pub expanded: i64,
    pub complete: bool,
    pub note: Option<String>,
    pub members: Vec<MemberState>,
    /// Of a song or document, which has no members.
    pub look: Option<crate::handler::Look>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberState {
    pub path: String,
    pub kind: String,
    pub size: i64,
    pub mtime_ns: Option<i64>,
    pub created_ns: Option<i64>,
    pub local_time: bool,
    pub crc32: Option<i64>,
    #[serde(with = "hash")]
    pub content: Option<Vec<u8>>,
    pub detected_type: Option<String>,
    pub note: Option<String>,
}

/// 32 bytes in hex, a quarter of what a list of numbers takes.
mod hash {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(hash: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        match hash {
            Some(hash) => s.serialize_some(&crate::hash::hex(hash)),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
        let Some(text) = Option::<String>::deserialize(d)? else {
            return Ok(None);
        };
        let byte = |i: usize| u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok();
        let bytes: Option<Vec<u8>> = (0..32).map(byte).collect();
        match bytes.filter(|_| text.len() == 64) {
            Some(bytes) => Ok(Some(bytes)),
            None => Err(serde::de::Error::custom("not a hash")),
        }
    }
}
