use crate::common::{indexed, search_hits, stored};
use crate::common::{parse_one, transcript};
use sessidx::adapters::CLAUDE;
use sessidx::model::Item;
use sessidx::normalize::output_prefix;
use sessidx::query::{self, Filters};
use sessidx::redaction::Redacted;
use std::time::Duration;

/// The stored text of the result that a record holds.
fn prefix_of(items: &[Item]) -> (Option<Redacted>, bool) {
    let [Item::Result { output, .. }] = items else {
        panic!("{items:?}");
    };
    output_prefix(output)
}

// Rules: tool_output_prefix
#[test]
fn tool_output_prefix_is_bounded_and_raw_tail_remains_reachable() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/output-prefix.json")).unwrap();
    let prefix = format!("outputneedle {}", "x".repeat(2047 - "outputneedle ".len()));
    let text = format!("{prefix}太tailoutside");
    for f in fixture.as_array().unwrap().iter().take(3) {
        let h = sessidx::adapters::named(f["agent"].as_str().unwrap()).unwrap();
        let mut record = f["record"].clone();
        let field = match h.name {
            "claude" => "/message/content/0/content",
            "codex" => "/payload/output/0/text",
            _ => "/message/content/0/text",
        };
        *record.pointer_mut(field).unwrap() = serde_json::json!(text);
        let (_dir, mut store, _) = indexed(h, &(record.to_string() + "\n"));
        let hits = search_hits(&mut store.db, "outputneedle", &Filters::default(), 20).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].what.role, "tool");
        assert!(hits[0].truncated);
        assert_eq!(stored(&store.db, &hits[0]), prefix);
        assert!(
            search_hits(&mut store.db, "tailoutside", &Filters::default(), 20)
                .unwrap()
                .is_empty()
        );
        let (raw, c) = query::scan(
            &mut store.db,
            "tailoutside",
            &Filters {
                agent: vec![h],
                ..Filters::default()
            },
            20,
            None,
            crate::common::ROOM,
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(raw.len(), 1);
        assert!(!c.incomplete && !raw[0].truncated);
        assert!(raw[0].text.contains("tailoutside"));
        let (shown, c) =
            crate::common::records(&store.db, &format!("{}:1", hits[0].path), 0).unwrap();
        assert_eq!(shown.len(), 1);
        assert!(!c.incomplete);
        assert!(shown[0].text.contains("tailoutside"));
        // Its reading form is whole too. Rule: docs/formats.md `record_reading`.
        let read = crate::common::show(&store.db, &hits[0].reference).unwrap();
        assert!(!read.coverage.incomplete);
        assert_eq!(crate::common::texts(&read), [text.as_str()]);
    }
    let mut s = transcript(&CLAUDE);
    let mut record = fixture[0]["record"].clone();
    record["message"]["content"][0]["content"] = serde_json::json!("key=a ".repeat(341));
    let (text, truncated) = prefix_of(&s.parse(&record).1);
    assert!(text.unwrap().len() <= 2048);
    assert!(truncated);
    record["message"]["content"][0]["content"] = serde_json::json!([
        {"type":"text","text":"first"},
        {"type":"text","text":""},
        {"type":"text","text":"second"}
    ]);
    let (text, truncated) = prefix_of(&s.parse(&record).1);
    assert_eq!(text.as_deref(), Some("first\nsecond"));
    assert!(!truncated);
}

// Rules: attachment_output, diagnostic_source
#[test]
fn diagnostic_attachments_are_tool_outputs_without_creating_results() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/output-prefix.json")).unwrap();
    let data = format!("{}\n{}\n", fixture[3]["record"], fixture[4]["record"]);
    let (_dir, mut store, _) = indexed(&CLAUDE, &data);
    let hits = search_hits(&mut store.db, "diagnosticneedle", &Filters::default(), 20).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(
        search_hits(&mut store.db, "cSpell", &Filters::default(), 20)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(hits[0].what.role, "tool");
    assert!(!hits[0].truncated);
    assert_eq!(
        store
            .db
            .query_row(
                "SELECT count(*) FROM events WHERE kind='tool_result'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .db
            .query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}

// Rules: prefix_run_boundary
#[test]
fn a_value_cut_by_the_prefix_limit_leaves_no_fragment() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/output-prefix.json")).unwrap();
    for (head, canary, into) in [
        (
            "{\"password\":\"",
            "0123456789abcdef1032547698badcfe89abcdef",
            6,
        ),
        (
            "{\"password\":\"",
            "0123456789abcdef1032547698badcfe89abcdef",
            16,
        ),
        (
            "{\"password\":\"",
            "0123456789abcdef1032547698badcfe89abcdef",
            26,
        ),
        ("", "q7Zx9Lm2Pw4Rt8VbN3cK6yH1sD5fG0jA", 8),
    ] {
        let pad = "x".repeat(2048 - 1 - head.len() - into);
        let mut record = fixture[0]["record"].clone();
        record["message"]["content"][0]["content"] =
            serde_json::json!(format!("{pad} {head}{canary}\"}}"));
        let (text, truncated) = prefix_of(&parse_one(&CLAUDE, &record));
        let text = text.unwrap();
        assert!(truncated);
        assert!(text.starts_with(&pad), "{into}");
        if !head.is_empty() {
            assert!(text.contains(" {\"password\":\"["), "{into}");
        }
        assert!(
            !canary
                .as_bytes()
                .windows(6)
                .any(|w| text.as_bytes().windows(6).any(|t| t == w)),
            "a fragment of the value cut at {into} survived"
        );
    }
}

// Rules: withheld_prefix
#[test]
fn a_fully_withheld_prefix_is_still_truncated() {
    let (_dir, store, _) = indexed(&CLAUDE, &crate::common::withheld_output());
    let (text,cut,docs,path): (String,bool,i64,String) = store.db.query_row(
        "SELECT text,text_truncated,(SELECT count(*) FROM fts),path FROM events WHERE kind='tool_result'",[],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))
    ).unwrap();
    assert_eq!((text, cut, docs), (String::new(), true, 0));
    let (rows, coverage) = crate::common::records(&store.db, &format!("{path}:1"), 0).unwrap();
    assert!(!coverage.incomplete);
    assert!(rows[0].text.contains("failure at end"));
}
