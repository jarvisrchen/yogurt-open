//! `MarkdownExporter` contract: filename `<YYYY-MM-DD-HHmm>-<slug>-<id6>.md` (id6 is the random tail of the id, so same-minute same-slug meetings stay apart), YAML front-matter plus body, atomic write, in-place overwrite, and an `untitled` fallback for blank titles.

use std::fs;
use yogurt_server::__test_only_markdown_exporter as me;

#[test]
fn it_writes_atomic_yaml_markdown_with_dated_slug_filename() {
    let tmp = tempfile::tempdir().unwrap();
    let exporter = me::MarkdownExporter::new(tmp.path().to_path_buf()).unwrap();

    let m = me::Meeting {
        id: "01J2ABCD",
        title: "Q3 Pricing Sync",
        started_at_unix_ms: 1_782_655_800_000,
        ended_at_unix_ms: Some(1_782_658_800_000),
        body_md: "- pricing\n- timeline\n",
        merged: false,
    };
    let path = exporter.write(&m).unwrap();

    assert!(path.exists(), "final file written");
    let fname = path.file_name().unwrap().to_str().unwrap();
    // id6 is the last 6 alnum chars of the meeting id ("2ABCD" plus "J" for "01J2ABCD").
    assert!(
        fname.contains("-q3-pricing-sync-") && fname.ends_with("-J2ABCD.md"),
        "filename ends with slug + id6, got {fname}"
    );
    assert!(
        fname.len() > "-q3-pricing-sync-J2ABCD.md".len(),
        "filename has dated prefix, got {fname}"
    );

    let body = fs::read_to_string(&path).unwrap();
    assert!(body.starts_with("---\n"), "yaml front-matter present");
    assert!(body.contains("id: 01J2ABCD"));
    assert!(body.contains("title: \"Q3 Pricing Sync\""));
    assert_eq!(frontmatter_ms(&body, "started_at"), 1_782_655_800_000);
    assert_eq!(frontmatter_ms(&body, "ended_at"), 1_782_658_800_000);
    assert!(body.contains("- pricing"));
    assert!(body.contains("- timeline"));

    let entries: Vec<_> = fs::read_dir(tmp.path()).unwrap().collect();
    assert_eq!(entries.len(), 1, "no .tmp left behind, got {entries:?}");
}

#[test]
fn it_overwrites_on_repeat_write_atomically() {
    let tmp = tempfile::tempdir().unwrap();
    let exporter = me::MarkdownExporter::new(tmp.path().to_path_buf()).unwrap();
    let mut m = me::Meeting {
        id: "01J2ABCD",
        title: "Sync",
        started_at_unix_ms: 1_782_655_800_000,
        ended_at_unix_ms: None,
        body_md: "v1\n",
        merged: false,
    };
    let p1 = exporter.write(&m).unwrap();
    m.body_md = "v2\n";
    let p2 = exporter.write(&m).unwrap();
    assert_eq!(p1, p2, "same path for same meeting (id+title+ts)");
    let body = fs::read_to_string(&p1).unwrap();
    assert!(
        body.contains("v2") && !body.contains("v1"),
        "second write overwrote, got:\n{body}"
    );
    assert!(body.contains("ended_at: null"), "null ended_at rendered");

    let entries: Vec<_> = fs::read_dir(tmp.path()).unwrap().collect();
    assert_eq!(entries.len(), 1);
}

#[test]
fn it_falls_back_to_untitled_for_empty_title() {
    let tmp = tempfile::tempdir().unwrap();
    let exporter = me::MarkdownExporter::new(tmp.path().to_path_buf()).unwrap();
    let m = me::Meeting {
        id: "X",
        title: "  ",
        started_at_unix_ms: 1_782_655_800_000,
        ended_at_unix_ms: None,
        body_md: "",
        merged: false,
    };
    let path = exporter.write(&m).unwrap();
    // An id shorter than 6 chars is used as-is, so the filename ends with -untitled-X.md.
    assert!(
        path.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .ends_with("-untitled-X.md"),
        "blank title + short id falls back to -untitled-X.md, got {path:?}"
    );
}

