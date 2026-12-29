//! `meetings` repo: the persisted directory of meetings (id, title, timestamps, starred flag, notes/transcript/enriched bodies).
//! Streaming state (audio and transcript broadcasts, capture-thread handles) lives in memory on `yogurt-server::meetings::Meeting`.
//!
//! `created_at` / `updated_at` travel as ISO 8601 UTC strings over the wire, while the DB stores unix milliseconds for cheap SQL comparisons. [`row_to_meeting`] converts.
//!
//! Repo methods are synchronous because `Db::with_conn` holds a `MutexGuard<Connection>`. Async callers wrap them in `tokio::task::spawn_blocking`.

use crate::labels::{self, Label};
use crate::Db;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Local, NaiveDate, TimeZone, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use ulid::Ulid;

/// The columns [`row_to_meeting`] reads, in order, for a query that aliases `meetings` as `m`.
macro_rules! meeting_cols {
    () => {
        "m.id, m.title, m.started_at, m.ended_at, m.notes_md, m.enriched_md, \
         m.transcript_json, m.starred, m.created_at, m.updated_at, m.stt_engine, \
         m.llm_model, m.template, m.source, m.source_id, m.source_json, m.archived_at, \
         m.title_suggestions"
    };
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Meeting {
    pub id: String,
    pub title: String,
    /// Unix ms of the recording-start clock, distinct from `created_at` (the row's birthday).
    pub started_at: i64,
    /// Unix ms; `None` while the meeting is still live.
    pub ended_at: Option<i64>,
    pub notes_md: String,
    pub enriched_md: Option<String>,
    pub transcript_json: String,
    pub starred: bool,
    /// STT engine provenance, e.g. "local · small.en" or "cloud · nova-3".
    /// `None` for meetings recorded before this column existed.
    pub stt_engine: Option<String>,
    /// LLM that produced `enriched_md`, e.g. "MiniMax-Text-01" or "mock".
    /// `None` until the meeting has been enhanced at least once.
    pub llm_model: Option<String>,
    /// Enhance note format that shaped `enriched_md`, an id from
    /// `yogurt_prompts::TEMPLATE_IDS` such as "standup". `None` until the
    /// meeting has been enhanced with a template-aware build.
    pub template: Option<String>,
    /// Where the meeting came from, such as "granola". `None` for a meeting recorded in yogurt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The source's own id for the meeting. Two Macs that each imported it make two meetings with the same one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    /// Display-only provenance: `{"owner":{"name","email"},"web_url","updated_at","imported_at"}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_json: Option<serde_json::Value>,
    /// When the meeting was archived. Skipped while `None` so an unarchived meeting's Cloud bundle hashes as it did before the column existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<DateTime<Utc>>,
    /// Names enhance suggested while the title was still the default, best first.
    /// `Some(vec![])` once they were dismissed or the title changed, which stops further suggestions.
    /// Serialized only while some are waiting, so other meetings' Cloud bundles hash as before.
    #[serde(default, skip_serializing_if = "no_suggestions")]
    pub title_suggestions: Option<Vec<String>>,
    pub created_at: DateTime<Utc>,
    /// Updated on every `patch` so the Library can re-sort on edit.
    pub updated_at: DateTime<Utc>,
    /// Labels sorted by name, hydrated by a second query in `get` / `list` / `search` (see [`labels_for`]). `row_to_meeting` starts with an empty `Vec`.
    #[serde(default)]
    pub labels: Vec<Label>,
}

/// What a Library card shows. Carries no note or transcript bodies, so a page of 100 stays around 40 KB.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MeetingSummary {
    pub id: String,
    pub title: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub starred: bool,
    pub stt_engine: Option<String>,
    pub llm_model: Option<String>,
    /// `enriched_md` is set. The card flags an ended meeting that has none.
    pub has_enriched: bool,
    pub labels: Vec<Label>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Who captured an imported meeting: the owner's name, or their email when Granola has no name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_owner: Option<String>,
    /// See [`Meeting::title_suggestions`].
    #[serde(default, skip_serializing_if = "no_suggestions")]
    pub title_suggestions: Option<Vec<String>>,
}

fn no_suggestions(s: &Option<Vec<String>>) -> bool {
    s.as_ref().is_none_or(Vec::is_empty)
}

fn parse_suggestions(raw: Option<String>) -> Option<Vec<String>> {
    raw.map(|j| serde_json::from_str(&j).unwrap_or_default())
}

/// One page of a listing. `total` counts every match before `limit` and `offset`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MeetingPage {
    pub meetings: Vec<MeetingSummary>,
    pub total: usize,
}

/// Narrows [`MeetingRepo::list_page`] and [`MeetingRepo::search_page`] in SQL, so paging and `total` see only matching rows.
#[derive(Debug, Clone)]
pub struct MeetingFilter {
    pub label_id: Option<String>,
    pub starred: bool,
    /// `Some(true)` lists only archived meetings, `Some(false)` only unarchived ones, and `None` both.
    pub archived: Option<bool>,
}

impl Default for MeetingFilter {
    fn default() -> Self {
        Self {
            label_id: None,
            starred: false,
            archived: Some(false),
        }
    }
}

/// One [`MeetingRepo::retrieve`] result. `excerpt` is the transcript text around the matched terms, empty when nothing matched there.
#[derive(Debug, Clone)]
pub struct RetrievalHit {
    pub meeting: Meeting,
    pub excerpt: String,
}

/// Constructor payload for [`MeetingRepo::create`]; the repo fills in defaults, id, and timestamps.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct NewMeeting {
    pub title: String,
    /// Optional started-at override. Defaults to now.
    #[serde(default)]
    pub started_at_unix_ms: Option<i64>,
    /// Optional caller-supplied id, defaulting to a fresh ULID.
    /// The Library REST handler passes `Uuid::now_v7().to_string()` so the UUID-typed streaming routes (`/api/meetings/:id/start` etc.) use the same id.
    #[serde(default)]
    pub id: Option<String>,
}

/// A finished meeting from an outside source, written whole by [`MeetingRepo::import`].
#[derive(Debug, Clone)]
pub struct ImportedMeeting {
    pub id: String,
    pub title: String,
    pub started_at: i64,
    pub ended_at: i64,
    pub notes_md: String,
    pub enriched_md: Option<String>,
    pub transcript_json: String,
    pub source: String,
    pub source_id: String,
    /// A JSON object. `import` adds `imported_at` to it.
    pub source_json: serde_json::Value,
    pub labels: Vec<ImportedLabel>,
    pub stt_engine: Option<String>,
    pub llm_model: Option<String>,
    pub template: Option<String>,
    /// As [`Meeting::title_suggestions`], so a phone's waiting names, or its dismissal, come along when a Mac adopts it.
    pub title_suggestions: Option<Vec<String>>,
    pub chat: Vec<crate::chat::ChatMessage>,
}

/// A label an import finds by name, or creates in `color` when it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedLabel {
    pub name: String,
    pub color: Option<String>,
}

impl ImportedLabel {
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            color: None,
        }
    }
}

impl ImportedMeeting {
    /// A meeting recorded on a phone, read back from the bundle the phone pushed to Yogurt Cloud (see [`bundle_value`]).
    /// `id` is the id it gets here, and the phone's own id becomes `source_id`.
    /// A missing field falls back to an empty one, so a Mac can always take the meeting in.
    pub fn from_phone(
        id: &str,
        phone_id: &str,
        device_name: &str,
        bundle: &serde_json::Value,
    ) -> Self {
        let m = &bundle["meeting"];
        let text = |k: &str| m[k].as_str().map(str::to_string);
        let started_at = m["started_at"].as_i64().unwrap_or_default();
        let chat = bundle["chat"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                Some(crate::chat::ChatMessage {
                    id: c["id"].as_str()?.to_string(),
                    meeting_id: id.to_string(),
                    role: c["role"].as_str()?.parse().ok()?,
                    content: c["content"].as_str()?.to_string(),
                    created_at: c["created_at"].as_i64()?,
                })
            })
            .collect();
        Self {
            id: id.to_string(),
            title: text("title")
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| "Untitled meeting".into()),
            started_at,
            ended_at: m["ended_at"].as_i64().unwrap_or(started_at),
            notes_md: text("notes_md").unwrap_or_default(),
            enriched_md: text("enriched_md"),
            transcript_json: text("transcript_json").unwrap_or_else(|| "[]".into()),
            source: "phone".into(),
            source_id: phone_id.to_string(),
            source_json: serde_json::json!({ "device": device_name }),
            // A name or color this Mac cannot store is dropped, since refusing it would leave the meeting on the phone.
            labels: m["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| {
                    Some(ImportedLabel {
                        name: labels::validate_name(l["name"].as_str()?).ok()?,
                        color: l["color"]
                            .as_str()
                            .and_then(|c| labels::normalize_color(c).ok()),
                    })
                })
                .collect(),
            stt_engine: text("stt_engine"),
            llm_model: text("llm_model"),
            template: text("template"),
            title_suggestions: serde_json::from_value(m["title_suggestions"].clone()).ok(),
            chat,
        }
    }
}

/// Never part of [`Meeting`], so the Cloud bundle never carries it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreviousEnhance {
    pub enriched_md: String,
    pub llm_model: Option<String>,
    pub template: Option<String>,
}

/// Patch payload for [`MeetingRepo::patch`]. Every field is `Option` because a PATCH only carries the values to change.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct MeetingPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Updates the recording-start clock, e.g. for back-dated imports or to record the known start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes_md: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_json: Option<String>,
    /// Tri-state: `None` (leave alone) / `Some(None)` (clear) /
    /// `Some(Some(s))` (set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enriched_md: Option<Option<String>>,
    /// Tri-state mirror of `enriched_md` for the meeting end time. `Some(None)` un-ends the meeting (used by re-enhance flows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Option<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starred: Option<bool>,
    /// Archiving an archived meeting keeps its first `archived_at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    /// Plain `Option<String>` semantics like `notes_md` (not tri-state):
    /// `None` leaves the column alone, `Some(s)` overwrites it. There is
    /// no "clear" use case for provenance, so no tri-state is needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stt_engine: Option<String>,
    /// Same plain-`Option` semantics as `stt_engine`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_model: Option<String>,
    /// Same plain-`Option` semantics as `stt_engine`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// Replace this meeting's label set with exactly these ids. `None`
    /// leaves labels alone; `Some(vec![])` clears them. Applied via
    /// `labels::set_for_meeting_conn` inside the same transaction as the
    /// rest of the patch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_ids: Option<Vec<String>>,
}

#[derive(Clone)]
pub struct MeetingRepo {
    pub(crate) db: Db,
}

