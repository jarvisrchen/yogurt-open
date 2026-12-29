use crate::chat::{self, Role};
use crate::labels::{self, RemoteLabel};
use crate::meetings::{bundle_conn, bundle_value, get_conn};
use crate::{Meeting, MeetingRepo};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::HashSet;

/// A `cloud_hash` no content has, for a meeting the Cloud may hold in a version this Mac has not confirmed.
/// It counts as not pushed, and unlike `NULL` it makes the delete trigger leave a tombstone.
pub(crate) const UNCONFIRMED: &str = "unconfirmed";

#[derive(Debug, Clone)]
pub struct CloudOutgoing {
    /// `None` when this Mac recorded it.
    pub home: Option<String>,
    pub base: Option<i64>,
    /// Unix ms of the last change to what the body holds.
    pub edited_at: i64,
    pub body: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudTombstone {
    pub meeting_id: String,
    pub home: Option<String>,
    pub base: Option<i64>,
    pub deleted_at: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct RemoteVersion<'a> {
    pub home: &'a str,
    pub meeting_id: &'a str,
    pub seq: i64,
    /// `None` when a Yogurt from before two-way sync pushed it.
    pub edited_at: Option<i64>,
    /// `None` when the meeting was deleted.
    pub body: Option<&'a Value>,
}

/// The rows around a write, so the caller can bring the exported markdown in line.
#[derive(Debug, Clone)]
pub enum RemoteApplied {
    Unchanged,
    Written {
        before: Option<Box<Meeting>>,
        after: Box<Meeting>,
    },
    Deleted {
        before: Box<Meeting>,
    },
    /// This Mac has a change of its own that the push has to settle first.
    Waiting,
}

impl MeetingRepo {
    /// Marks a meeting never pushed as possibly in the Cloud, since the answer to the send can be lost and a deletion after that must still reach it.
    pub fn cloud_outgoing(&self, id: &str) -> Result<Option<CloudOutgoing>> {
        self.db.with_conn(|conn| {
            let Some(m) = get_conn(conn, id)? else {
                return Ok(None);
            };
            conn.execute(
                "UPDATE meetings SET cloud_hash = ?2 WHERE id = ?1 AND cloud_hash IS NULL",
                [id, UNCONFIRMED],
            )?;
            let chat = chat::list_conn(conn, id)?;
            let (home, base) = conn.query_row(
                "SELECT cloud_device, cloud_seq FROM meetings WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok(Some(CloudOutgoing {
                home,
                base,
                edited_at: edited_at(&m, &chat),
                body: bundle_value(&m, &chat),
            }))
        })
    }

    /// Whether [`Self::apply_remote`] could do anything with this version, decided without its body.
    /// `own` is this Mac's device id, which a home may name instead of being `None`. `open` is every device with two-way sync on, `own` included.
    pub fn wants_remote(
        &self,
        own: &str,
        open: &HashSet<String>,
        home: &str,
        meeting_id: &str,
        seq: i64,
    ) -> Result<bool> {
        self.db.with_conn(|conn| {
            Ok(match CloudRow::read(conn, own, meeting_id)? {
                None => true,
                Some(row) if row.home == home => row.seq != Some(seq),
                Some(row) => {
                    row.hash.is_none()
                        || home < row.home.as_str()
                        || follows(&row.home, own, open, home)
                }
            })
        })
    }

    /// Checks for local changes and writes in one transaction. `hash` is the one a push compares bodies by.
    pub fn apply_remote(
        &self,
        own: &str,
        open: &HashSet<String>,
        v: &RemoteVersion<'_>,
        hash: &dyn Fn(&Value) -> String,
    ) -> Result<RemoteApplied> {
        self.db.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            let applied = apply_conn(&tx, own, open, v, hash)
                .with_context(|| format!("apply cloud version of meeting {}", v.meeting_id))?;
            tx.commit()?;
            Ok(applied)
        })
    }

    /// Records that the Cloud has the version with this hash. `seq` is `None` when the Cloud kept another version, so the next pull still takes that one.
    /// Leaves `updated_at` alone, since a push is not an edit and that time decides conflicts.
    /// A meeting deleted here while its push was in flight has a tombstone, which learns this `seq`.
    pub fn cloud_stored(
        &self,
        id: &str,
        home: Option<&str>,
        hash: &str,
        seq: Option<i64>,
    ) -> Result<()> {
        self.db.with_conn(|conn| {
            let n = conn.execute(
                "UPDATE meetings SET cloud_device = ?2, cloud_hash = ?3, cloud_seq = COALESCE(?4, cloud_seq) WHERE id = ?1",
                params![id, home, hash, seq],
            )?;
            if n == 0 {
                conn.execute(
                    "INSERT INTO cloud_deleted (meeting_id, cloud_device, cloud_seq, deleted_at) VALUES (?1, ?2, ?3, ?4) \
                     ON CONFLICT(meeting_id) DO UPDATE SET cloud_seq = COALESCE(excluded.cloud_seq, cloud_seq) \
                     WHERE cloud_device IS excluded.cloud_device",
                    params![id, home, seq, now_ms()],
                )?;
            }
            Ok(())
        })
    }

    /// Makes a meeting whose home was purged from the Cloud this Mac's own, never pushed.
    pub fn cloud_rehome(&self, id: &str) -> Result<()> {
        self.db
            .with_conn(|conn| set_cloud(conn, id, None, None, None))
    }

    pub fn forget_unknown_homes(&self, known: &HashSet<String>) -> Result<usize> {
        self.db.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let homes: Vec<String> = tx
                .prepare("SELECT DISTINCT cloud_device FROM meetings WHERE cloud_device IS NOT NULL")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let mut n = 0;
            for home in homes.iter().filter(|h| !known.contains(*h)) {
                n += tx.execute(
                    "UPDATE meetings SET cloud_device = NULL, cloud_hash = NULL, cloud_seq = NULL WHERE cloud_device = ?1",
                    [home],
                )?;
            }
            tx.commit()?;
            Ok(n)
        })
    }

    /// Forgets the pending deletions of other Macs' meetings, so what was cleared out here while sync was off on this Mac never reaches them. Returns how many.
    pub fn drop_foreign_tombstones(&self) -> Result<usize> {
        self.db.with_conn(|conn| {
            Ok(conn.execute(
                "DELETE FROM cloud_deleted WHERE cloud_device IS NOT NULL",
                [],
            )?)
        })
    }

    /// How many copies of other Macs' meetings have an edit the Cloud lacks and a home outside `open`, so no push sends it.
    /// Pass an empty `open` when sync is off on this Mac. Builds a bundle for each such copy.
    pub fn kept_local(
        &self,
        own: &str,
        open: &HashSet<String>,
        hash: &dyn Fn(&Value) -> String,
    ) -> Result<usize> {
        let mut n = 0;
        for (id, home, stored) in self.cloud_hashes()? {
            if home.is_none_or(|h| h == own || open.contains(&h)) {
                continue;
            }
            if let Some(body) = self.meeting_bundle(&id)? {
                n += usize::from(stored != Some(hash(&body)));
            }
        }
        Ok(n)
    }

    pub fn cloud_tombstones(&self) -> Result<Vec<CloudTombstone>> {
        self.db.with_conn(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT meeting_id, cloud_device, cloud_seq, deleted_at FROM cloud_deleted ORDER BY meeting_id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(CloudTombstone {
                    meeting_id: r.get(0)?,
                    home: r.get(1)?,
                    base: r.get(2)?,
                    deleted_at: r.get(3)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Leaves a newer deletion of the same id in place.
    pub fn clear_cloud_tombstone(&self, t: &CloudTombstone) -> Result<()> {
        self.db.with_conn(|conn| {
            conn.execute(
                "DELETE FROM cloud_deleted WHERE meeting_id = ?1 AND deleted_at = ?2",
                params![t.meeting_id, t.deleted_at],
            )?;
            Ok(())
        })
    }

    /// An unconfirmed meeting stays this Mac's own, or it would never upload if the Cloud does not have it.
    pub fn separate_cloud(&self, old_device: &str) -> Result<usize> {
        self.db.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let n = tx.execute(
                "UPDATE meetings SET cloud_device = ?1 WHERE cloud_device IS NULL AND cloud_hash <> ?2",
                [old_device, UNCONFIRMED],
            )?;
            tx.execute(
                "UPDATE cloud_deleted SET cloud_device = ?1 WHERE cloud_device IS NULL",
                [old_device],
            )?;
            tx.commit()?;
            Ok(n)
        })
    }
}

struct CloudRow {
    home: String,
    seq: Option<i64>,
    hash: Option<String>,
}

impl CloudRow {
    fn read(conn: &Connection, own: &str, id: &str) -> Result<Option<Self>> {
        Ok(conn
            .query_row(
                "SELECT COALESCE(cloud_device, ?2), cloud_seq, cloud_hash FROM meetings WHERE id = ?1",
                [id, own],
                |r| {
                    Ok(Self {
                        home: r.get(0)?,
                        seq: r.get(1)?,
                        hash: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }
}

/// Whether another Mac's meeting leaves home `from`, which is off, for `to`, which is on, as when its Mac reconnected under a new id.
fn follows(from: &str, own: &str, open: &HashSet<String>, to: &str) -> bool {
    from != own && !open.contains(from) && open.contains(to)
}

fn edited_at(m: &Meeting, chat: &[chat::ChatMessage]) -> i64 {
    let updated_at = m.updated_at.timestamp_millis();
    chat.last()
        .map_or(updated_at, |c| c.created_at.max(updated_at))
}

fn set_cloud(
    conn: &Connection,
    id: &str,
    home: Option<&str>,
    hash: Option<&str>,
    seq: Option<i64>,
) -> Result<()> {
    conn.execute(
        "UPDATE meetings SET cloud_device = ?2, cloud_hash = ?3, cloud_seq = ?4 WHERE id = ?1",
        params![id, home, hash, seq],
    )?;
    Ok(())
}

fn apply_conn(
    conn: &Connection,
    own: &str,
    open: &HashSet<String>,
    v: &RemoteVersion<'_>,
    hash: &dyn Fn(&Value) -> String,
) -> Result<RemoteApplied> {
    let id = v.meeting_id;
    let home = Some(v.home).filter(|h| *h != own);
    let write = |before: Option<Meeting>, body: RemoteBody| -> Result<RemoteApplied> {
        let renamed: Vec<_> = body
            .labels
            .iter()
            .map(|l| (l.id.clone(), l.renamed_at))
            .collect();
        body.write(conn, id, v.edited_at)?;
        let after = get_conn(conn, id)?.context("written meeting vanished")?;
        let newer_label = after.labels.iter().any(|l| {
            renamed
                .iter()
                .any(|(id, at)| *id == l.id && l.renamed_at > *at)
        });
        let stored = match v.body.filter(|_| newer_label) {
            // Leaves the copy to be pushed, so a label renamed here reaches the Mac that sent the old name.
            Some(remote) => hash(remote),
            // The copy's own hash, because its labels can have other ids here than in the Cloud.
            None => hash(&bundle_conn(conn, &after)?),
        };
        set_cloud(conn, id, home, Some(&stored), Some(v.seq))?;
        Ok(RemoteApplied::Written {
            before: before.map(Box::new),
            after: Box::new(after),
        })
    };

    let Some(mut row) = CloudRow::read(conn, own, id)? else {
        let Some(body) = v.body else {
            return Ok(RemoteApplied::Unchanged);
        };
        let deleted_from: Option<String> = conn
            .query_row(
                "SELECT COALESCE(cloud_device, ?2) FROM cloud_deleted WHERE meeting_id = ?1",
                [id, own],
                |r| r.get(0),
            )
            .optional()?;
        let Some(deleted_from) = deleted_from else {
            return write(None, RemoteBody::parse(body, id)?);
        };
        // A home that is off never takes the deletion, so this version would wait for it forever.
        if follows(&deleted_from, own, open, v.home) {
            conn.execute(
                "UPDATE cloud_deleted SET cloud_device = ?2, cloud_seq = NULL WHERE meeting_id = ?1",
                params![id, home],
            )?;
        }
        return Ok(RemoteApplied::Waiting);
    };

    let moved = row.home != v.home;
    if moved {
        // A deletion under another home, such as the one this Mac had before a disconnect, is not about this copy.
        if v.body.is_none() {
            return Ok(RemoteApplied::Unchanged);
        }
        if row.hash.is_some() && !follows(&row.home, own, open, v.home) {
            if v.home > row.home.as_str() {
                return Ok(RemoteApplied::Unchanged);
            }
            conn.execute(
                "INSERT OR REPLACE INTO cloud_deleted (meeting_id, cloud_device, cloud_seq, deleted_at) \
                 SELECT id, cloud_device, cloud_seq, ?2 FROM meetings WHERE id = ?1",
                params![id, now_ms()],
            )?;
        }
        set_cloud(conn, id, home, Some(UNCONFIRMED), None)?;
        // `row.hash` stays, to tell below whether the copy had a change of its own.
        row.seq = None;
    }
    if row.seq == Some(v.seq) {
        return Ok(RemoteApplied::Unchanged);
    }
    if row.seq > Some(v.seq) {
        // The Cloud went back to a backup, so its version can be older than this copy, and the push settles which is newer.
        set_cloud(conn, id, home, Some(UNCONFIRMED), None)?;
        (row.seq, row.hash) = (None, None);
    }

    let remote = v.body.map(|b| RemoteBody::parse(b, id)).transpose()?;
    if remote.is_none() && v.edited_at.is_none() {
        // An older Yogurt marks every meeting it does not have as deleted, so the next push puts this one back.
        set_cloud(conn, id, home, Some(UNCONFIRMED), Some(v.seq))?;
        return Ok(RemoteApplied::Unchanged);
    }

    let before = get_conn(conn, id)?.context("meeting vanished")?;
    let chat = chat::list_conn(conn, id)?;
    let local_hash = hash(&bundle_value(&before, &chat));
    if let Some(remote_hash) = v.body.map(hash) {
        if remote_hash == local_hash {
            set_cloud(conn, id, home, Some(&local_hash), Some(v.seq))?;
            return Ok(RemoteApplied::Unchanged);
        }
        if row.hash.as_ref() == Some(&remote_hash) {
            set_cloud(conn, id, home, Some(&remote_hash), Some(v.seq))?;
        }
    }
    // The old home can have had an edit the new one never saw, so there the push settles which is newer.
    let newer_here = moved && v.edited_at.is_none_or(|at| at < edited_at(&before, &chat));
    if row.hash != Some(local_hash) || newer_here {
        return Ok(RemoteApplied::Waiting);
    }
    match remote {
        Some(body) => write(Some(before), body),
        None => {
            // Without a hash the delete trigger leaves no tombstone.
            set_cloud(conn, id, home, None, None)?;
            conn.execute("DELETE FROM meetings WHERE id = ?1", [id])?;
            Ok(RemoteApplied::Deleted {
                before: Box::new(before),
            })
        }
    }
}

#[derive(Deserialize)]
struct RemoteChat {
    id: String,
    role: Role,
    content: String,
    created_at: i64,
}

/// What [`bundle_value`] wrote on another Mac.
struct RemoteBody {
    meeting: Meeting,
    labels: Vec<RemoteLabel>,
    chat: Vec<RemoteChat>,
}

impl RemoteBody {
    fn parse(body: &Value, id: &str) -> Result<Self> {
        #[derive(Deserialize)]
        struct Raw {
            v: i64,
            meeting: Map<String, Value>,
            chat: Vec<RemoteChat>,
        }
        let mut raw = Raw::deserialize(body).context("read meeting body")?;
        ensure!(raw.v == 1, "meeting body has unknown version {}", raw.v);
        // serde reads a missing Option as None, which would clear the column.
        for key in ["ended_at", "enriched_md"] {
            ensure!(raw.meeting.contains_key(key), "meeting body has no {key}");
        }
        let labels = raw
            .meeting
            .remove("labels")
            .context("meeting body has no labels")?;
        let created_at = raw.meeting.get("created_at").cloned().unwrap_or_default();
        raw.meeting.insert("updated_at".into(), created_at);
        let meeting: Meeting =
            serde_json::from_value(Value::Object(raw.meeting)).context("read meeting body")?;
        ensure!(meeting.id == id, "meeting body is for another meeting");
        Ok(Self {
            meeting,
            labels: serde_json::from_value(labels).context("read meeting labels")?,
            chat: raw.chat,
        })
    }

    /// Everything but the row's place in the Cloud. Snapshots stay, since they never leave the Mac that took them.
    fn write(self, conn: &Connection, id: &str, edited_at: Option<i64>) -> Result<()> {
        let m = self.meeting;
        let created_at = m.created_at.timestamp_millis();
        conn.execute(
            "INSERT OR IGNORE INTO meetings (id, title, started_at, updated_at) VALUES (?1, ?2, ?3, ?4)",
            params![id, m.title, m.started_at, created_at],
        )?;
        conn.execute(
            "UPDATE meetings SET title = ?2, started_at = ?3, ended_at = ?4, notes_md = ?5, \
               previous_enhance = CASE WHEN enriched_md IS ?6 THEN previous_enhance END, \
               enriched_md = ?6, transcript_json = ?7, starred = ?8, stt_engine = ?9, llm_model = ?10, \
               template = ?11, source = ?12, source_id = ?13, source_json = ?14, archived_at = ?15, \
               title_suggestions = COALESCE(?16, CASE WHEN title_suggestions IS NOT NULL THEN '[]' END), \
               created_at = ?17, updated_at = COALESCE(?18, updated_at) \
             WHERE id = ?1",
            params![
                id,
                m.title,
                m.started_at,
                m.ended_at,
                m.notes_md,
                m.enriched_md,
                m.transcript_json,
                m.starred,
                m.stt_engine,
                m.llm_model,
                m.template,
                m.source,
                m.source_id,
                m.source_json.map(|j| j.to_string()),
                m.archived_at.map(|t| t.timestamp_millis()),
                m.title_suggestions
                    .map(|t| serde_json::to_string(&t))
                    .transpose()?,
                created_at,
                edited_at,
            ],
        )
        .context("write meeting")?;

        conn.execute("DELETE FROM meeting_labels WHERE meeting_id = ?1", [id])?;
        for l in &self.labels {
            if let Some(label_id) =
                labels::resolve_remote_conn(conn, l, edited_at.unwrap_or(created_at))?
            {
                conn.execute(
                    "INSERT OR IGNORE INTO meeting_labels (meeting_id, label_id) VALUES (?1, ?2)",
                    [id, &label_id],
                )?;
            }
        }

        conn.execute("DELETE FROM chat_messages WHERE meeting_id = ?1", [id])?;
        let mut insert = conn.prepare_cached(
            "INSERT OR IGNORE INTO chat_messages (id, meeting_id, role, content, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for c in &self.chat {
            let mut add = |chat_id: &str| {
                insert.execute(params![
                    chat_id,
                    id,
                    c.role.as_str(),
                    c.content,
                    c.created_at
                ])
            };
            // Two Macs that adopted the same phone meeting have two meetings with the same chat ids.
            if add(&c.id)? == 0 {
                add(&ulid::Ulid::new().to_string())?;
            }
        }
        Ok(())
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::ChatMessage;
    use crate::{Db, LabelRepo, MeetingPatch, NewMeeting};
    use serde_json::json;
    use std::hash::{DefaultHasher, Hash, Hasher};

    fn hash(v: &Value) -> String {
        let mut h = DefaultHasher::new();
        v.to_string().hash(&mut h);
        format!("{:016x}", h.finish())
    }

    struct Version {
        home: String,
        id: String,
        seq: i64,
        edited_at: Option<i64>,
        body: Option<Value>,
    }

    struct Mac {
        device: &'static str,
        db: Db,
        repo: MeetingRepo,
        labels: LabelRepo,
        off: std::cell::RefCell<HashSet<&'static str>>,
    }

    impl Mac {
        fn new(device: &'static str) -> Self {
            let db = Db::open_in_memory().unwrap();
            Self {
                device,
                repo: MeetingRepo::new(db.clone()),
                labels: LabelRepo::new(db.clone()),
                db,
                off: Default::default(),
            }
        }

        fn open(&self) -> HashSet<String> {
            ["a", "a2", "b", "c", "before", "0new"]
                .into_iter()
                .filter(|d| !self.off.borrow().contains(d))
                .map(String::from)
                .collect()
        }

        fn record(&self, title: &str) -> String {
            let new = NewMeeting {
                title: title.into(),
                ..Default::default()
            };
            let id = self.repo.create(new).unwrap().id;
            self.set_updated_at(&id, 1_000);
            id
        }

        fn set_updated_at(&self, id: &str, at: i64) {
            self.db
                .conn()
                .execute(
                    "UPDATE meetings SET updated_at = ?2 WHERE id = ?1",
                    params![id, at],
                )
                .unwrap();
        }

        fn edit(&self, id: &str, at: i64, patch: MeetingPatch) {
            self.repo.patch(id, patch).unwrap();
            self.set_updated_at(id, at);
        }

        fn notes(&self, id: &str, at: i64, notes: &str) {
            let patch = MeetingPatch {
                notes_md: Some(notes.into()),
                ..Default::default()
            };
            self.edit(id, at, patch);
        }

        fn chat(&self, meeting: &str, id: &str, at: i64) {
            self.db
                .insert_chat_message(&ChatMessage {
                    id: id.into(),
                    meeting_id: meeting.into(),
                    role: Role::User,
                    content: format!("says {id}"),
                    created_at: at,
                })
                .unwrap();
        }

        fn version(&self, id: &str, seq: i64) -> Version {
            let o = self.repo.cloud_outgoing(id).unwrap().unwrap();
            Version {
                home: o.home.unwrap_or_else(|| self.device.into()),
                id: id.into(),
                seq,
                edited_at: Some(o.edited_at),
                body: Some(o.body),
            }
        }

        fn push(&self, id: &str, seq: i64) -> Version {
            let v = self.version(id, seq);
            let home = Some(v.home.as_str()).filter(|h| *h != self.device);
            self.repo
                .cloud_stored(id, home, &hash(v.body.as_ref().unwrap()), Some(seq))
                .unwrap();
            v
        }

        fn try_pull(&self, v: &Version) -> Result<RemoteApplied> {
            let v = RemoteVersion {
                home: &v.home,
                meeting_id: &v.id,
                seq: v.seq,
                edited_at: v.edited_at,
                body: v.body.as_ref(),
            };
            self.repo.apply_remote(self.device, &self.open(), &v, &hash)
        }

        fn pull(&self, v: &Version) -> RemoteApplied {
            self.try_pull(v).unwrap()
        }

        fn wants(&self, v: &Version) -> bool {
            self.repo
                .wants_remote(self.device, &self.open(), &v.home, &v.id, v.seq)
                .unwrap()
        }

        fn row(&self, id: &str) -> (Option<String>, Option<i64>, Option<String>) {
            self.db
                .conn()
                .query_row(
                    "SELECT cloud_device, cloud_seq, NULLIF(cloud_hash, ?2) FROM meetings WHERE id = ?1",
                    [id, UNCONFIRMED],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap()
        }

        fn clean(&self, id: &str) -> bool {
            let bundle = self.repo.meeting_bundle(id).unwrap().unwrap();
            self.row(id).2 == Some(hash(&bundle))
        }

        fn get(&self, id: &str) -> Meeting {
            self.repo.get(id).unwrap().unwrap()
        }

        fn tombstones(&self) -> Vec<CloudTombstone> {
            self.repo.cloud_tombstones().unwrap()
        }
    }

    fn deletion(of: &Version, seq: i64, edited_at: Option<i64>) -> Version {
        Version {
            home: of.home.clone(),
            id: of.id.clone(),
            seq,
            edited_at,
            body: None,
        }
    }

    macro_rules! assert_applied {
        ($got:expr, $want:pat) => {
            let got = $got;
            assert!(matches!(got, $want), "{got:?}");
        };
    }

    fn synced() -> (Mac, Mac, String, Version) {
        let (a, b) = (Mac::new("a"), Mac::new("b"));
        let id = a.record("Standup");
        let v = a.push(&id, 1);
        assert_applied!(b.pull(&v), RemoteApplied::Written { before: None, .. });
        (a, b, id, v)
    }

    #[test]
    fn a_full_meeting_reaches_a_fresh_mac_with_the_same_hash() {
        let (a, b) = (Mac::new("a"), Mac::new("b"));
        let label = a.labels.find_or_create("Sales", Some("#A3C9FF")).unwrap().0;
        let id = a.record("Standup");
        let patch = MeetingPatch {
            started_at: Some(500),
            ended_at: Some(Some(900)),
            notes_md: Some("notes".into()),
            enriched_md: Some(Some("## Enhanced".into())),
            transcript_json: Some(r#"[{"text":"homebrew"}]"#.into()),
            starred: Some(true),
            archived: Some(true),
            stt_engine: Some("local".into()),
            llm_model: Some("qwen".into()),
            template: Some("standup".into()),
            label_ids: Some(vec![label.id.clone()]),
            ..Default::default()
        };
        a.edit(&id, 2_000, patch);
        a.repo.suggest_titles(&id, &["Pricing".into()]).unwrap();
        a.db.conn()
            .execute(
                r#"UPDATE meetings SET source = 'granola', source_id = 'n1', source_json = '{"owner":{"name":"Al"},"n":1}'"#,
                [],
            )
            .unwrap();
        a.chat(&id, "c2", 3_000);
        a.chat(&id, "c1", 3_000);

        let v = a.push(&id, 1);
        assert_eq!(v.edited_at, Some(3_000), "a chat message is an edit");
        assert_applied!(b.pull(&v), RemoteApplied::Written { before: None, .. });
        assert_eq!(b.repo.meeting_bundle(&id).unwrap(), v.body);
        assert_eq!(
            b.row(&id),
            (Some("a".into()), Some(1), v.body.as_ref().map(hash))
        );
        assert_eq!(b.get(&id).updated_at.timestamp_millis(), 3_000);
        let found = b
            .repo
            .search_page(
                "homebrew",
                &crate::MeetingFilter {
                    archived: None,
                    ..Default::default()
                },
                10,
                0,
            )
            .unwrap();
        assert_eq!(found.total, 1);
    }

    #[test]
    fn edits_go_both_ways_without_an_echo() {
        let (a, b, id, first) = synced();
        assert!(b.clean(&id));
        assert!(!b.wants(&first), "a version already here");
        assert_applied!(b.pull(&first), RemoteApplied::Unchanged);

        b.notes(&id, 2_000, "from b");
        let v = b.push(&id, 2);
        assert_eq!(v.home, "a", "an edit keeps the home");
        assert!(a.wants(&v));
        let RemoteApplied::Written { before, after } = a.pull(&v) else {
            panic!("not written");
        };
        assert_eq!(before.unwrap().notes_md, "");
        assert_eq!(after.notes_md, "from b");
        assert_eq!(a.get(&id).updated_at.timestamp_millis(), 2_000);
        assert_eq!(a.row(&id).0, None, "this Mac's own home stays null");
        assert!(a.clean(&id));

        a.chat(&id, "c1", 3_000);
        let v = a.push(&id, 3);
        assert_applied!(b.pull(&v), RemoteApplied::Written { .. });
        assert_eq!(b.db.list_chat_messages(&id).unwrap().len(), 1);
        assert!(b.clean(&id));
        assert_eq!(b.repo.cloud_outgoing(&id).unwrap().unwrap().base, Some(3));
    }

    #[test]
    fn an_undated_body_keeps_the_time_this_mac_has() {
        let (_, b, id, mut v) = synced();
        b.set_updated_at(&id, 5_000);
        v.seq = 2;
        v.edited_at = None;
        v.body.as_mut().unwrap()["meeting"]["title"] = json!("Old build");
        assert_applied!(b.pull(&v), RemoteApplied::Written { .. });
        assert_eq!(b.get(&id).title, "Old build");
        assert_eq!(b.get(&id).updated_at.timestamp_millis(), 5_000);

        let c = Mac::new("c");
        c.pull(&v);
        assert_eq!(c.get(&id).updated_at, c.get(&id).created_at);
    }

    #[test]
    fn a_local_change_waits_and_learns_its_base() {
        let (a, b, id, first) = synced();
        b.notes(&id, 2_000, "mine");
        a.notes(&id, 3_000, "theirs");
        let theirs = a.push(&id, 2);
        assert_applied!(b.pull(&theirs), RemoteApplied::Waiting);
        assert_eq!(b.get(&id).notes_md, "mine");
        assert_eq!(
            b.row(&id).1,
            Some(1),
            "the base is not the version it lost to"
        );

        // A row pushed before two-way sync knows its hash and no seq.
        b.db.conn()
            .execute("UPDATE meetings SET cloud_seq = NULL", [])
            .unwrap();
        assert_applied!(b.pull(&first), RemoteApplied::Waiting);
        assert_eq!(b.row(&id).1, Some(1));

        // The Cloud kept the other version, so the next pull takes it.
        let mine = hash(&b.repo.meeting_bundle(&id).unwrap().unwrap());
        b.repo.cloud_stored(&id, Some("a"), &mine, None).unwrap();
        assert_eq!(b.row(&id).1, Some(1));
        assert_applied!(b.pull(&theirs), RemoteApplied::Written { .. });
        assert_eq!(b.get(&id).notes_md, "theirs");
    }

    #[test]
    fn the_same_content_settles_without_a_write() {
        let (a, b, id, _) = synced();
        a.repo.clear_cloud_hashes(None).unwrap();
        let v = b.version(&id, 4);
        assert!(a.wants(&v));
        assert_applied!(a.pull(&v), RemoteApplied::Unchanged);
        assert_eq!(a.row(&id), (None, Some(4), v.body.as_ref().map(hash)));
    }

    #[test]
    fn a_pulled_deletion_deletes_without_a_tombstone() {
        let (_, b, id, v) = synced();
        let RemoteApplied::Deleted { before } = b.pull(&deletion(&v, 2, Some(2_000))) else {
            panic!("not deleted");
        };
        assert_eq!(before.id, id);
        assert!(b.repo.get(&id).unwrap().is_none());
        assert!(b.tombstones().is_empty());
        assert_applied!(
            b.pull(&deletion(&v, 2, Some(2_000))),
            RemoteApplied::Unchanged
        );
    }

    #[test]
    fn a_deletion_waits_for_a_local_change() {
        let (_, b, id, v) = synced();
        b.notes(&id, 3_000, "mine");
        assert_applied!(
            b.pull(&deletion(&v, 2, Some(2_000))),
            RemoteApplied::Waiting
        );
        assert_eq!(b.get(&id).notes_md, "mine");
    }

    #[test]
    fn an_undated_deletion_makes_the_next_push_restore_the_meeting() {
        let (_, b, id, v) = synced();
        assert_applied!(b.pull(&deletion(&v, 2, None)), RemoteApplied::Unchanged);
        assert_eq!(b.row(&id), (Some("a".into()), Some(2), None));
        assert!(b.repo.get(&id).unwrap().is_some());
    }

    #[test]
    fn a_meeting_deleted_here_waits_for_its_deletion_to_be_sent() {
        let (_, b, id, v) = synced();
        b.repo.delete(&id).unwrap();
        assert!(b.wants(&v));
        assert_applied!(b.pull(&v), RemoteApplied::Waiting);
        let t = b.tombstones().remove(0);
        assert_eq!((t.home.as_deref(), t.base), (Some("a"), Some(1)));
        b.repo.clear_cloud_tombstone(&t).unwrap();
        assert_applied!(b.pull(&v), RemoteApplied::Written { before: None, .. });
    }

    #[test]
    fn a_never_pushed_copy_takes_the_home_the_cloud_knows() {
        let (a, b, id, _) = synced();
        b.repo.cloud_rehome(&id).unwrap();
        b.notes(&id, 2_000, "after a disconnect");
        assert_applied!(b.pull(&a.version(&id, 5)), RemoteApplied::Waiting);
        assert_eq!(b.row(&id), (Some("a".into()), None, None));
        assert!(b.tombstones().is_empty());
    }

    #[test]
    fn one_id_under_two_homes_stays_with_the_lower_one() {
        let (a, b, id, v) = synced();
        b.repo.cloud_rehome(&id).unwrap();
        let other = b.push(&id, 2);
        assert_eq!(other.home, "b");

        assert!(!a.wants(&other));
        assert_applied!(a.pull(&other), RemoteApplied::Unchanged);
        assert_eq!(a.row(&id).1, Some(1));

        assert_applied!(
            b.pull(&deletion(&v, 1, Some(9_000))),
            RemoteApplied::Unchanged
        );
        assert_eq!(b.row(&id).0, None);

        assert!(b.wants(&v));
        assert_applied!(b.pull(&v), RemoteApplied::Unchanged);
        assert_eq!(
            b.row(&id),
            (Some("a".into()), Some(1), v.body.as_ref().map(hash))
        );
        let t = b.tombstones().remove(0);
        assert_eq!((t.home, t.base), (None, Some(2)));
    }

    /// `b` has a copy of `a`'s meeting when `a` reconnects as `to`, with its own rows cleared.
    fn reconnected(to: &'static str) -> (Mac, Mac, String) {
        let (mut a, b, id, _) = synced();
        a.repo.clear_cloud_hashes(None).unwrap();
        a.device = to;
        b.off.borrow_mut().insert("a");
        (a, b, id)
    }

    #[test]
    fn a_copy_follows_a_mac_that_reconnected_under_a_new_id() {
        for to in ["a2", "0new"] {
            let (a, b, id) = reconnected(to);
            let v = a.push(&id, 2);
            assert!(b.wants(&v));
            assert_applied!(b.pull(&v), RemoteApplied::Unchanged);
            assert_eq!(
                b.row(&id),
                (Some(to.into()), Some(2), v.body.as_ref().map(hash))
            );
            assert!(b.tombstones().is_empty());
            assert!(!b.wants(&v));
        }
    }

    #[test]
    fn a_clean_copy_that_follows_takes_the_new_version_at_once() {
        let (a, b, id) = reconnected("a2");
        a.notes(&id, 2_000, "after reconnecting");
        assert_applied!(b.pull(&a.push(&id, 2)), RemoteApplied::Written { .. });
        assert_eq!(b.get(&id).notes_md, "after reconnecting");
        assert!(b.clean(&id));
        assert!(b.tombstones().is_empty());
    }

    #[test]
    fn a_copy_that_follows_keeps_what_the_new_home_never_saw() {
        for pushed in [true, false] {
            let (a, b, id) = reconnected("a2");
            b.notes(&id, 3_000, "from b");
            if pushed {
                b.push(&id, 2);
            }
            let older = a.push(&id, 3);
            assert_applied!(b.pull(&older), RemoteApplied::Waiting);
            assert_eq!(b.row(&id).0.as_deref(), Some("a2"));
            let settled = b.push(&id, 4);
            assert_applied!(a.pull(&settled), RemoteApplied::Written { .. });
            assert_eq!(a.get(&id).notes_md, "from b");
            assert!(!b.wants(&settled));
        }
    }

    #[test]
    fn a_pending_deletion_follows_the_mac_too() {
        let (a, b, id) = reconnected("a2");
        b.repo.delete(&id).unwrap();
        let v = a.push(&id, 2);
        assert_applied!(b.pull(&v), RemoteApplied::Waiting);
        let t = b.tombstones().remove(0);
        assert_eq!((t.home.as_deref(), t.base), (Some("a2"), None));
        let gone = deletion(&v, 3, Some(t.deleted_at));
        assert_applied!(b.pull(&gone), RemoteApplied::Unchanged);
        assert_eq!(b.tombstones(), [t]);
    }

    #[test]
    fn a_copy_only_leaves_a_home_that_is_off_for_a_live_version() {
        let (a, b, id) = reconnected("a2");
        let v = a.push(&id, 2);
        assert_applied!(
            b.pull(&deletion(&v, 3, Some(i64::MAX))),
            RemoteApplied::Unchanged
        );
        assert_eq!(b.row(&id).0.as_deref(), Some("a"));
        b.off.borrow_mut().clear();
        assert!(!b.wants(&v), "two homes that are on keep the lower one");
        assert_applied!(b.pull(&v), RemoteApplied::Unchanged);
        assert_eq!(b.row(&id).0.as_deref(), Some("a"));
    }

    #[test]
    fn a_meeting_of_this_mac_keeps_its_home_against_a_higher_one() {
        let (a, b, id, _) = synced();
        b.repo.cloud_rehome(&id).unwrap();
        let other = b.push(&id, 2);
        a.off.borrow_mut().insert("a");
        assert!(!a.wants(&other));
        assert_applied!(a.pull(&other), RemoteApplied::Unchanged);
        assert_eq!(a.row(&id).0, None);
    }

    #[test]
    fn reconnecting_keeps_other_macs_meetings_as_theirs() {
        let (_, b, id, _) = synced();
        let own = b.record("Mine");
        b.push(&own, 2);
        let copy = b.row(&id);
        b.repo.clear_cloud_hashes(None).unwrap();
        assert_eq!(b.row(&id), copy);
        assert!(b.clean(&id));
        assert_eq!(b.row(&own), (None, None, None));
    }

    #[test]
    fn a_different_cloud_makes_every_unknown_home_this_macs() {
        let (_, b, id, _) = synced();
        let c = Mac::new("c");
        let kept = c.record("Kept");
        b.pull(&c.push(&kept, 2));
        let own = b.record("Mine");
        b.push(&own, 3);

        let known = HashSet::from(["c".to_string()]);
        assert_eq!(b.repo.forget_unknown_homes(&known).unwrap(), 1);
        assert_eq!(b.row(&id), (None, None, None));
        assert_eq!(b.row(&kept).0.as_deref(), Some("c"));
        assert_eq!(b.row(&own).1, Some(3), "its own are not a home to forget");
    }

    #[test]
    fn turning_off_and_on_again_converges() {
        let (a, b, id, first) = synced();
        let (cleared, own) = (a.record("Cleared"), b.record("Mine"));
        let v = a.push(&cleared, 2);
        b.pull(&v);
        b.push(&own, 3);

        // Off: `b` edits one copy, clears another out and deletes its own, while `a` edits too.
        b.notes(&id, 2_000, "while off");
        b.repo.delete(&cleared).unwrap();
        b.repo.delete(&own).unwrap();
        a.notes(&id, 3_000, "newer");
        let newer = a.push(&id, 4);

        assert_eq!(b.repo.drop_foreign_tombstones().unwrap(), 1);
        assert_eq!(b.tombstones()[0].meeting_id, own);
        assert_applied!(b.pull(&first), RemoteApplied::Unchanged);
        assert_applied!(b.pull(&v), RemoteApplied::Written { before: None, .. });
        assert_applied!(b.pull(&newer), RemoteApplied::Waiting);
        let mine = hash(&b.repo.meeting_bundle(&id).unwrap().unwrap());
        b.repo.cloud_stored(&id, Some("a"), &mine, None).unwrap();
        assert_applied!(b.pull(&newer), RemoteApplied::Written { .. });
        assert_eq!(b.repo.meeting_bundle(&id).unwrap(), newer.body);
        assert!(b.clean(&id) && b.clean(&cleared));
    }

    #[test]
    fn labels_match_by_name_when_their_ids_differ() {
        let (a, b, id, _) = synced();
        let theirs = a.labels.find_or_create("Sales", Some("blue")).unwrap().0;
        let mine = b.labels.find_or_create("sales", Some("honey")).unwrap().0;
        let tag = |l: &str| MeetingPatch {
            label_ids: Some(vec![l.into()]),
            ..Default::default()
        };
        a.edit(&id, 2_000, tag(&theirs.id));
        assert_applied!(b.pull(&a.push(&id, 2)), RemoteApplied::Written { .. });
        assert_eq!(b.get(&id).labels, [mine], "neither renamed nor touched");
        assert!(b.clean(&id), "another label id is no local change");

        b.notes(&id, 3_000, "from b");
        assert_applied!(a.pull(&b.push(&id, 3)), RemoteApplied::Written { .. });
        assert_eq!(a.get(&id).labels[0].id, theirs.id);
        assert!(a.clean(&id));
        assert_eq!(a.labels.list_with_counts().unwrap().len(), 1);
    }

    fn synced_label() -> (Mac, Mac, String, String) {
        let (a, b) = (Mac::new("a"), Mac::new("b"));
        let label = a.labels.find_or_create("Sales", Some("blue")).unwrap().0.id;
        let id = a.record("Standup");
        let patch = MeetingPatch {
            label_ids: Some(vec![label.clone()]),
            ..Default::default()
        };
        a.edit(&id, 1_000, patch);
        b.pull(&a.push(&id, 1));
        assert_eq!(b.get(&id).labels[0].id, label, "a new label keeps its id");
        (a, b, id, label)
    }

    #[test]
    fn a_deletion_under_an_old_home_keeps_the_copy_of_a_mac_that_reconnected() {
        let (_, b, id, mut v) = synced();
        b.repo.cloud_rehome(&id).unwrap();
        (v.home, v.seq, v.edited_at, v.body) = ("before".into(), 2, Some(i64::MAX), None);
        assert_applied!(b.pull(&v), RemoteApplied::Unchanged);
        assert_eq!(b.repo.cloud_outgoing(&id).unwrap().unwrap().home, None);
    }

    #[test]
    fn a_cloud_restored_from_a_backup_does_not_undo_a_newer_copy() {
        let (a, b, id, old) = synced();
        a.notes(&id, 5_000, "newer");
        b.pull(&a.push(&id, 9));

        let same = b.version(&id, 3);
        assert!(b.wants(&same));
        assert_applied!(b.pull(&same), RemoteApplied::Unchanged);
        assert!(b.clean(&id));

        b.push(&id, 9);
        assert_applied!(b.pull(&old), RemoteApplied::Waiting);
        assert_eq!(b.get(&id).notes_md, "newer");
        assert!(!b.clean(&id), "the push sends it again");

        b.push(&id, 9);
        assert_applied!(
            b.pull(&deletion(&old, 2, Some(2_000))),
            RemoteApplied::Waiting
        );
    }

    #[test]
    fn a_disconnect_after_a_cut_off_separation_frees_this_macs_meetings() {
        let (a, _, id, _) = synced();
        a.repo.separate_cloud("a").unwrap();
        a.repo.clear_cloud_hashes(Some("a")).unwrap();
        assert_eq!(a.row(&id), (None, None, None));
    }

    #[test]
    fn a_renamed_label_is_renamed_on_the_other_mac() {
        let (a, b, id, label) = synced_label();
        a.labels
            .update(&label, Some("Revenue"), Some("honey"))
            .unwrap();
        assert!(!a.clean(&id), "the tagged meeting uploads again");
        let v = a.push(&id, 2);
        assert_eq!(v.edited_at, Some(1_000), "but does not count as edited");
        assert_applied!(b.pull(&v), RemoteApplied::Written { .. });
        let l = &b.get(&id).labels[0];
        assert_eq!(
            (l.id.as_str(), l.name.as_str(), l.color.as_str()),
            (label.as_str(), "Revenue", "honey")
        );
        assert_eq!(b.repo.meeting_bundle(&id).unwrap(), v.body);

        a.labels.delete(&label).unwrap();
        assert!(!a.clean(&id));
        let v = a.push(&id, 3);
        assert_eq!(v.edited_at, Some(1_000));
        b.pull(&v);
        assert!(b.get(&id).labels.is_empty());
    }

    #[test]
    fn a_label_change_never_beats_a_notes_edit() {
        let (a, b, id, label) = synced_label();
        b.notes(&id, 2_000, "typed on b");
        a.labels.update(&label, Some("Revenue"), None).unwrap();
        let renamed = a.push(&id, 2);
        assert_applied!(b.pull(&renamed), RemoteApplied::Waiting);
        let typed = b.version(&id, 3);
        assert!(
            typed.edited_at > renamed.edited_at,
            "the Cloud keeps the notes"
        );

        assert_applied!(a.pull(&typed), RemoteApplied::Written { .. });
        assert_eq!(a.get(&id).notes_md, "typed on b");
        assert_eq!(a.get(&id).labels[0].name, "Revenue");

        assert!(!a.clean(&id), "the Cloud's copy has the old name");
        let both = a.push(&id, 4);
        b.push(&id, 3);
        assert_applied!(b.pull(&both), RemoteApplied::Written { .. });
        assert_eq!(b.get(&id).labels[0].name, "Revenue");
        assert_eq!(b.repo.meeting_bundle(&id).unwrap(), both.body);
        assert!(b.clean(&id), "and nothing goes back");
    }

    #[test]
    fn a_label_never_renamed_leaves_the_body_as_it_was() {
        let (_, b, id, label) = synced_label();
        let body =
            |m: &Mac| m.repo.meeting_bundle(&id).unwrap().unwrap()["meeting"]["labels"][0].clone();
        assert_eq!(
            body(&b),
            json!({ "id": label, "name": "Sales", "color": "blue" })
        );
        b.labels.update(&label, Some("Revenue"), None).unwrap();
        assert!(body(&b)["renamed_at"].as_i64().unwrap() > 1_000);
    }

    #[test]
    fn tagging_a_meeting_here_does_not_hide_a_rename_there() {
        let (a, b, id, label) = synced_label();
        let other = b.record("Other");
        let patch = MeetingPatch {
            label_ids: Some(vec![label.clone()]),
            ..Default::default()
        };
        a.labels.update(&label, Some("Revenue"), None).unwrap();
        let v = a.push(&id, 2);
        std::thread::sleep(std::time::Duration::from_millis(5));
        b.repo.patch(&other, patch).unwrap();
        b.pull(&v);
        assert_eq!(b.get(&other).labels[0].name, "Revenue");
    }

    #[test]
    fn an_older_name_does_not_undo_a_rename_here() {
        let (a, b, id, label) = synced_label();
        b.labels.update(&label, Some("Revenue"), None).unwrap();
        b.push(&id, 2);
        a.notes(&id, 1_500, "older");
        b.pull(&a.version(&id, 3));
        assert_eq!(b.get(&id).notes_md, "older");
        assert_eq!(b.get(&id).labels[0].name, "Revenue");
    }

    #[test]
    fn a_rename_onto_another_local_label_uses_that_one() {
        let (a, b, id, label) = synced_label();
        let taken = b.labels.find_or_create("Revenue", None).unwrap().0;
        a.labels.update(&label, Some("revenue"), None).unwrap();
        b.pull(&a.push(&id, 2));
        assert_eq!(b.get(&id).labels, [taken]);
        assert!(b.clean(&id));
        assert_eq!(b.labels.list_with_counts().unwrap().len(), 2);
    }

    #[test]
    fn a_label_no_mac_can_have_is_skipped_and_an_odd_color_replaced() {
        let (_, b, id, mut v) = synced();
        v.seq = 2;
        v.body.as_mut().unwrap()["meeting"]["labels"] = json!([
            { "id": "l1", "name": "  ", "color": "blue" },
            { "id": "l2", "name": "Ops", "color": "nope" },
        ]);
        assert_applied!(b.pull(&v), RemoteApplied::Written { .. });
        let labels = b.get(&id).labels;
        assert_eq!(labels.len(), 1);
        assert!(crate::labels::COLORS.contains(&labels[0].color.as_str()));
        assert!(b.clean(&id));
    }

    #[test]
    fn a_malformed_body_changes_nothing() {
        let (_, b, id, good) = synced();
        let before = (b.get(&id), b.row(&id));
        let break_it: [fn(&mut Value); 8] = [
            |v| *v = json!("text"),
            |v| v["v"] = json!(2),
            |v| v["meeting"] = json!([]),
            |v| {
                drop(
                    v["meeting"]
                        .as_object_mut()
                        .unwrap()
                        .remove("transcript_json"),
                )
            },
            |v| drop(v["meeting"].as_object_mut().unwrap().remove("enriched_md")),
            |v| v["meeting"]["labels"] = json!([{ "name": "no id" }]),
            |v| v["meeting"]["id"] = json!("another"),
            |v| v["chat"] = json!([{ "id": "c", "role": "robot", "content": "", "created_at": 1 }]),
        ];
        for (i, f) in break_it.iter().enumerate() {
            let mut body = good.body.clone().unwrap();
            f(&mut body);
            let v = Version {
                home: "a".into(),
                id: id.clone(),
                seq: 2,
                edited_at: Some(2_000),
                body: Some(body),
            };
            assert!(b.try_pull(&v).is_err(), "case {i}");
            assert_eq!((b.get(&id), b.row(&id)), before, "case {i}");
            let fresh = Mac::new("c");
            assert!(fresh.try_pull(&v).is_err(), "case {i}");
            assert!(fresh.repo.cloud_hashes().unwrap().is_empty(), "case {i}");
        }
    }

    #[test]
    fn a_write_keeps_the_previous_enhance_until_the_notes_change() {
        let (a, b, id, _) = synced();
        let enhance = |notes: &str| MeetingPatch {
            enriched_md: Some(Some(notes.into())),
            ..Default::default()
        };
        a.edit(&id, 2_000, enhance("one"));
        b.pull(&a.push(&id, 2));
        b.repo.stash_enhance(&id, false).unwrap();
        a.notes(&id, 3_000, "typed");
        b.pull(&a.push(&id, 3));
        assert!(b.repo.previous_enhance(&id).unwrap().is_some());
        a.edit(&id, 4_000, enhance("two"));
        b.pull(&a.push(&id, 4));
        assert!(b.repo.previous_enhance(&id).unwrap().is_none());
    }

    #[test]
    fn title_suggestions_settled_elsewhere_stay_settled_here() {
        let (a, b, id, _) = synced();
        a.repo.suggest_titles(&id, &["Pricing".into()]).unwrap();
        b.pull(&a.push(&id, 2));
        assert_eq!(b.get(&id).title_suggestions, Some(vec!["Pricing".into()]));
        a.repo.dismiss_title_suggestions(&id).unwrap();
        b.pull(&a.push(&id, 3));
        assert_eq!(b.get(&id).title_suggestions, Some(vec![]));

        let plain = a.record("Never suggested");
        b.pull(&a.push(&plain, 4));
        a.notes(&plain, 2_000, "x");
        b.pull(&a.push(&plain, 5));
        assert_eq!(b.get(&plain).title_suggestions, None);
    }

    #[test]
    fn chat_ids_another_meeting_already_has_get_new_ones() {
        let (a, b) = (Mac::new("a"), Mac::new("b"));
        let (mine, theirs) = (b.record("Phone call"), a.record("Phone call"));
        b.chat(&mine, "c1", 1_000);
        a.chat(&theirs, "c1", 1_000);
        assert_applied!(b.pull(&a.push(&theirs, 1)), RemoteApplied::Written { .. });
        assert_eq!(b.db.list_chat_messages(&mine).unwrap().len(), 1);
        assert_eq!(
            b.db.list_chat_messages(&theirs).unwrap()[0].content,
            "says c1"
        );
        assert!(b.clean(&theirs));
    }

    #[test]
    fn a_meeting_deleted_during_its_first_push_leaves_a_tombstone() {
        let a = Mac::new("a");
        let id = a.record("Standup");
        a.repo.delete(&id).unwrap();
        assert!(a.tombstones().is_empty());
        a.repo.cloud_stored(&id, None, "h", Some(3)).unwrap();
        let t = a.tombstones().remove(0);
        assert_eq!((t.meeting_id, t.home, t.base), (id, None, Some(3)));
    }

    #[test]
    fn a_meeting_deleted_after_a_lost_answer_leaves_a_tombstone() {
        let a = Mac::new("a");
        let id = a.record("Standup");
        a.repo.cloud_outgoing(&id).unwrap();
        assert_eq!(
            a.repo.cloud_hashes().unwrap(),
            [(id.clone(), None, None)],
            "still not pushed"
        );
        a.repo.delete(&id).unwrap();
        let t = a.tombstones().remove(0);
        assert_eq!((t.meeting_id, t.home, t.base), (id, None, None));
    }

    #[test]
    fn a_waiting_copy_deleted_here_leaves_a_tombstone() {
        let deleted = |b: &Mac, id: &str| {
            assert!(!b.clean(id));
            assert_eq!(b.repo.cloud_hashes().unwrap()[0].2, None);
            b.repo.delete(id).unwrap();
            let t = b.tombstones().remove(0);
            (t.home.unwrap(), t.base)
        };
        // Its home moved.
        let (a, b, id) = reconnected("a2");
        b.notes(&id, 3_000, "mine");
        a.notes(&id, 2_000, "theirs");
        assert_applied!(b.pull(&a.push(&id, 2)), RemoteApplied::Waiting);
        assert_eq!(deleted(&b, &id), ("a2".into(), None));

        // The Cloud was restored from a backup.
        let (a, b, id, old) = synced();
        a.notes(&id, 5_000, "newer");
        b.pull(&a.push(&id, 9));
        assert_applied!(b.pull(&old), RemoteApplied::Waiting);
        assert_eq!(deleted(&b, &id), ("a".into(), None));

        // An old build marked it deleted.
        let (_, b, id, v) = synced();
        assert_applied!(b.pull(&deletion(&v, 2, None)), RemoteApplied::Unchanged);
        assert_eq!(deleted(&b, &id), ("a".into(), Some(2)));
    }

    #[test]
    fn a_meeting_sent_without_an_answer_is_this_macs_own_after_a_separation() {
        let a = Mac::new("a");
        let id = a.record("Standup");
        a.repo.cloud_outgoing(&id).unwrap();
        assert_eq!(a.repo.separate_cloud("a").unwrap(), 0);
        assert_eq!(a.row(&id), (None, None, None));

        a.repo.clear_cloud_hashes(None).unwrap();
        a.repo.delete(&id).unwrap();
        assert!(a.tombstones().is_empty(), "a new Cloud never had it");
    }

    #[test]
    fn edits_to_a_copy_whose_home_is_off_are_counted() {
        let (a, b, id, _) = synced();
        let clean = a.record("Clean");
        b.pull(&a.push(&clean, 2));
        let own = b.record("Mine");
        b.push(&own, 3);
        b.notes(&own, 2_000, "edited");
        b.off.borrow_mut().insert("a");
        let kept = || b.repo.kept_local("b", &b.open(), &hash).unwrap();
        assert_eq!(kept(), 0);
        b.notes(&id, 2_000, "stays here");
        assert_eq!(kept(), 1);
        b.off.borrow_mut().clear();
        assert_eq!(kept(), 0, "the next push sends it");
        assert_eq!(b.repo.kept_local("b", &HashSet::new(), &hash).unwrap(), 1);
    }

    #[test]
    fn a_purged_home_makes_the_meeting_this_macs_own() {
        let (_, b, id, _) = synced();
        b.repo.cloud_rehome(&id).unwrap();
        assert_eq!(b.row(&id), (None, None, None));
    }

    #[test]
    fn separating_gives_pushed_meetings_to_the_old_device() {
        let a = Mac::new("a");
        let (pushed, gone, new) = (a.record("Pushed"), a.record("Gone"), a.record("New"));
        let v = a.push(&pushed, 1);
        a.push(&gone, 2);
        a.repo.delete(&gone).unwrap();

        assert_eq!(a.repo.separate_cloud("a").unwrap(), 1);
        assert_eq!(
            a.row(&pushed),
            (Some("a".into()), Some(1), v.body.as_ref().map(hash))
        );
        assert_eq!(a.row(&new), (None, None, None));
        assert_eq!(a.tombstones()[0].home.as_deref(), Some("a"));
        assert!(!a.wants(&v), "a home naming this Mac is still this Mac's");

        a.push(&new, 3);
        assert_eq!(a.repo.separate_cloud("z").unwrap(), 1);
        assert_eq!(a.row(&new).0.as_deref(), Some("z"));
        assert_eq!(a.row(&pushed).0.as_deref(), Some("a"));
        assert_eq!(a.tombstones()[0].home.as_deref(), Some("a"));
    }
}