const V7_A: &str = "01937a3e-5c1b-7000-8000-aaaaaaaaaaaa";
const V7_B: &str = "01937a3e-5c1b-7000-8000-bbbbbbbbbbbb";

fn meeting<'a>(id: &'a str, body: &'a str) -> me::Meeting<'a> {
    me::Meeting {
        id,
        title: "Meeting Jun 2",
        started_at_unix_ms: 1_782_655_800_000,
        ended_at_unix_ms: None,
        body_md: body,
        merged: true,
    }
}

fn md_count(dir: &std::path::Path) -> usize {
    fs::read_dir(dir).unwrap().count()
}

#[test]
fn it_keeps_same_minute_same_title_v7_meetings_apart() {
    let tmp = tempfile::tempdir().unwrap();
    let exporter = me::MarkdownExporter::new(tmp.path().to_path_buf()).unwrap();
    let a = exporter.write(&meeting(V7_A, "a\n")).unwrap();
    let b = exporter.write(&meeting(V7_B, "b\n")).unwrap();
    assert_ne!(a, b);
    assert!(fs::read_to_string(&a).unwrap().ends_with("a\n"));
    assert!(fs::read_to_string(&b).unwrap().ends_with("b\n"));
}

#[test]
fn it_removes_only_its_own_file() {
    let tmp = tempfile::tempdir().unwrap();
    let exporter = me::MarkdownExporter::new(tmp.path().to_path_buf()).unwrap();
    let a = exporter.write(&meeting(V7_A, "a\n")).unwrap();
    let b = exporter.write(&meeting(V7_B, "b\n")).unwrap();
    exporter.remove(&meeting(V7_A, "a\n")).unwrap();
    assert!(!a.exists());
    assert!(b.exists());
}

fn write_legacy(dir: &std::path::Path, id: &str, name: &str) -> std::path::PathBuf {
    let p = dir.join(name);
    fs::write(&p, format!("---\nid: {id}\ntitle: \"x\"\n---\n\nold\n")).unwrap();
    p
}

const LEGACY_NAME: &str = "2026-06-28-1410-meeting-jun-2-01937a.md";

#[test]
fn it_replaces_a_legacy_named_file_on_rewrite() {
    let tmp = tempfile::tempdir().unwrap();
    let exporter = me::MarkdownExporter::new(tmp.path().to_path_buf()).unwrap();
    let legacy = write_legacy(tmp.path(), V7_A, LEGACY_NAME);
    let new = exporter.write(&meeting(V7_A, "a\n")).unwrap();
    assert!(new.exists());
    assert!(!legacy.exists(), "legacy file replaced");
    assert_eq!(md_count(tmp.path()), 1);
}

#[test]
fn it_leaves_a_twins_legacy_file_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let exporter = me::MarkdownExporter::new(tmp.path().to_path_buf()).unwrap();
    let twin = write_legacy(tmp.path(), V7_B, LEGACY_NAME);
    exporter.write(&meeting(V7_A, "a\n")).unwrap();
    assert!(twin.exists(), "write kept the twin's legacy file");
    exporter.remove(&meeting(V7_A, "a\n")).unwrap();
    assert!(twin.exists(), "remove kept the twin's legacy file");
}

/// Times are written as local RFC 3339, so the test reads them back to an instant rather than fixing a zone.
fn frontmatter_ms(file: &str, key: &str) -> i64 {
    let value = file
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{key}: ")))
        .unwrap_or_else(|| panic!("{key} in front matter:\n{file}"));
    chrono::DateTime::parse_from_rfc3339(value)
        .unwrap_or_else(|e| panic!("{key} {value:?} is RFC 3339: {e}"))
        .timestamp_millis()
}