impl MeetingRepo {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// Auto-mints a 26-char ULID id and stamps `created_at = updated_at = now`.
    /// Rejects an empty or whitespace-only `title`; callers default to "Untitled meeting" first.
    pub fn create(&self, m: NewMeeting) -> Result<Meeting> {
        let title = m.title.trim();
        if title.is_empty() {
            bail!("title must not be empty or whitespace");
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let id = m.id.unwrap_or_else(|| Ulid::new().to_string());
        let started_at = m.started_at_unix_ms.unwrap_or(now_ms);
        let title_owned = title.to_string();
        self.db.with_conn(|conn| {
            conn.execute(
                r#"INSERT INTO meetings
                       (id, title, started_at, ended_at, notes_md,
                        enriched_md, transcript_json, starred,
                        created_at, updated_at)
                   VALUES (?1, ?2, ?3, NULL, '', NULL, '[]', 0, ?4, ?4)"#,
                params![id, title_owned, started_at, now_ms],
            )
            .context("insert meeting")
        })?;
        self.get(&id)?
            .ok_or_else(|| anyhow::anyhow!("create: row vanished after insert"))
    }

    /// Writes the row, its bodies, and its labels in one transaction, so the FTS trigger runs once.
    /// `Ok(None)` when `(source, source_id)` is already present: an existing meeting is never overwritten.
    pub fn import(&self, m: ImportedMeeting) -> Result<Option<Meeting>> {
        let now = chrono::Utc::now();
        let now_ms = now.timestamp_millis();
        let mut source_json = m.source_json;
        if let Some(o) = source_json.as_object_mut() {
            o.insert("imported_at".into(), now.to_rfc3339().into());
        }
        let inserted = self.db.with_conn(|conn| -> Result<bool> {
            let tx = conn.unchecked_transaction().context("begin import tx")?;
            let n = tx
                .execute(
                    r#"INSERT INTO meetings
                           (id, title, started_at, ended_at, notes_md, enriched_md, transcript_json,
                            starred, created_at, updated_at, source, source_id, source_json,
                            stt_engine, llm_model, template, title_suggestions)
                       SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15
                       WHERE NOT EXISTS (SELECT 1 FROM meetings WHERE source = ?9 AND source_id = ?10)"#,
                    params![
                        m.id,
                        m.title,
                        m.started_at,
                        m.ended_at,
                        m.notes_md,
                        m.enriched_md,
                        m.transcript_json,
                        now_ms,
                        m.source,
                        m.source_id,
                        source_json.to_string(),
                        m.stt_engine,
                        m.llm_model,
                        m.template,
                        m.title_suggestions
                            .as_ref()
                            .map(|t| serde_json::to_string(t).expect("names serialize"))
                    ],
                )
                .context("insert imported meeting")?;
            if n == 0 {
                return Ok(false);
            }
            // A phone meeting can come back under an id deleted here, and the old deletion must not reach the new copy.
            tx.execute("DELETE FROM cloud_deleted WHERE meeting_id = ?1", [&m.id])?;
            for l in &m.labels {
                let (label, _) = labels::find_or_create_conn(&tx, &l.name, l.color.as_deref())?;
                tx.execute(
                    "INSERT OR IGNORE INTO meeting_labels (meeting_id, label_id) VALUES (?1, ?2)",
                    params![m.id, label.id],
                )?;
                tx.execute(
                    "UPDATE labels SET updated_at = ?1 WHERE id = ?2",
                    params![now_ms, label.id],
                )?;
            }
            for c in &m.chat {
                tx.execute(
                    "INSERT INTO chat_messages (id, meeting_id, role, content, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![c.id, m.id, c.role.as_str(), c.content, c.created_at],
                )?;
            }
            tx.commit().context("commit import")?;
            Ok(true)
        })?;
        if inserted {
            self.get(&m.id)
        } else {
            Ok(None)
        }
    }

    /// The `source_id` of every meeting already imported from `source`.
    pub fn imported_source_ids(&self, source: &str) -> Result<std::collections::HashSet<String>> {
        self.db.with_conn(|conn| -> Result<_> {
            let mut stmt =
                conn.prepare_cached("SELECT source_id FROM meetings WHERE source = ?1")?;
            let rows = stmt.query_map([source], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn id_for_source(&self, source: &str, source_id: &str) -> Result<Option<String>> {
        self.db.with_conn(|conn| -> Result<_> {
            Ok(conn
                .query_row(
                    "SELECT id FROM meetings WHERE source = ?1 AND source_id = ?2 ORDER BY created_at, id LIMIT 1",
                    [source, source_id],
                    |r| r.get(0),
                )
                .optional()?)
        })
    }

    /// The owner email shared by most meetings imported from `source`, which stands in for the user.
    /// Ties break on the email so the answer is stable.
    pub fn most_common_source_owner(&self, source: &str) -> Result<Option<String>> {
        self.db.with_conn(|conn| -> Result<_> {
            Ok(conn
                .query_row(
                    "SELECT json_extract(source_json, '$.owner.email') AS e FROM meetings \
                     WHERE source = ?1 AND e IS NOT NULL GROUP BY e ORDER BY COUNT(*) DESC, e LIMIT 1",
                    [source],
                    |r| r.get(0),
                )
                .optional()?)
        })
    }

    /// Saves the current enhanced notes as the previous version.
    /// With `keep_waiting`, one already waiting for the user to choose stays:
    /// trying several re-enhances before keeping one still offers the notes from before the first.
    /// Without it the newest replaces it, for a user who has no way to choose.
    /// A meeting without enhanced notes keeps what it has, so a first enhance offers nothing to go back to.
    pub fn stash_enhance(&self, id: &str, keep_waiting: bool) -> Result<()> {
        self.db.with_conn(|conn| {
            conn.execute(
                r#"UPDATE meetings
                   SET previous_enhance = COALESCE(CASE WHEN ?2 THEN previous_enhance END, json_object(
                       'enriched_md', enriched_md, 'llm_model', llm_model, 'template', template))
                   WHERE id = ?1 AND trim(COALESCE(enriched_md, '')) <> ''"#,
                params![id, keep_waiting],
            )
            .context("stash enhance")
        })?;
        Ok(())
    }

    pub fn previous_enhance(&self, id: &str) -> Result<Option<PreviousEnhance>> {
        let raw: Option<String> = self.db.with_conn(|conn| {
            conn.query_row(
                "SELECT previous_enhance FROM meetings WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()
            .map(Option::flatten)
            .context("read previous enhance")
        })?;
        raw.map(|j| serde_json::from_str(&j).context("parse previous enhance"))
            .transpose()
    }

    /// `false` when there was no previous version.
    pub fn clear_previous_enhance(&self, id: &str) -> Result<bool> {
        let n = self.db.with_conn(|conn| {
            conn.execute(
                "UPDATE meetings SET previous_enhance = NULL WHERE id = ?1 AND previous_enhance IS NOT NULL",
                params![id],
            )
            .context("clear previous enhance")
        })?;
        Ok(n > 0)
    }

    /// Puts the previous version back and drops the replaced one. `Ok(None)` when there was no previous version.
    pub fn restore_previous_enhance(&self, id: &str) -> Result<Option<Meeting>> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let n = self.db.with_conn(|conn| {
            conn.execute(
                r#"UPDATE meetings
                   SET enriched_md = json_extract(previous_enhance, '$.enriched_md'),
                       llm_model = json_extract(previous_enhance, '$.llm_model'),
                       template = json_extract(previous_enhance, '$.template'),
                       previous_enhance = NULL,
                       updated_at = ?2
                   WHERE id = ?1 AND previous_enhance IS NOT NULL"#,
                params![id, now_ms],
            )
            .context("restore previous enhance")
        })?;
        if n == 0 {
            return Ok(None);
        }
        self.get(id)
    }

    /// Offers `names` for the meeting's title, unless suggestions were already dismissed or replaced by a title change.
    pub fn suggest_titles(&self, id: &str, names: &[String]) -> Result<()> {
        let json = serde_json::to_string(names).context("encode title suggestions")?;
        self.db.with_conn(|conn| {
            conn.execute(
                "UPDATE meetings SET title_suggestions = ?2 \
                 WHERE id = ?1 AND COALESCE(title_suggestions, '') <> '[]'",
                params![id, json],
            )
            .context("suggest titles")
        })?;
        Ok(())
    }

    /// Drops the waiting suggestions for good, and stops any further ones.
    pub fn dismiss_title_suggestions(&self, id: &str) -> Result<()> {
        self.db.with_conn(|conn| {
            conn.execute(
                "UPDATE meetings SET title_suggestions = '[]' WHERE id = ?1",
                params![id],
            )
            .context("dismiss title suggestions")
        })?;
        Ok(())
    }

    /// `Ok(None)` for a missing row; the REST handler maps it to 404.
    pub fn get(&self, id: &str) -> Result<Option<Meeting>> {
        self.db.with_conn(|conn| get_conn(conn, id))
    }

    /// A page of meetings, newest first by `started_at` with `id` breaking ties so pages stay stable.
    pub fn list_page(
        &self,
        filter: &MeetingFilter,
        limit: usize,
        offset: usize,
    ) -> Result<MeetingPage> {
        self.db.with_conn(|conn| {
            query_page(
                conn,
                &format!("meetings m WHERE {FILTER_SQL}"),
                "m.started_at DESC, m.id DESC",
                &[],
                filter,
                limit,
                offset,
            )
        })
    }

    /// Bumps `updated_at` to now iff at least one field changed and returns the post-patch row. Errors on an empty title or an unknown id.
    pub fn patch(&self, id: &str, patch: MeetingPatch) -> Result<Meeting> {
        if let Some(t) = patch.title.as_deref() {
            if t.trim().is_empty() {
                bail!("title must not be empty or whitespace");
            }
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let id_owned = id.to_string();
        // Dynamic UPDATE because SQLite cannot skip a missing bind with COALESCE. Kept inline since the field set is small and stable.
        self.db.with_conn(|conn| -> Result<()> {
            let mut sets: Vec<&str> = Vec::new();
            let mut args: Vec<rusqlite::types::Value> = Vec::new();
            if let Some(t) = patch.title.as_ref() {
                let t = t.trim().to_string();
                // SQLite evaluates every SET against the old row, so this compares with the title being replaced.
                sets.push(
                    "title_suggestions = CASE WHEN title IS ? THEN title_suggestions ELSE '[]' END",
                );
                args.push(t.clone().into());
                sets.push("title = ?");
                args.push(t.into());
            }
            if let Some(s) = patch.started_at {
                sets.push("started_at = ?");
                args.push(s.into());
            }
            if let Some(n) = patch.notes_md.as_ref() {
                sets.push("notes_md = ?");
                args.push(n.clone().into());
            }
            if let Some(t) = patch.transcript_json.as_ref() {
                sets.push("transcript_json = ?");
                args.push(t.clone().into());
            }
            // Tri-state enriched_md: outer None writes nothing; outer Some writes, with inner None becoming SQL NULL.
            if let Some(inner) = patch.enriched_md.as_ref() {
                sets.push("enriched_md = ?");
                match inner {
                    Some(s) => args.push(s.clone().into()),
                    None => args.push(rusqlite::types::Value::Null),
                }
            }
            if let Some(inner) = patch.ended_at.as_ref() {
                sets.push("ended_at = ?");
                match inner {
                    Some(v) => args.push((*v).into()),
                    None => args.push(rusqlite::types::Value::Null),
                }
            }
            if let Some(b) = patch.starred {
                sets.push("starred = ?");
                args.push((if b { 1i64 } else { 0i64 }).into());
            }
            match patch.archived {
                Some(true) => {
                    sets.push("archived_at = COALESCE(archived_at, ?)");
                    args.push(now_ms.into());
                }
                Some(false) => sets.push("archived_at = NULL"),
                None => {}
            }
            if let Some(e) = patch.stt_engine.as_ref() {
                sets.push("stt_engine = ?");
                args.push(e.clone().into());
            }
            if let Some(e) = patch.llm_model.as_ref() {
                sets.push("llm_model = ?");
                args.push(e.clone().into());
            }
            if let Some(e) = patch.template.as_ref() {
                sets.push("template = ?");
                args.push(e.clone().into());
            }
            if sets.is_empty() && patch.label_ids.is_none() {
                return Ok(());
            }
            sets.push("updated_at = ?");
            args.push(now_ms.into());
            let sql = format!("UPDATE meetings SET {} WHERE id = ?", sets.join(", "));
            args.push(id_owned.clone().into());
            let n = conn
                .execute(&sql, rusqlite::params_from_iter(args.iter()))
                .with_context(|| format!("update meeting id={id_owned}"))?;
            if n == 0 {
                bail!("meeting not found: {id_owned}");
            }

            if let Some(label_ids) = patch.label_ids.as_ref() {
                labels::set_for_meeting_conn(conn, &id_owned, label_ids)?;
            }
            Ok(())
        })?;
        self.get(id)?
            .ok_or_else(|| anyhow::anyhow!("patch: row vanished after update"))
    }

    /// `(id, home, cloud_hash)` for every meeting. A `None` home is this Mac, and a `None` hash is not known to be in the Cloud.
    #[allow(clippy::type_complexity)]
    pub fn cloud_hashes(&self) -> Result<Vec<(String, Option<String>, Option<String>)>> {
        self.db.with_conn(|conn| -> Result<_> {
            let mut stmt = conn
                .prepare_cached("SELECT id, cloud_device, NULLIF(cloud_hash, ?1) FROM meetings")?;
            let rows = stmt.query_map([crate::cloud_sync::UNCONFIRMED], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Changes whenever something a pushed bundle is built from, or the push state, changes. It reads counts, hashes and newest timestamps instead of every body.
    /// The hashes are in it whole because a pull can write a meeting without moving any count or newest timestamp.
    pub fn cloud_fingerprint(&self) -> Result<String> {
        self.db.with_conn(|conn| -> Result<_> {
            Ok(conn.query_row(
                "SELECT \
                   (SELECT count(*) || '/' || COALESCE(max(updated_at), 0) || '/' || COALESCE(group_concat(COALESCE(cloud_hash, '-')), '') FROM meetings), \
                   (SELECT count(*) || '/' || COALESCE(max(created_at), 0) || '/' || COALESCE(sum(length(content)), 0) FROM chat_messages), \
                   (SELECT count(*) || '/' || COALESCE(max(updated_at), 0) FROM labels), \
                   (SELECT count(*) FROM meeting_labels), \
                   (SELECT count(*) FROM cloud_deleted)",
                [],
                |r| {
                    Ok(format!(
                        "{}|{}|{}|{}|{}",
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?
                    ))
                },
            )?)
        })
    }

    /// Called on connect and disconnect, so this Mac's own meetings upload again under its new device id. Pending deletions go too.
    /// Copies of other Macs' meetings keep their home, or a reconnect would upload them as this one's.
    /// `own` is the device id being disconnected, which a separation cut off halfway leaves as the home of this Mac's own.
    pub fn clear_cloud_hashes(&self, own: Option<&str>) -> Result<()> {
        self.db.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            tx.execute(
                "UPDATE meetings SET cloud_device = NULL, cloud_hash = NULL, cloud_seq = NULL \
                 WHERE cloud_device IS NULL OR cloud_device = ?1",
                [own],
            )?;
            tx.execute("DELETE FROM cloud_deleted", [])?;
            tx.commit()
        })?;
        Ok(())
    }

    /// The document pushed to Yogurt Cloud, `None` for an unknown id. See [`bundle_value`].
    pub fn meeting_bundle(&self, id: &str) -> Result<Option<serde_json::Value>> {
        self.db.with_conn(|conn| {
            get_conn(conn, id)?
                .map(|m| bundle_conn(conn, &m))
                .transpose()
        })
    }

    /// FTS5 keyword search across title + notes_md + transcript_text, one page at a time.
    ///
    /// Empty or whitespace-only `query` short-circuits to [`Self::list_page`]; the Library UI relies on this when the search pill is cleared.
    ///
    /// A meeting matches when it has every word, in any order, and every `"quoted phrase"`.
    ///
    /// Newest first, as [`Self::list_page`] orders, since the Library groups the page under day headers.
    /// A date-shaped query ("10/6/26") also matches every meeting that started that local day.
    pub fn search_page(
        &self,
        query: &str,
        filter: &MeetingFilter,
        limit: usize,
        offset: usize,
    ) -> Result<MeetingPage> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.list_page(filter, limit, offset);
        }
        let match_expr = match_every_term(trimmed);
        let day = parse_short_date(trimmed).and_then(local_day_bounds_ms);
        let (day_start, day_end) = (day.map(|d| d.0), day.map(|d| d.1));
        const ON_DAY: &str = "(m.started_at >= :ds AND m.started_at < :de)";
        self.db.with_conn(|conn| {
            query_page(
                conn,
                &format!(
                    "meetings m WHERE (m.rowid IN (SELECT rowid FROM meetings_fts \
                         WHERE meetings_fts MATCH :q) OR {ON_DAY}) AND {FILTER_SQL}"
                ),
                "m.started_at DESC, m.id DESC",
                &[(":q", &match_expr), (":ds", &day_start), (":de", &day_end)],
                filter,
                limit,
                offset,
            )
        })
    }

    /// Top `limit` meetings for cross-meeting chat, each with a transcript excerpt around the matched terms.
    /// Unlike [`Self::search_page`], `terms` are ORed, so bm25 ranks a meeting higher the more of them it hits.
    /// No terms means the newest meetings. `range` is `[start, end)` unix ms on `started_at`.
    pub fn retrieve(
        &self,
        terms: &[String],
        range: Option<(i64, i64)>,
        limit: usize,
        archived: Option<bool>,
    ) -> Result<Vec<RetrievalHit>> {
        let (start, end) = range.unwrap_or((i64::MIN, i64::MAX));
        let match_expr = terms
            .iter()
            .map(|t| format!("\"{}\"*", t.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" OR ");
        self.db.with_conn(|conn| -> Result<Vec<RetrievalHit>> {
            let mut out = Vec::new();
            if match_expr.is_empty() {
                let mut stmt = conn.prepare_cached(concat!(
                    "SELECT ",
                    meeting_cols!(),
                    " FROM meetings m WHERE (?4 IS NULL OR (m.archived_at IS NOT NULL) = ?4) \
                          AND m.started_at >= ?1 AND m.started_at < ?2 \
                          ORDER BY m.started_at DESC LIMIT ?3"
                ))?;
                for r in stmt.query_map(params![start, end, limit as i64, archived], row_to_meeting)? {
                    out.push(RetrievalHit {
                        meeting: r?,
                        excerpt: String::new(),
                    });
                }
            } else {
                let mut stmt = conn.prepare_cached(concat!(
                    "SELECT ",
                    meeting_cols!(),
                    ", snippet(meetings_fts, 3, '', '', ' … ', 64) \
                     FROM meetings m \
                     JOIN meetings_fts f ON f.rowid = m.rowid \
                     WHERE meetings_fts MATCH ?1 AND (?5 IS NULL OR (m.archived_at IS NOT NULL) = ?5) \
                       AND m.started_at >= ?2 AND m.started_at < ?3 \
                     ORDER BY bm25(meetings_fts), m.started_at DESC \
                     LIMIT ?4"
                ))?;
                let rows = stmt.query_map(params![match_expr, start, end, limit as i64, archived], |r| {
                    Ok(RetrievalHit {
                        meeting: row_to_meeting(r)?,
                        excerpt: r.get(18)?,
                    })
                })?;
                for r in rows {
                    out.push(r?);
                }
            }
            Ok(out)
        })
    }

    /// Archives every unarchived meeting that started before `before` (unix ms) and has `label_id`, in one statement, or with `preview` only counts them.
    /// A `None` bound or label matches every meeting.
    /// `except` is the meeting being recorded, which must not vanish mid-meeting.
    /// Bumps `updated_at` so the Cloud panel sees meetings waiting to push. The markdown export does not show archive state, so it is not rewritten.
    pub fn archive_matching(
        &self,
        before: Option<i64>,
        label_id: Option<&str>,
        except: Option<&str>,
        preview: bool,
    ) -> Result<usize> {
        const MATCH: &str =
            "archived_at IS NULL AND (?1 IS NULL OR started_at < ?1) AND id IS NOT ?2 \
             AND (?3 IS NULL OR id IN (SELECT meeting_id FROM meeting_labels WHERE label_id = ?3))";
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.db.with_conn(|conn| -> Result<usize> {
            if preview {
                let n: i64 = conn.query_row(
                    &format!("SELECT COUNT(*) FROM meetings WHERE {MATCH}"),
                    params![before, except, label_id],
                    |r| r.get(0),
                )?;
                return Ok(n as usize);
            }
            Ok(conn.execute(
                &format!("UPDATE meetings SET archived_at = ?4, updated_at = ?4 WHERE {MATCH}"),
                params![before, except, label_id, now_ms],
            )?)
        })
    }

    pub fn delete_unless_snapshots(&self, id: &str) -> Result<bool> {
        Ok(self.db.conn().execute(
            "DELETE FROM meetings WHERE id = ?1
             AND NOT EXISTS (SELECT 1 FROM meeting_snapshots WHERE meeting_id = ?1)",
            [id],
        )? > 0)
    }

    /// `Ok(true)` if a row was removed, `Ok(false)` for an unknown id. Cascades to `chat_messages` via the V003b FK rebuild.
    pub fn delete(&self, id: &str) -> Result<bool> {
        let id_owned = id.to_string();
        self.db.with_conn(|conn| {
            let n = conn.execute("DELETE FROM meetings WHERE id = ?1", params![id_owned])?;
            Ok(n > 0)
        })
    }
}

/// Every term is quoted, which keeps FTS5 operators (`OR`, `NEAR`, column filters) out: typing `notes:foo` searches the literal string.
fn match_every_term(query: &str) -> String {
    let query = query.replace(['\u{201c}', '\u{201d}'], "\"");
    let mut terms = Vec::new();
    for (i, part) in query.split('"').enumerate() {
        if i % 2 == 0 {
            terms.extend(part.split_whitespace().map(|w| format!("\"{w}\"")));
        } else {
            terms.push(format!("\"{part}\""));
        }
    }
    let mut expr = terms.join(" ");
    let ends_in_closed_quote = query.ends_with('"') && query.matches('"').count().is_multiple_of(2);
    if !ends_in_closed_quote {
        expr.push('*');
    }
    expr
}

/// `M/D/YY` in local time ("10/6/26"), the date format the user types
/// into titles and search.
/// A title yogurt picked rather than the user: `Meeting <M/D/YY>` or `Untitled meeting`.
/// Any date counts, since a recording that starts past midnight or in another timezone moves `started_at` off the day in the title.
pub fn is_default_title(title: &str) -> bool {
    let t = title.trim();
    t == "Untitled meeting"
        || t.strip_prefix("Meeting ")
            .and_then(parse_short_date)
            .is_some()
}

pub fn short_date(unix_ms: i64) -> String {
    let d = Local
        .timestamp_millis_opt(unix_ms)
        .single()
        .unwrap_or_else(Local::now);
    d.format("%-m/%-d/%y").to_string()
}

/// Parse `M/D/YY` or `M/D/YYYY`. Anything else is `None`.
fn parse_short_date(q: &str) -> Option<NaiveDate> {
    let mut it = q.split('/');
    let (m, d, y) = (it.next()?, it.next()?, it.next()?);
    if it.next().is_some() {
        return None;
    }
    let y: i32 = match y.len() {
        2 => 2000 + y.parse::<i32>().ok()?,
        4 => y.parse().ok()?,
        _ => return None,
    };
    NaiveDate::from_ymd_opt(y, m.parse().ok()?, d.parse().ok()?)
}

/// `[start, end)` unix ms of the local calendar day `d`.
fn local_day_bounds_ms(d: NaiveDate) -> Option<(i64, i64)> {
    let ms = |d: NaiveDate| {
        Local
            .from_local_datetime(&d.and_hms_opt(0, 0, 0)?)
            .earliest()
            .map(|t| t.timestamp_millis())
    };
    Some((ms(d)?, ms(d.succ_opt()?)?))
}

/// `{"v":1,"meeting":...,"chat":[...]}`. The hash of this document decides whether a meeting is pushed again, so it carries content only.
/// `updated_at` and each label's `position` and `updated_at` are left out because reordering labels or tagging another meeting must not change this meeting's hash.
/// A label's `renamed_at` is there only once it was renamed, so other meetings hash as before.
pub fn bundle_value(m: &Meeting, chat: &[crate::chat::ChatMessage]) -> serde_json::Value {
    use serde_json::json;
    let mut meeting = serde_json::to_value(m).expect("Meeting serializes");
    let obj = meeting.as_object_mut().expect("Meeting is an object");
    obj.remove("updated_at");
    obj.insert(
        "labels".into(),
        m.labels
            .iter()
            .map(|l| {
                let mut label = json!({ "id": l.id, "name": l.name, "color": l.color });
                if l.renamed_at > 0 {
                    label["renamed_at"] = l.renamed_at.into();
                }
                label
            })
            .collect(),
    );
    let chat: Vec<_> = chat
        .iter()
        .map(|c| json!({ "id": c.id, "role": c.role, "content": c.content, "created_at": c.created_at }))
        .collect();
    strip_nul(json!({ "v": 1, "meeting": meeting, "chat": chat }))
}

/// Postgres jsonb rejects U+0000 (22P05), and one such meeting would block its batch on every pass.
fn strip_nul(v: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match v {
        Value::String(s) => Value::String(s.replace('\0', "")),
        Value::Array(a) => Value::Array(a.into_iter().map(strip_nul).collect()),
        Value::Object(o) => Value::Object(
            o.into_iter()
                .map(|(k, v)| (k.replace('\0', ""), strip_nul(v)))
                .collect(),
        ),
        other => other,
    }
}

const SELECT_ALL_WHERE_ID: &str = concat!(
    "SELECT ",
    meeting_cols!(),
    " FROM meetings m WHERE m.id = ?1"
);

pub(crate) fn get_conn(conn: &Connection, id: &str) -> Result<Option<Meeting>> {
    let mut stmt = conn.prepare_cached(SELECT_ALL_WHERE_ID)?;
    let mut m = stmt.query_row(params![id], row_to_meeting).optional()?;
    if let Some(m) = m.as_mut() {
        let mut map = labels_for(conn, std::slice::from_ref(&m.id))?;
        m.labels = map.remove(&m.id).unwrap_or_default();
    }
    Ok(m)
}

pub(crate) fn bundle_conn(conn: &Connection, m: &Meeting) -> Result<serde_json::Value> {
    Ok(bundle_value(m, &crate::chat::list_conn(conn, &m.id)?))
}

/// Coerces SQL NULL on `notes_md` / `transcript_json` to `""` / `"[]"` because legacy rows may have NULLs there.
fn row_to_meeting(r: &rusqlite::Row<'_>) -> rusqlite::Result<Meeting> {
    let id: String = r.get(0)?;
    let title: Option<String> = r.get(1)?;
    let started_at: i64 = r.get(2)?;
    let ended_at: Option<i64> = r.get(3)?;
    let notes_md: Option<String> = r.get(4)?;
    let enriched_md: Option<String> = r.get(5)?;
    let transcript_json: Option<String> = r.get(6)?;
    let starred_i: i64 = r.get(7)?;
    let created_at_ms: i64 = r.get(8)?;
    let updated_at_ms: i64 = r.get(9)?;
    let stt_engine: Option<String> = r.get(10)?;
    let llm_model: Option<String> = r.get(11)?;
    let template: Option<String> = r.get(12)?;
    let source_json: Option<String> = r.get(15)?;
    let archived_at: Option<i64> = r.get(16)?;
    let title_suggestions: Option<String> = r.get(17)?;
    Ok(Meeting {
        id,
        title: title.unwrap_or_default(),
        started_at,
        ended_at,
        notes_md: notes_md.unwrap_or_default(),
        enriched_md,
        transcript_json: transcript_json.unwrap_or_else(|| "[]".into()),
        starred: starred_i != 0,
        stt_engine,
        llm_model,
        template,
        source: r.get(13)?,
        source_id: r.get(14)?,
        source_json: source_json.and_then(|j| serde_json::from_str(&j).ok()),
        archived_at: archived_at.map(ms_to_dt),
        title_suggestions: parse_suggestions(title_suggestions),
        created_at: ms_to_dt(created_at_ms),
        updated_at: ms_to_dt(updated_at_ms),
        labels: Vec::new(),
    })
}

/// One query hydrating labels for every id in `meeting_ids`. Returns an empty map without querying for an empty slice.
fn labels_for(
    conn: &Connection,
    meeting_ids: &[String],
) -> rusqlite::Result<HashMap<String, Vec<Label>>> {
    let mut map: HashMap<String, Vec<Label>> = HashMap::new();
    if meeting_ids.is_empty() {
        return Ok(map);
    }
    let placeholders = meeting_ids
        .iter()
        .map(|_| "?")
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT ml.meeting_id, l.id, l.name, l.color, l.position, l.updated_at, l.renamed_at \
         FROM meeting_labels ml JOIN labels l ON l.id = ml.label_id \
         WHERE ml.meeting_id IN ({placeholders}) \
         ORDER BY l.name COLLATE NOCASE"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(
        rusqlite::params_from_iter(meeting_ids.iter()),
        |r| -> rusqlite::Result<(String, Label)> {
            Ok((
                r.get(0)?,
                Label {
                    id: r.get(1)?,
                    name: r.get(2)?,
                    color: r.get(3)?,
                    position: r.get(4)?,
                    updated_at: r.get(5)?,
                    renamed_at: r.get(6)?,
                },
            ))
        },
    )?;
    for r in rows {
        let (meeting_id, label) = r?;
        map.entry(meeting_id).or_default().push(label);
    }
    Ok(map)
}

const FILTER_SQL: &str = "(:label IS NULL OR EXISTS (SELECT 1 FROM meeting_labels ml \
     WHERE ml.meeting_id = m.id AND ml.label_id = :label)) AND (:starred = 0 OR m.starred = 1) \
     AND (:archived IS NULL OR (m.archived_at IS NOT NULL) = :archived)";

/// Counts `from_where` (a `FROM` body whose table alias is `m`), then fetches one page of it.
/// `extra` binds the named parameters `from_where` and `order_by` use beyond `FILTER_SQL`.
fn query_page(
    conn: &Connection,
    from_where: &str,
    order_by: &str,
    extra: &[(&str, &dyn rusqlite::ToSql)],
    filter: &MeetingFilter,
    limit: usize,
    offset: usize,
) -> Result<MeetingPage> {
    let starred = i64::from(filter.starred);
    let archived = filter.archived.map(i64::from);
    let mut named: Vec<(&str, &dyn rusqlite::ToSql)> = extra.to_vec();
    named.push((":label", &filter.label_id));
    named.push((":starred", &starred));
    named.push((":archived", &archived));
    let total: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM {from_where}"),
            &*named,
            |r| r.get(0),
        )
        .context("count meetings")?;
    let (limit, offset) = (limit as i64, offset as i64);
    named.push((":limit", &limit));
    named.push((":offset", &offset));
    let mut stmt = conn.prepare(&format!(
        "SELECT m.id, m.title, m.started_at, m.ended_at, m.starred, m.stt_engine, m.llm_model, \
                m.enriched_md IS NOT NULL, m.source, \
                COALESCE(json_extract(m.source_json, '$.owner.name'), json_extract(m.source_json, '$.owner.email')), \
                m.title_suggestions \
         FROM {from_where} ORDER BY {order_by} LIMIT :limit OFFSET :offset"
    ))?;
    let mut meetings = stmt
        .query_map(&*named, |r| {
            Ok(MeetingSummary {
                id: r.get(0)?,
                title: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                started_at: r.get(2)?,
                ended_at: r.get(3)?,
                starred: r.get::<_, i64>(4)? != 0,
                stt_engine: r.get(5)?,
                llm_model: r.get(6)?,
                has_enriched: r.get(7)?,
                labels: Vec::new(),
                source: r.get(8)?,
                source_owner: r.get(9)?,
                title_suggestions: parse_suggestions(r.get(10)?),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let ids: Vec<String> = meetings.iter().map(|m| m.id.clone()).collect();
    let mut labels = labels_for(conn, &ids)?;
    for m in &mut meetings {
        m.labels = labels.remove(&m.id).unwrap_or_default();
    }
    Ok(MeetingPage {
        meetings,
        total: total as usize,
    })
}

fn ms_to_dt(ms: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(ms).single().unwrap_or_else(|| {
        // Saturating fallback keeps the projection infallible.
        Utc.timestamp_opt(0, 0).single().expect("epoch")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{ChatMessage, Role};

    fn fresh_repo() -> MeetingRepo {
        let db = Db::open_in_memory().expect("open in-memory db");
        MeetingRepo::new(db)
    }

    #[test]
    fn title_suggestions_wait_until_dismissed_or_renamed() {
        let repo = fresh_repo();
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let id = repo
            .create(NewMeeting {
                title: "Meeting 1/2/26".into(),
                ..Default::default()
            })
            .unwrap()
            .id;
        assert_eq!(repo.get(&id).unwrap().unwrap().title_suggestions, None);

        repo.suggest_titles(&id, &names(&["Q3 pricing", "Pricing"]))
            .unwrap();
        let m = repo.get(&id).unwrap().unwrap();
        assert_eq!(m.title_suggestions, Some(names(&["Q3 pricing", "Pricing"])));
        let summary = &repo
            .list_page(&MeetingFilter::default(), 10, 0)
            .unwrap()
            .meetings[0];
        assert_eq!(summary.title_suggestions, m.title_suggestions);

        // Re-saving the same title, as enhance does, keeps them.
        let same = MeetingPatch {
            title: Some("Meeting 1/2/26".into()),
            ..Default::default()
        };
        repo.patch(&id, same).unwrap();
        assert!(repo
            .get(&id)
            .unwrap()
            .unwrap()
            .title_suggestions
            .is_some_and(|s| s.len() == 2));

        repo.dismiss_title_suggestions(&id).unwrap();
        repo.suggest_titles(&id, &names(&["Again"])).unwrap();
        let m = repo.get(&id).unwrap().unwrap();
        assert_eq!(m.title_suggestions, Some(vec![]));
        assert!(!serde_json::to_value(&m)
            .unwrap()
            .as_object()
            .unwrap()
            .contains_key("title_suggestions"));

        let other = repo
            .create(NewMeeting {
                title: "Meeting 1/3/26".into(),
                ..Default::default()
            })
            .unwrap()
            .id;
        repo.suggest_titles(&other, &names(&["Hiring loop"]))
            .unwrap();
        let rename = MeetingPatch {
            title: Some("Hiring loop".into()),
            ..Default::default()
        };
        assert_eq!(
            repo.patch(&other, rename).unwrap().title_suggestions,
            Some(vec![])
        );
    }

    #[test]
    fn default_titles_are_the_ones_yogurt_picks() {
        assert!(is_default_title(&format!(
            "Meeting {}",
            short_date(1_700_000_000_000)
        )));
        assert!(is_default_title("Meeting 1/1/99"));
        assert!(is_default_title("Untitled meeting"));
        assert!(!is_default_title("Meeting"));
        assert!(!is_default_title("Meeting notes"));
        assert!(!is_default_title("Design crit 1/1/99"));
    }

    #[test]
    fn previous_enhance_stashes_restores_and_clears() {
        let repo = fresh_repo();
        let m = repo
            .create(NewMeeting {
                title: "T".into(),
                ..Default::default()
            })
            .unwrap();
        let enhance = |md: &str, model: &str| {
            repo.patch(
                &m.id,
                MeetingPatch {
                    enriched_md: Some(Some(md.into())),
                    llm_model: Some(model.into()),
                    template: Some("general".into()),
                    ..Default::default()
                },
            )
            .unwrap()
        };

        repo.stash_enhance(&m.id, true).unwrap();
        assert_eq!(
            repo.previous_enhance(&m.id).unwrap(),
            None,
            "a first enhance has nothing to go back to"
        );
        enhance("old notes", "model-a");

        repo.stash_enhance(&m.id, true).unwrap();
        enhance("new notes", "model-b");
        repo.stash_enhance(&m.id, true).unwrap();
        enhance("newest notes", "model-c");
        assert_eq!(
            repo.previous_enhance(&m.id).unwrap(),
            Some(PreviousEnhance {
                enriched_md: "old notes".into(),
                llm_model: Some("model-a".into()),
                template: Some("general".into()),
            })
        );
        assert!(
            !serde_json::to_string(&repo.get(&m.id).unwrap().unwrap())
                .unwrap()
                .contains("old notes"),
            "the previous version stays off the Meeting wire shape"
        );

        let restored = repo.restore_previous_enhance(&m.id).unwrap().unwrap();
        assert_eq!(restored.enriched_md.as_deref(), Some("old notes"));
        assert_eq!(restored.llm_model.as_deref(), Some("model-a"));
        assert_eq!(repo.previous_enhance(&m.id).unwrap(), None);
        assert!(
            search(&repo, "old", 10)
                .unwrap()
                .iter()
                .any(|h| h.id == m.id),
            "search indexes the restored notes"
        );
        assert_eq!(repo.restore_previous_enhance(&m.id).unwrap(), None);

        repo.stash_enhance(&m.id, true).unwrap();
        enhance("newer notes", "model-c");
        assert!(repo.clear_previous_enhance(&m.id).unwrap());
        assert!(!repo.clear_previous_enhance(&m.id).unwrap());
        assert_eq!(
            repo.get(&m.id).unwrap().unwrap().enriched_md.as_deref(),
            Some("newer notes")
        );
    }

    fn search(repo: &MeetingRepo, q: &str, limit: usize) -> Result<Vec<MeetingSummary>> {
        Ok(repo
            .search_page(q, &MeetingFilter::default(), limit, 0)?
            .meetings)
    }

    fn list(repo: &MeetingRepo) -> Vec<MeetingSummary> {
        repo.list_page(&MeetingFilter::default(), 100, 0)
            .unwrap()
            .meetings
    }

    #[test]
    fn it_creates_with_ulid_id_and_stamps() {
        let repo = fresh_repo();
        let m = repo
            .create(NewMeeting {
                title: "Standup".into(),
                started_at_unix_ms: None,
                ..Default::default()
            })
            .expect("create");
        assert_eq!(m.id.len(), 26, "id should be a 26-char ULID");
        assert_eq!(m.title, "Standup");
        assert_eq!(m.notes_md, "");
        assert_eq!(m.transcript_json, "[]");
        assert!(!m.starred);
        assert!(m.created_at <= chrono::Utc::now());
        assert_eq!(m.created_at, m.updated_at);
        assert_eq!(m.stt_engine, None, "new meetings have no stamp yet");
    }

    #[test]
    fn stt_engine_patch_persists_and_reads_back() {
        let repo = fresh_repo();
        let m = repo
            .create(NewMeeting {
                title: "Standup".into(),
                ..Default::default()
            })
            .unwrap();
        let patched = repo
            .patch(
                &m.id,
                MeetingPatch {
                    stt_engine: Some("local \u{b7} small.en".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(patched.stt_engine.as_deref(), Some("local \u{b7} small.en"));
        let reloaded = repo.get(&m.id).unwrap().unwrap();
        assert_eq!(
            reloaded.stt_engine.as_deref(),
            Some("local \u{b7} small.en")
        );
    }

    #[test]
    fn llm_model_patch_persists_and_reads_back() {
        let repo = fresh_repo();
        let m = repo
            .create(NewMeeting {
                title: "Standup".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(m.llm_model, None, "unenhanced meetings have no stamp");
        repo.patch(
            &m.id,
            MeetingPatch {
                llm_model: Some("MiniMax-Text-01".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let reloaded = repo.get(&m.id).unwrap().unwrap();
        assert_eq!(reloaded.llm_model.as_deref(), Some("MiniMax-Text-01"));
        assert_eq!(reloaded.template, None, "template is stamped separately");
        repo.patch(
            &m.id,
            MeetingPatch {
                template: Some("standup".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            repo.get(&m.id).unwrap().unwrap().template.as_deref(),
            Some("standup")
        );
        assert_eq!(
            list(&repo)[0].llm_model.as_deref(),
            Some("MiniMax-Text-01"),
            "the summary projects the column too"
        );
    }

    #[test]
    fn it_rejects_empty_title() {
        let repo = fresh_repo();
        let err = repo
            .create(NewMeeting {
                title: "   ".into(),
                started_at_unix_ms: None,
                ..Default::default()
            })
            .unwrap_err();
        assert!(err.to_string().contains("empty"));
    }

    #[test]
    fn it_lists_newest_first() {
        let repo = fresh_repo();
        let a = repo
            .create(NewMeeting {
                title: "Older".into(),
                started_at_unix_ms: Some(1_000_000),
                ..Default::default()
            })
            .unwrap();
        let b = repo
            .create(NewMeeting {
                title: "Newer".into(),
                started_at_unix_ms: Some(2_000_000),
                ..Default::default()
            })
            .unwrap();
        let xs = list(&repo);
        assert_eq!(xs.len(), 2);
        assert_eq!(xs[0].id, b.id, "newer first");
        assert_eq!(xs[1].id, a.id);
    }

    #[test]
    fn patch_updates_updated_at_and_touches_only_provided_fields() {
        let repo = fresh_repo();
        let m = repo
            .create(NewMeeting {
                title: "T1".into(),
                started_at_unix_ms: Some(1_000),
                ..Default::default()
            })
            .unwrap();
        let before = m.updated_at;
        // Sleep a tick so the updated_at delta is observable.
        std::thread::sleep(std::time::Duration::from_millis(2));
        let m2 = repo
            .patch(
                &m.id,
                MeetingPatch {
                    title: Some("T2".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(m2.title, "T2");
        assert_eq!(m2.notes_md, ""); // untouched
        assert!(m2.updated_at > before, "updated_at must advance");
        assert_eq!(m2.created_at, m.created_at, "created_at unchanged");
    }

    #[test]
    fn enriched_md_tri_state() {
        let repo = fresh_repo();
        let m = repo
            .create(NewMeeting {
                title: "T".into(),
                started_at_unix_ms: None,
                ..Default::default()
            })
            .unwrap();
        let m1 = repo
            .patch(
                &m.id,
                MeetingPatch {
                    enriched_md: Some(Some("**bold**".into())),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(m1.enriched_md.as_deref(), Some("**bold**"));
        let m2 = repo
            .patch(
                &m.id,
                MeetingPatch {
                    notes_md: Some("hi".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(m2.enriched_md.as_deref(), Some("**bold**"));
        let m3 = repo
            .patch(
                &m.id,
                MeetingPatch {
                    enriched_md: Some(None),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(m3.enriched_md.is_none(), "explicit clear should be NULL");
    }

    #[test]
    fn missing_id_returns_none_false_err() {
        let repo = fresh_repo();
        assert!(repo.get("nonesuch").unwrap().is_none());
        assert!(!repo.delete("nonesuch").unwrap());
        let err = repo
            .patch(
                "nonesuch",
                MeetingPatch {
                    title: Some("x".into()),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("not found"));
    }

    #[test]
    fn delete_returns_true_when_row_removed() {
        let repo = fresh_repo();
        let m = repo
            .create(NewMeeting {
                title: "T".into(),
                started_at_unix_ms: None,
                ..Default::default()
            })
            .unwrap();
        assert!(repo.delete(&m.id).unwrap());
        assert!(repo.get(&m.id).unwrap().is_none());
    }

    #[test]
    fn it_indexes_a_meeting_on_create_and_finds_by_title() {
        let repo = fresh_repo();
        let m = repo
            .create(NewMeeting {
                title: "Standup roadmap".into(),
                started_at_unix_ms: None,
                ..Default::default()
            })
            .unwrap();
        let hits = search(&repo, "standup", 50).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, m.id);
    }

    #[test]
    fn it_finds_by_notes_md_after_patch() {
        let repo = fresh_repo();
        let m = repo
            .create(NewMeeting {
                title: "T".into(),
                started_at_unix_ms: None,
                ..Default::default()
            })
            .unwrap();
        repo.patch(
            &m.id,
            MeetingPatch {
                notes_md: Some("- discuss palette".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let hits = search(&repo, "palette", 50).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, m.id);
    }

    #[test]
    fn it_finds_by_transcript_text_after_patch() {
        let repo = fresh_repo();
        let m = repo
            .create(NewMeeting {
                title: "T".into(),
                started_at_unix_ms: None,
                ..Default::default()
            })
            .unwrap();
        repo.patch(
            &m.id,
            MeetingPatch {
                transcript_json: Some(r#"[{"text":"shipping the homebrew formula"}]"#.into()),
                ..Default::default()
            },
        )
        .unwrap();
        let hits = search(&repo, "homebrew", 50).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, m.id);
    }

    #[test]
    fn transcript_stays_searchable_after_a_write_that_bypasses_patch() {
        let db = Db::open_in_memory().unwrap();
        let repo = MeetingRepo::new(db.clone());
        let m = repo
            .create(NewMeeting {
                title: "T".into(),
                ..Default::default()
            })
            .unwrap();
        repo.patch(
            &m.id,
            MeetingPatch {
                transcript_json: Some(r#"[{"text":"shipping the homebrew formula"}]"#.into()),
                ..Default::default()
            },
        )
        .unwrap();
        // The enhance path writes `meetings` with its own UPSERT.
        db.with_conn(|c| {
            c.execute(
                "UPDATE meetings SET enriched_md = '## Pricing' WHERE id = ?1",
                params![m.id],
            )
        })
        .unwrap();
        assert_eq!(search(&repo, "homebrew", 50).unwrap().len(), 1);
        assert_eq!(search(&repo, "pricing", 50).unwrap().len(), 1);
    }

    #[test]
    fn retrieve_ors_terms_ranks_by_hits_and_honors_the_range() {
        let repo = fresh_repo();
        let mk = |title: &str, ms: i64, transcript: &str, enriched: Option<&str>| {
            let m = repo
                .create(NewMeeting {
                    title: title.into(),
                    started_at_unix_ms: Some(ms),
                    ..Default::default()
                })
                .unwrap();
            repo.patch(
                &m.id,
                MeetingPatch {
                    transcript_json: Some(serde_json::json!([{ "text": transcript }]).to_string()),
                    enriched_md: Some(enriched.map(str::to_string)),
                    ..Default::default()
                },
            )
            .unwrap();
            m.id
        };
        let both = mk(
            "Sync",
            2_000,
            "Steven wants the pricing at twenty dollars",
            None,
        );
        let one = mk(
            "Roadmap",
            3_000,
            "nothing relevant",
            Some("## Pricing\n- tiers"),
        );
        mk("Lunch", 4_000, "sandwiches", None);
        let early = mk("Old sync", 500, "Steven pricing pricing", None);

        let terms = ["steven".to_string(), "pricing".to_string()];
        let hits = repo
            .retrieve(&terms, Some((1_000, 10_000)), 8, Some(false))
            .unwrap();
        let ids: Vec<&str> = hits.iter().map(|h| h.meeting.id.as_str()).collect();
        assert_eq!(ids, [both.as_str(), one.as_str()]);
        assert!(
            hits[0].excerpt.contains("pricing at twenty"),
            "{:?}",
            hits[0].excerpt
        );

        let all = repo.retrieve(&terms, None, 8, Some(false)).unwrap();
        assert!(all.iter().any(|h| h.meeting.id == early));

        let newest = repo
            .retrieve(&[], Some((1_000, 10_000)), 2, Some(false))
            .unwrap();
        assert_eq!(newest.len(), 2);
        assert_eq!(newest[0].meeting.title, "Lunch");
    }

    #[test]
    fn it_removes_from_index_on_delete() {
        let repo = fresh_repo();
        let m = repo
            .create(NewMeeting {
                title: "Findable".into(),
                started_at_unix_ms: None,
                ..Default::default()
            })
            .unwrap();
        assert!(repo.delete(&m.id).unwrap());
        let hits = search(&repo, "findable", 50).unwrap();
        assert!(hits.is_empty(), "delete must drop the FTS index row");
    }

    #[test]
    fn it_returns_full_list_on_empty_query() {
        let repo = fresh_repo();
        repo.create(NewMeeting {
            title: "A".into(),
            started_at_unix_ms: Some(1_000),
            ..Default::default()
        })
        .unwrap();
        repo.create(NewMeeting {
            title: "B".into(),
            started_at_unix_ms: Some(2_000),
            ..Default::default()
        })
        .unwrap();
        let hits = search(&repo, "", 50).unwrap();
        let list = list(&repo);
        assert_eq!(hits.len(), list.len());
        assert_eq!(
            hits.iter().map(|m| &m.id).collect::<Vec<_>>(),
            list.iter().map(|m| &m.id).collect::<Vec<_>>(),
        );
    }

    #[test]
    fn search_lists_newest_first_inside_a_label_too() {
        let repo = fresh_repo();
        let mk = |title: &str, at, notes: &str| {
            let m = repo
                .create(NewMeeting {
                    title: title.into(),
                    started_at_unix_ms: Some(at),
                    ..Default::default()
                })
                .unwrap();
            repo.patch(
                &m.id,
                MeetingPatch {
                    notes_md: Some(notes.into()),
                    ..Default::default()
                },
            )
            .unwrap();
            m.id
        };
        // The oldest meeting says "palette" most, so a relevance rank would put it first.
        let old = mk("A", 1_000, "- palette refresh\n- palette tokens\n- palette");
        let mid = mk("B", 2_000, "- palette discussion");
        let new = mk("C", 3_000, "- palette");
        let labels = crate::LabelRepo::new(repo.db.clone());
        let (l, _) = labels.find_or_create("Design", None).unwrap();
        for id in [&old, &mid] {
            labels
                .set_for_meeting(id, std::slice::from_ref(&l.id))
                .unwrap();
        }
        let ids = |f: &MeetingFilter| -> Vec<String> {
            let p = repo.search_page("palette", f, 25, 0).unwrap();
            p.meetings.into_iter().map(|m| m.id).collect()
        };
        assert_eq!(
            ids(&MeetingFilter::default()),
            [new, mid.clone(), old.clone()]
        );
        let by_label = MeetingFilter {
            label_id: Some(l.id.clone()),
            ..Default::default()
        };
        assert_eq!(ids(&by_label), [mid, old]);
    }

    #[test]
    fn it_cascade_deletes_chat_messages() {
        let db = Db::open_in_memory().expect("open in-memory db");
        let repo = MeetingRepo::new(db.clone());
        let m = repo
            .create(NewMeeting {
                title: "Standup".into(),
                started_at_unix_ms: None,
                ..Default::default()
            })
            .unwrap();
        let msg1 = ChatMessage::new(&m.id, Role::User, "ping");
        let msg2 = ChatMessage::new(&m.id, Role::Assistant, "pong");
        db.insert_chat_message(&msg1).unwrap();
        db.insert_chat_message(&msg2).unwrap();
        assert_eq!(db.list_chat_messages(&m.id).unwrap().len(), 2);
        assert!(repo.delete(&m.id).unwrap());
        assert_eq!(
            db.list_chat_messages(&m.id).unwrap().len(),
            0,
            "chat_messages must cascade-delete with the parent meeting"
        );
    }

    #[test]
    fn date_query_returns_that_local_day_then_text_matches() {
        let repo = fresh_repo();
        let at = |y, mo, d, h| {
            Local
                .with_ymd_and_hms(y, mo, d, h, 0, 0)
                .unwrap()
                .timestamp_millis()
        };
        let mk = |title: &str, ms| {
            repo.create(NewMeeting {
                title: title.into(),
                started_at_unix_ms: Some(ms),
                ..Default::default()
            })
            .unwrap()
        };
        let morning = mk("Standup", at(2026, 10, 6, 0));
        let night = mk("Retro", at(2026, 10, 6, 23));
        mk("Next day", at(2026, 10, 7, 0));
        let typed = mk("Planning 10/6/26", at(2026, 9, 1, 12));

        let ids = |q: &str| -> Vec<String> {
            search(&repo, q, 50)
                .unwrap()
                .into_iter()
                .map(|m| m.id)
                .collect()
        };
        assert_eq!(
            ids("10/6/26"),
            vec![night.id.clone(), morning.id.clone(), typed.id]
        );
        assert_eq!(ids("10/6/2026")[..2], [night.id, morning.id]);
        assert_eq!(short_date(at(2026, 10, 6, 9)), "10/6/26");
        assert_eq!(parse_short_date("13/1/26"), None);
        assert_eq!(parse_short_date("10/6"), None);
    }
    fn imported(source_id: &str, title: &str) -> ImportedMeeting {
        ImportedMeeting {
            id: format!("id-{source_id}"),
            title: title.into(),
            started_at: 1_000,
            ended_at: 5_000,
            notes_md: "typed".into(),
            enriched_md: Some("### Summary\n\n- zebrafish budget".into()),
            transcript_json: r#"[{"ts_ms":0,"channel":"them","text":"quokka remarks"}]"#.into(),
            source: "granola".into(),
            source_id: source_id.into(),
            source_json: serde_json::json!({ "owner": { "name": "Pat", "email": "p@example.com" } }),
            labels: vec![
                ImportedLabel::named("Clients"),
                ImportedLabel::named("clients"),
                ImportedLabel::named("Q4"),
            ],
            stt_engine: None,
            llm_model: None,
            template: None,
            title_suggestions: None,
            chat: Vec::new(),
        }
    }

    #[test]
    fn a_phone_bundle_imports_as_the_meeting_it_pushed_with_its_chat() {
        let repo = fresh_repo();
        let bundle = serde_json::json!({
            "v": 1,
            "meeting": {
                "id": "01PHONE", "title": "Walk and talk", "started_at": 1_000, "ended_at": 9_000,
                "notes_md": "typed on the phone", "enriched_md": "### Summary", "transcript_json": r#"[{"ts_ms":0,"channel":"them","text":"hi"}]"#,
                "stt_engine": "cloud · nova-3 · phone", "llm_model": "m1", "template": "standup",
                "title_suggestions": ["Morning walk", "Errands plan"],
                "labels": [{ "id": "l", "name": "Walks", "color": "lilac" }, { "id": "e", "name": "Errands", "color": "neon" }, { "id": "x", "name": "   " }, { "id": "y", "name": "y".repeat(41) }],
            },
            "chat": [
                { "id": "c1", "role": "user", "content": "what?", "created_at": 5 },
                { "id": "c2", "role": "assistant", "content": "this", "created_at": 6 },
            ],
        });
        let m = repo
            .import(ImportedMeeting::from_phone(
                "local-1", "01PHONE", "Pixel", &bundle,
            ))
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                m.title.as_str(),
                m.started_at,
                m.ended_at,
                m.notes_md.as_str()
            ),
            ("Walk and talk", 1_000, Some(9_000), "typed on the phone")
        );
        assert_eq!(m.enriched_md.as_deref(), Some("### Summary"));
        assert_eq!(
            m.transcript_json,
            r#"[{"ts_ms":0,"channel":"them","text":"hi"}]"#
        );
        assert_eq!(
            (
                m.stt_engine.as_deref(),
                m.llm_model.as_deref(),
                m.template.as_deref()
            ),
            (Some("cloud · nova-3 · phone"), Some("m1"), Some("standup"))
        );
        assert_eq!(
            (m.source.as_deref(), m.source_id.as_deref()),
            (Some("phone"), Some("01PHONE"))
        );
        assert_eq!(
            m.title_suggestions,
            Some(vec!["Morning walk".into(), "Errands plan".into()])
        );
        assert_eq!(m.source_json.as_ref().unwrap()["device"], "Pixel");
        // A new label takes the phone's color, and one this Mac cannot store gets its own.
        let mut labels: Vec<_> = m
            .labels
            .iter()
            .map(|l| (l.name.as_str(), l.color.as_str()))
            .collect();
        labels.sort();
        assert_eq!(labels, [("Errands", "blue"), ("Walks", "lilac")]);
        let chat = repo.db.list_chat_messages("local-1").unwrap();
        let chat: Vec<_> = chat
            .iter()
            .map(|c| (c.id.as_str(), c.role, c.content.as_str()))
            .collect();
        assert_eq!(
            chat,
            [("c1", Role::User, "what?"), ("c2", Role::Assistant, "this")]
        );

        assert!(
            repo.import(ImportedMeeting::from_phone(
                "local-2", "01PHONE", "Pixel", &bundle
            ))
            .unwrap()
            .is_none(),
            "a rerun is a no-op"
        );
    }

    #[test]
    fn a_sparse_phone_bundle_still_imports() {
        let repo = fresh_repo();
        let m = repo
            .import(ImportedMeeting::from_phone(
                "local-3",
                "01SPARSE",
                "Phone",
                &serde_json::json!({ "v": 1, "meeting": { "started_at": 7, "title": "  " } }),
            ))
            .unwrap()
            .unwrap();
        assert_eq!(
            (m.title.as_str(), m.ended_at, m.transcript_json.as_str()),
            ("Untitled meeting", Some(7), "[]")
        );
        assert!(repo.db.list_chat_messages("local-3").unwrap().is_empty());
    }

    #[test]
    fn import_writes_everything_once_and_is_searchable() {
        let repo = fresh_repo();
        let m = repo
            .import(imported("not_1", "Synthetic"))
            .unwrap()
            .unwrap();
        assert_eq!(
            (m.source.as_deref(), m.source_id.as_deref()),
            (Some("granola"), Some("not_1"))
        );
        assert_eq!(m.ended_at, Some(5_000));
        assert_eq!(m.stt_engine, None);
        assert_eq!(m.llm_model, None);
        assert_eq!(m.template, None);
        let json = m.source_json.as_ref().unwrap();
        assert_eq!(json["owner"]["email"], "p@example.com");
        assert!(json["imported_at"].is_string());
        let names: Vec<_> = m.labels.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["Clients", "Q4"]);

        for q in ["quokka", "zebrafish", "typed"] {
            assert_eq!(search(&repo, q, 10).unwrap().len(), 1, "{q}");
        }
        let summary = &list(&repo)[0];
        assert_eq!(summary.source.as_deref(), Some("granola"));
        assert_eq!(summary.source_owner.as_deref(), Some("Pat"));

        assert_eq!(
            repo.imported_source_ids("granola").unwrap(),
            ["not_1".to_string()].into_iter().collect()
        );
    }

    #[test]
    fn import_never_overwrites_an_existing_meeting() {
        let repo = fresh_repo();
        let first = repo.import(imported("not_1", "Original")).unwrap().unwrap();
        repo.patch(
            &first.id,
            MeetingPatch {
                title: Some("Edited".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let mut again = imported("not_1", "Granola changed it");
        again.id = "another-id".into();
        assert!(repo.import(again).unwrap().is_none());
        assert_eq!(list(&repo).len(), 1);
        assert_eq!(repo.get(&first.id).unwrap().unwrap().title, "Edited");
        assert!(repo.get("another-id").unwrap().is_none());
    }

    #[test]
    fn id_for_source_names_the_first_of_two_copies() {
        let repo = fresh_repo();
        repo.db
            .conn()
            .execute_batch(
                "INSERT INTO meetings (id, title, started_at, created_at, source, source_id) \
                 VALUES ('a', 't', 0, 2, 'granola', 'n'), ('b', 't', 0, 1, 'granola', 'n');",
            )
            .unwrap();
        assert_eq!(
            repo.id_for_source("granola", "n").unwrap().as_deref(),
            Some("b")
        );
        assert!(repo.import(imported("n", "Third")).unwrap().is_none());
    }

    #[test]
    fn a_failed_import_rolls_back_the_row() {
        let repo = fresh_repo();
        let mut bad = imported("not_1", "Half written");
        bad.labels = vec![ImportedLabel::named("x".repeat(41))];
        assert!(repo.import(bad).is_err());
        assert!(list(&repo).is_empty());
        assert!(repo.imported_source_ids("granola").unwrap().is_empty());
    }

    #[test]
    fn meetings_recorded_here_keep_their_bundle_without_source_fields() {
        let repo = fresh_repo();
        let m = repo
            .create(NewMeeting {
                title: "Native".into(),
                ..Default::default()
            })
            .unwrap();
        let v = serde_json::to_value(&m).unwrap();
        for k in ["source", "source_id", "source_json"] {
            assert!(
                v.get(k).is_none(),
                "{k} must not change a native meeting's hash"
            );
        }
    }

    #[test]
    fn bundle_serialization_is_pinned() {
        use crate::chat::{ChatMessage, Role};
        let at = |ms| ms_to_dt(ms);
        let m = Meeting {
            id: "m1".into(),
            title: "Stand\0up".into(),
            started_at: 1000,
            ended_at: Some(2000),
            notes_md: "notes".into(),
            enriched_md: None,
            transcript_json: "[]".into(),
            starred: true,
            stt_engine: Some("local".into()),
            llm_model: None,
            template: None,
            source: None,
            source_id: None,
            source_json: None,
            archived_at: None,
            title_suggestions: None,
            created_at: at(1000),
            updated_at: at(9999),
            labels: vec![Label {
                id: "l1".into(),
                name: "Sales".into(),
                color: "blue".into(),
                position: 3,
                updated_at: 42,
                renamed_at: 0,
            }],
        };
        let chat = ChatMessage {
            id: "c1".into(),
            meeting_id: "m1".into(),
            role: Role::User,
            content: "hi".into(),
            created_at: 1500,
        };
        assert_eq!(
            bundle_value(&m, &[chat]).to_string(),
            r#"{"chat":[{"content":"hi","created_at":1500,"id":"c1","role":"user"}],"meeting":{"created_at":"1970-01-01T00:00:01Z","ended_at":2000,"enriched_md":null,"id":"m1","labels":[{"color":"blue","id":"l1","name":"Sales"}],"llm_model":null,"notes_md":"notes","starred":true,"started_at":1000,"stt_engine":"local","template":null,"title":"Standup","transcript_json":"[]"},"v":1}"#
        );
    }

    #[test]
    fn cloud_hash_round_trip_and_bundle_ignores_updated_at() {
        let repo = fresh_repo();
        let m = repo
            .create(NewMeeting {
                title: "A".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(repo.cloud_hashes().unwrap(), [(m.id.clone(), None, None)]);
        let before = repo.meeting_bundle(&m.id).unwrap().unwrap();
        repo.cloud_stored(&m.id, None, "abc", Some(4)).unwrap();
        assert_eq!(
            repo.cloud_hashes().unwrap(),
            [(m.id.clone(), None, Some("abc".into()))]
        );
        assert_eq!(repo.get(&m.id).unwrap().unwrap().updated_at, m.updated_at);
        assert_eq!(repo.meeting_bundle(&m.id).unwrap().unwrap(), before);
        repo.clear_cloud_hashes(None).unwrap();
        assert_eq!(repo.cloud_hashes().unwrap(), [(m.id.clone(), None, None)]);
        assert_eq!(repo.cloud_outgoing(&m.id).unwrap().unwrap().base, None);
        assert!(repo.meeting_bundle("nope").unwrap().is_none());
    }

    #[test]
    fn the_cloud_fingerprint_moves_with_edits_pushes_and_deletions() {
        let repo = fresh_repo();
        let m = repo
            .create(NewMeeting {
                title: "A".into(),
                ..Default::default()
            })
            .unwrap();
        let mut last = repo.cloud_fingerprint().unwrap();
        assert_eq!(
            repo.cloud_fingerprint().unwrap(),
            last,
            "reading changes nothing"
        );
        let moved = |what: &str, last: &mut String| {
            let now = repo.cloud_fingerprint().unwrap();
            assert_ne!(&now, last, "{what}");
            *last = now;
        };
        std::thread::sleep(std::time::Duration::from_millis(5));
        repo.patch(
            &m.id,
            MeetingPatch {
                notes_md: Some("edited".into()),
                ..Default::default()
            },
        )
        .unwrap();
        moved("an edit", &mut last);
        repo.cloud_stored(&m.id, None, "abc", Some(1)).unwrap();
        moved("a push", &mut last);
        repo.cloud_stored(&m.id, None, "abd", None).unwrap();
        moved("a push the Cloud settled the other way", &mut last);
        repo.clear_cloud_hashes(None).unwrap();
        moved("a cleared hash", &mut last);
        repo.cloud_stored(&m.id, None, "abc", Some(2)).unwrap();
        moved("a second push", &mut last);
        repo.delete(&m.id).unwrap();
        moved("a deletion", &mut last);
    }

    #[test]
    fn deleting_a_pushed_meeting_leaves_a_tombstone_until_cleared() {
        let repo = fresh_repo();
        let mk = |t: &str| {
            repo.create(NewMeeting {
                title: t.into(),
                ..Default::default()
            })
            .unwrap()
        };
        let (pushed, never) = (mk("Pushed"), mk("Never"));
        repo.cloud_stored(&pushed.id, Some("mac-a"), "h", Some(7))
            .unwrap();
        assert!(repo.cloud_tombstones().unwrap().is_empty());
        repo.delete(&never.id).unwrap();
        assert!(repo.cloud_tombstones().unwrap().is_empty());
        repo.delete(&pushed.id).unwrap();
        let t = repo.cloud_tombstones().unwrap().remove(0);
        assert_eq!(
            (t.meeting_id.as_str(), t.home.as_deref(), t.base),
            (pushed.id.as_str(), Some("mac-a"), Some(7))
        );
        assert!((chrono::Utc::now().timestamp_millis() - t.deleted_at).abs() < 60_000);
        let older = crate::CloudTombstone {
            deleted_at: t.deleted_at - 1,
            ..t.clone()
        };
        repo.clear_cloud_tombstone(&older).unwrap();
        assert_eq!(repo.cloud_tombstones().unwrap(), std::slice::from_ref(&t));
        repo.clear_cloud_tombstone(&t).unwrap();
        assert!(repo.cloud_tombstones().unwrap().is_empty());
    }

    fn seed(repo: &MeetingRepo, n: usize) -> Vec<Meeting> {
        (0..n)
            .map(|i| {
                repo.create(NewMeeting {
                    title: format!("Sync {i}"),
                    started_at_unix_ms: Some(1_000 * (i as i64 + 1)),
                    ..Default::default()
                })
                .unwrap()
            })
            .collect()
    }

    #[test]
    fn list_page_reports_total_before_paging_and_orders_newest_first() {
        let repo = fresh_repo();
        let ms = seed(&repo, 7);
        let f = MeetingFilter::default();
        let p1 = repo.list_page(&f, 3, 0).unwrap();
        let p3 = repo.list_page(&f, 3, 6).unwrap();
        let past = repo.list_page(&f, 3, 30).unwrap();
        assert_eq!(p1.total, 7);
        assert_eq!(
            p1.meetings
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            [&ms[6].id, &ms[5].id, &ms[4].id]
        );
        assert_eq!(p3.meetings.len(), 1);
        assert_eq!(p3.meetings[0].id, ms[0].id);
        assert!(past.meetings.is_empty());
        assert_eq!(past.total, 7);
    }

    #[test]
    fn equal_start_times_page_stably_by_id() {
        let repo = fresh_repo();
        for i in 0..5 {
            repo.create(NewMeeting {
                title: format!("Same {i}"),
                started_at_unix_ms: Some(5_000),
                ..Default::default()
            })
            .unwrap();
        }
        let f = MeetingFilter::default();
        let ids: Vec<String> = (0..5)
            .flat_map(|o| repo.list_page(&f, 1, o).unwrap().meetings)
            .map(|m| m.id)
            .collect();
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.reverse();
        assert_eq!(ids, sorted, "id DESC breaks the tie, with no repeats");
    }

    #[test]
    fn filters_apply_before_total_and_paging() {
        let repo = fresh_repo();
        let ms = seed(&repo, 6);
        let labels = crate::LabelRepo::new(repo.db.clone());
        let (l, _) = labels.find_or_create("Sales", None).unwrap();
        for m in [&ms[0], &ms[2], &ms[4]] {
            labels
                .set_for_meeting(&m.id, std::slice::from_ref(&l.id))
                .unwrap();
        }
        for m in [&ms[2], &ms[3]] {
            repo.patch(
                &m.id,
                MeetingPatch {
                    starred: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        }

        let by_label = MeetingFilter {
            label_id: Some(l.id.clone()),
            starred: false,
            ..Default::default()
        };
        let page = repo.list_page(&by_label, 2, 0).unwrap();
        assert_eq!(page.total, 3);
        assert_eq!(page.meetings[0].id, ms[4].id);
        assert_eq!(page.meetings[0].labels[0].name, "Sales");

        let starred = MeetingFilter {
            label_id: None,
            starred: true,
            ..Default::default()
        };
        let page = repo.list_page(&starred, 1, 1).unwrap();
        assert_eq!(page.total, 2);
        assert_eq!(page.meetings[0].id, ms[2].id);

        let both = MeetingFilter {
            label_id: Some(l.id),
            starred: true,
            ..Default::default()
        };
        let page = repo.list_page(&both, 25, 0).unwrap();
        assert_eq!((page.total, page.meetings.len()), (1, 1));
        assert_eq!(page.meetings[0].id, ms[2].id);
    }

    #[test]
    fn summary_flags_enriched_notes() {
        let repo = fresh_repo();
        let ms = seed(&repo, 2);
        repo.patch(
            &ms[0].id,
            MeetingPatch {
                enriched_md: Some(Some("# Notes".into())),
                ..Default::default()
            },
        )
        .unwrap();
        let by_id: HashMap<String, bool> = list(&repo)
            .into_iter()
            .map(|m| (m.id, m.has_enriched))
            .collect();
        assert!(by_id[&ms[0].id]);
        assert!(!by_id[&ms[1].id]);
    }

    #[test]
    fn search_page_counts_the_whole_match_and_honors_filters() {
        let repo = fresh_repo();
        for i in 0..5 {
            let m = repo
                .create(NewMeeting {
                    title: format!("Budget review {i}"),
                    started_at_unix_ms: Some(1_000 * (i + 1)),
                    ..Default::default()
                })
                .unwrap();
            if i % 2 == 0 {
                repo.patch(
                    &m.id,
                    MeetingPatch {
                        starred: Some(true),
                        ..Default::default()
                    },
                )
                .unwrap();
            }
        }
        seed(&repo, 3);
        let none = MeetingFilter::default();
        let p = repo.search_page("budget", &none, 2, 2).unwrap();
        assert_eq!(p.total, 5);
        assert_eq!(p.meetings.len(), 2);

        let starred = MeetingFilter {
            label_id: None,
            starred: true,
            ..Default::default()
        };
        let p = repo.search_page("budget", &starred, 25, 0).unwrap();
        assert_eq!(p.total, 3);
        assert!(p.meetings.iter().all(|m| m.starred));

        let p = repo.search_page("  ", &none, 25, 0).unwrap();
        assert_eq!(p.total, 8, "blank query lists everything");
    }

    #[test]
    fn search_matches_every_word_in_any_order_and_a_quoted_phrase_exactly() {
        let repo = fresh_repo();
        let mk = |title: &str, at, notes: &str| {
            let m = repo
                .create(NewMeeting {
                    title: title.into(),
                    started_at_unix_ms: Some(at),
                    ..Default::default()
                })
                .unwrap();
            repo.patch(
                &m.id,
                MeetingPatch {
                    notes_md: Some(notes.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        };
        mk("Phrase", 5_000, "pricing decision");
        mk("Reversed", 4_000, "a decision on pricing");
        mk("Pricing", 3_000, "the decision we made");
        mk("One word", 2_000, "pricing only");
        mk("Symbols", 1_000, "notes:foo OR follow-up");

        let titles = |q: &str| -> Vec<String> {
            let found = search(&repo, q, 50).unwrap_or_else(|e| panic!("{q:?}: {e}"));
            found.into_iter().map(|m| m.title).collect()
        };
        let both_words = ["Phrase", "Reversed", "Pricing"];
        for q in [
            "pricing decision",
            "decision pricing",
            "pricing dec",
            "- pricing - decision",
        ] {
            assert_eq!(titles(q), both_words, "{q:?}");
        }
        for q in [
            "\"pricing decision\"",
            "\u{201c}pricing decision\u{201d}",
            "\"pricing dec",
        ] {
            assert_eq!(titles(q), ["Phrase"], "{q:?}");
        }
        assert_eq!(titles("\"a decision\" pricing"), ["Reversed"]);
        assert_eq!(
            titles("pri decision"),
            [""; 0],
            "a finished word matches whole"
        );
        assert_eq!(
            titles("\"pricing dec\""),
            [""; 0],
            "a closed quote matches whole words"
        );
        for q in ["notes:foo", "foo OR", "follow-up", "up foo"] {
            assert_eq!(titles(q), ["Symbols"], "{q:?}");
        }
        for q in [
            "pricing OR foo",
            "pricing NOT decision",
            "\"",
            "\"\"",
            "-",
            "*",
            "(",
        ] {
            assert_eq!(titles(q), [""; 0], "{q:?}");
        }
    }

    #[test]
    fn search_page_total_includes_day_matches_without_duplicates() {
        let repo = fresh_repo();
        let noon = |d| {
            Local
                .with_ymd_and_hms(2026, 10, d, 12, 0, 0)
                .unwrap()
                .timestamp_millis()
        };
        let mk = |title: &str, ms| {
            repo.create(NewMeeting {
                title: title.into(),
                started_at_unix_ms: Some(ms),
                ..Default::default()
            })
            .unwrap()
        };
        mk("Standup", noon(6));
        mk("Planning 10/6/26", noon(6));
        mk("Other", noon(7));
        let p = repo
            .search_page("10/6/26", &MeetingFilter::default(), 1, 1)
            .unwrap();
        assert_eq!(p.total, 2);
        assert_eq!(p.meetings.len(), 1);
    }

    fn archive(repo: &MeetingRepo, id: &str, on: bool) -> Meeting {
        repo.patch(
            id,
            MeetingPatch {
                archived: Some(on),
                ..Default::default()
            },
        )
        .unwrap()
    }

    #[test]
    fn archived_meetings_leave_every_listing_but_their_own() {
        let repo = fresh_repo();
        let noon = |d| {
            Local
                .with_ymd_and_hms(2026, 10, d, 12, 0, 0)
                .unwrap()
                .timestamp_millis()
        };
        let mk = |title: &str, ms| {
            repo.create(NewMeeting {
                title: title.into(),
                started_at_unix_ms: Some(ms),
                ..Default::default()
            })
            .unwrap()
        };
        let old = mk("Budget review old", noon(6));
        let new = mk("Budget review new", noon(7));
        let labels = crate::LabelRepo::new(repo.db.clone());
        let (l, _) = labels.find_or_create("Sales", None).unwrap();
        for m in [&old, &new] {
            labels
                .set_for_meeting(&m.id, std::slice::from_ref(&l.id))
                .unwrap();
            repo.patch(
                &m.id,
                MeetingPatch {
                    starred: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        }

        let first = archive(&repo, &old.id, true);
        let at = first.archived_at.expect("archived_at is set");
        assert!(first.starred, "archiving keeps the star");
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert_eq!(
            archive(&repo, &old.id, true).archived_at,
            Some(at),
            "archiving again keeps the first date"
        );

        let ids = |p: MeetingPage| p.meetings.into_iter().map(|m| m.id).collect::<Vec<_>>();
        let only_new = vec![new.id.clone()];
        let only_old = vec![old.id.clone()];
        let unarchived = [
            MeetingFilter::default(),
            MeetingFilter {
                starred: true,
                ..Default::default()
            },
            MeetingFilter {
                label_id: Some(l.id.clone()),
                ..Default::default()
            },
        ];
        for f in &unarchived {
            assert_eq!(ids(repo.list_page(f, 25, 0).unwrap()), only_new, "{f:?}");
            assert_eq!(ids(repo.search_page("budget", f, 25, 0).unwrap()), only_new);
        }
        let none = MeetingFilter::default();
        assert_eq!(repo.search_page("10/6/26", &none, 25, 0).unwrap().total, 0);

        let archived = MeetingFilter {
            archived: Some(true),
            ..Default::default()
        };
        let page = repo.list_page(&archived, 25, 0).unwrap();
        assert_eq!((page.total, ids(page)), (1, only_old.clone()));
        assert_eq!(
            ids(repo.search_page("budget", &archived, 25, 0).unwrap()),
            only_old
        );
        assert_eq!(
            ids(repo.search_page("10/6/26", &archived, 25, 0).unwrap()),
            only_old
        );
        assert_eq!(
            ids(repo.search_page("10/7/26", &archived, 25, 0).unwrap()),
            Vec::<String>::new()
        );

        let counted = &labels.list_with_counts().unwrap()[0];
        assert_eq!(
            (counted.meeting_count, counted.archived_count),
            (2, 1),
            "label counts include archived meetings, and count them apart"
        );
        let archived_with_label = MeetingFilter {
            archived: Some(true),
            label_id: Some(l.id.clone()),
            ..Default::default()
        };
        assert_eq!(
            ids(repo.list_page(&archived_with_label, 25, 0).unwrap()),
            only_old
        );
        assert_eq!(
            ids(repo
                .search_page("budget", &archived_with_label, 25, 0)
                .unwrap()),
            only_old
        );
        assert!(repo.get(&old.id).unwrap().unwrap().archived_at.is_some());

        let either = MeetingFilter {
            archived: None,
            ..Default::default()
        };
        assert_eq!(repo.list_page(&either, 25, 0).unwrap().total, 2);
        assert_eq!(repo.search_page("budget", &either, 25, 0).unwrap().total, 2);

        assert_eq!(archive(&repo, &old.id, false).archived_at, None);
        assert_eq!(repo.list_page(&none, 25, 0).unwrap().total, 2);
        assert_eq!(repo.list_page(&archived, 25, 0).unwrap().total, 0);
    }

    #[test]
    fn retrieve_skips_archived_meetings() {
        let repo = fresh_repo();
        let mk = |title: &str, ms| {
            repo.create(NewMeeting {
                title: title.into(),
                started_at_unix_ms: Some(ms),
                ..Default::default()
            })
            .unwrap()
        };
        let kept = mk("Pricing kept", 1_000);
        let gone = mk("Pricing gone", 2_000);
        archive(&repo, &gone.id, true);
        let ids =
            |hits: Vec<RetrievalHit>| hits.into_iter().map(|h| h.meeting.id).collect::<Vec<_>>();
        assert_eq!(
            ids(repo
                .retrieve(&["pricing".into()], None, 8, Some(false))
                .unwrap()),
            [kept.id.as_str()]
        );
        assert_eq!(
            ids(repo.retrieve(&[], None, 8, Some(false)).unwrap()),
            [kept.id.as_str()]
        );
        assert_eq!(
            ids(repo.retrieve(&["pricing".into()], None, 8, None).unwrap()).len(),
            2
        );
        assert_eq!(ids(repo.retrieve(&[], None, 8, None).unwrap()).len(), 2);
    }

    #[test]
    fn archive_matching_a_date_previews_then_archives_older_meetings_but_the_recording() {
        let repo = fresh_repo();
        let ms = seed(&repo, 5);
        let earlier = archive(&repo, &ms[0].id, true).archived_at;
        let recording = ms[1].id.as_str();
        let before = ms[4].started_at;
        let fingerprint = repo.cloud_fingerprint().unwrap();

        assert_eq!(
            repo.archive_matching(Some(before), None, Some(recording), true)
                .unwrap(),
            2
        );
        assert_eq!(
            repo.cloud_fingerprint().unwrap(),
            fingerprint,
            "a preview changes nothing"
        );
        assert_eq!(list(&repo).len(), 4);

        std::thread::sleep(std::time::Duration::from_millis(5));
        assert_eq!(
            repo.archive_matching(Some(before), None, Some(recording), false)
                .unwrap(),
            2
        );
        for m in &ms[2..4] {
            let got = repo.get(&m.id).unwrap().unwrap();
            assert!(got.archived_at.is_some());
            assert!(
                got.updated_at > m.updated_at,
                "updated_at moves for the Cloud panel"
            );
        }
        assert_eq!(repo.get(&ms[0].id).unwrap().unwrap().archived_at, earlier);
        assert_eq!(
            list(&repo).into_iter().map(|m| m.id).collect::<Vec<_>>(),
            [ms[4].id.as_str(), recording],
            "the bound is exclusive and the recording stays"
        );
        assert_ne!(repo.cloud_fingerprint().unwrap(), fingerprint);
        assert_eq!(
            repo.archive_matching(Some(i64::MAX), None, None, true)
                .unwrap(),
            2
        );
    }

    #[test]
    fn archive_matching_a_label_archives_only_its_meetings_at_any_date() {
        let repo = fresh_repo();
        let ms = seed(&repo, 5);
        let labels = crate::LabelRepo::new(repo.db.clone());
        let (folder, _) = labels.find_or_create("Old folder", None).unwrap();
        let (other, _) = labels.find_or_create("Keep", None).unwrap();
        for m in [&ms[0], &ms[3], &ms[4]] {
            labels
                .set_for_meeting(&m.id, std::slice::from_ref(&folder.id))
                .unwrap();
        }
        labels
            .set_for_meeting(&ms[1].id, std::slice::from_ref(&other.id))
            .unwrap();
        archive(&repo, &ms[0].id, true);
        let recording = Some(ms[4].id.as_str());

        assert_eq!(
            repo.archive_matching(None, Some(&folder.id), recording, true)
                .unwrap(),
            1,
            "an archived meeting and the recording are not counted"
        );
        assert_eq!(
            repo.archive_matching(Some(ms[3].started_at), Some(&folder.id), recording, true)
                .unwrap(),
            0,
            "a bound narrows the label"
        );
        assert_eq!(
            repo.archive_matching(None, Some(&folder.id), recording, false)
                .unwrap(),
            1
        );
        assert_eq!(
            list(&repo).into_iter().map(|m| m.id).collect::<Vec<_>>(),
            [ms[4].id.as_str(), ms[2].id.as_str(), ms[1].id.as_str()]
        );
        assert_eq!(
            repo.archive_matching(None, Some("nope"), None, true)
                .unwrap(),
            0
        );
    }
}