const ENHANCED: &str = "## <span data-ai-grey=\"\" data-ts=\"0\">Decisions</span>\n\n\
- <span data-ai-grey=\"\" data-ts=\"90\">Roll out to 25% <span data-transcript-link=\"\" data-ts=\"90\">↳ 01:30</span></span>\n\
\x20 - <span data-ai-grey=\"\" data-ts=\"21\">Error rate under 1% <span data-transcript-link=\"\" data-ts=\"21\">↳ 00:21</span></span>\n\
\x20   - deep detail I typed\n\
- Ship the **beta** to [the list](https://example.com/list)\n\n\
| Owner | Task |\n\n|---|---|\n\n| Sam | Landing |\n\n\
```sh\nif [ a &lt; b ]; then echo &amp;; fi\n```\n";

#[test]
fn it_writes_enhanced_notes_as_plain_markdown() {
    let tmp = tempfile::tempdir().unwrap();
    let exporter = me::MarkdownExporter::new(tmp.path().to_path_buf()).unwrap();
    let path = exporter.write(&meeting(V7_A, ENHANCED)).unwrap();
    let file = fs::read_to_string(path).unwrap();
    assert!(
        !file.contains("<span") && !file.contains("data-") && !file.contains('↳'),
        "{file}"
    );
    let body = file.split_once("---\n\n").unwrap().1;
    assert_eq!(
        body,
        "## Decisions\n\n\
         - Roll out to 25%\n\
         \x20 - Error rate under 1%\n\
         \x20   - deep detail I typed\n\
         - Ship the **beta** to [the list](https://example.com/list)\n\n\
         | Owner | Task |\n|---|---|\n| Sam | Landing |\n\n\
         ```sh\nif [ a < b ]; then echo &; fi\n```\n"
    );
}

fn legacy_file(m: &me::Meeting<'_>, body: &str) -> String {
    format!(
        "---\nid: {}\ntitle: \"{}\"\nstarted_at: {}\nended_at: null\n---\n\n{body}",
        m.id, m.title, m.started_at_unix_ms
    )
}

#[test]
fn it_writes_notes_as_typed_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let exporter = me::MarkdownExporter::new(tmp.path().to_path_buf()).unwrap();
    let typed = "- R&amp;D `&lt;p&gt;`\n\n```html\n&lt;span&gt;x&lt;/span&gt;\n```\n";
    let m = me::Meeting {
        merged: false,
        ..meeting(V7_A, typed)
    };
    let file = fs::read_to_string(exporter.write(&m).unwrap()).unwrap();
    assert!(file.ends_with(&format!("---\n\n{typed}")), "{file}");
}

#[test]
fn upgrade_takes_any_times_an_older_enhance_wrote() {
    let tmp = tempfile::tempdir().unwrap();
    let exporter = me::MarkdownExporter::new(tmp.path().to_path_buf()).unwrap();
    let m = me::Meeting {
        ended_at_unix_ms: Some(1_782_658_800_000),
        ..meeting(V7_A, ENHANCED)
    };
    let path = exporter.path_for(&m).unwrap();
    let old =
        legacy_file(&m, ENHANCED).replace("started_at: 1782655800000", "started_at: 1782655799123");
    fs::write(&path, old).unwrap();
    assert!(exporter.upgrade(&m).unwrap());
    let file = fs::read_to_string(&path).unwrap();
    assert_eq!(frontmatter_ms(&file, "started_at"), m.started_at_unix_ms);
    assert_eq!(frontmatter_ms(&file, "ended_at"), 1_782_658_800_000);
}

#[test]
fn upgrade_moves_a_legacy_named_file_and_leaves_a_twins() {
    let tmp = tempfile::tempdir().unwrap();
    let exporter = me::MarkdownExporter::new(tmp.path().to_path_buf()).unwrap();
    let m = meeting(V7_A, ENHANCED);
    let legacy = tmp.path().join(LEGACY_NAME);
    fs::write(&legacy, legacy_file(&m, ENHANCED)).unwrap();
    assert!(exporter.upgrade(&m).unwrap());
    assert!(
        !legacy.exists(),
        "the legacy-named file moved to the current name"
    );
    let file = fs::read_to_string(exporter.path_for(&m).unwrap()).unwrap();
    assert!(
        file.contains("## Decisions\n") && !file.contains("<span"),
        "{file}"
    );

    let twin = meeting(V7_B, ENHANCED);
    fs::write(&legacy, legacy_file(&m, ENHANCED)).unwrap();
    assert!(!exporter.upgrade(&twin).unwrap(), "no file of its own");
    assert!(
        legacy.exists(),
        "the other meeting's legacy-named file stays"
    );
}

#[test]
fn upgrade_leaves_both_files_when_the_legacy_named_one_was_edited() {
    let tmp = tempfile::tempdir().unwrap();
    let exporter = me::MarkdownExporter::new(tmp.path().to_path_buf()).unwrap();
    let m = meeting(V7_A, ENHANCED);
    let current = exporter.path_for(&m).unwrap();
    let legacy = tmp.path().join(LEGACY_NAME);
    let untouched = legacy_file(&m, ENHANCED);
    let edited = legacy_file(&m, &format!("{ENHANCED}- mine\n"));
    fs::write(&current, &untouched).unwrap();
    fs::write(&legacy, &edited).unwrap();
    assert!(!exporter.upgrade(&m).unwrap());
    assert_eq!(fs::read_to_string(&current).unwrap(), untouched);
    assert_eq!(fs::read_to_string(&legacy).unwrap(), edited);
}

#[test]
fn upgrade_rewrites_a_file_an_older_version_wrote() {
    let tmp = tempfile::tempdir().unwrap();
    let exporter = me::MarkdownExporter::new(tmp.path().to_path_buf()).unwrap();
    let m = meeting(V7_A, ENHANCED);
    let path = exporter.path_for(&m).unwrap();
    let as_typed = ENHANCED.replace("a &lt; b ]; then echo &amp;", "a < b ]; then echo &");
    for old in [as_typed.as_str(), ENHANCED] {
        fs::write(&path, legacy_file(&m, old)).unwrap();
        assert!(exporter.upgrade(&m).unwrap());
        let file = fs::read_to_string(&path).unwrap();
        assert!(
            file.contains("## Decisions\n") && !file.contains("<span"),
            "{file}"
        );
        assert_eq!(frontmatter_ms(&file, "started_at"), m.started_at_unix_ms);
    }
    assert!(
        !exporter.upgrade(&m).unwrap(),
        "an upgraded file is left as it is"
    );
    assert_eq!(md_count(tmp.path()), 1);
}

#[test]
fn upgrade_leaves_a_file_edited_by_hand() {
    let tmp = tempfile::tempdir().unwrap();
    let exporter = me::MarkdownExporter::new(tmp.path().to_path_buf()).unwrap();
    let m = meeting(V7_A, ENHANCED);
    let path = exporter.path_for(&m).unwrap();
    let edited = legacy_file(&m, &format!("{ENHANCED}\nmy own line\n"));
    fs::write(&path, &edited).unwrap();
    assert!(!exporter.upgrade(&m).unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), edited);

    let renamed = me::Meeting {
        title: "Renamed by hand",
        ..meeting(V7_A, ENHANCED)
    };
    let edited_header = legacy_file(&renamed, ENHANCED);
    fs::write(&path, &edited_header).unwrap();
    assert!(!exporter.upgrade(&m).unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), edited_header);

    fs::remove_file(&path).unwrap();
    assert!(
        !exporter.upgrade(&m).unwrap(),
        "a missing file is not created"
    );
    assert_eq!(md_count(tmp.path()), 0);
}
