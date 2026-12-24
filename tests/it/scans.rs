//! How `grep` reads many records: from packs, compressed and plain logs, and
//! across pages that end anywhere.
//! Rules: docs/formats.md `packed_frames`, `grep_progress`, `grep_traversal`.

use crate::common::{ROOM, records};
use rusqlite::functions::FunctionFlags;
use serde_json::json;
use sessidx::{
    adapters::{CLAUDE, CODEX},
    archive,
    discovery::{Root, RootKind},
    output::{Format, Room},
    query::{self, Continuation, Coverage, Filters, Hit},
    store::{ArchiveDir, Store},
};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicI64, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

const LONG: Duration = Duration::from_secs(60);

/// A record whose text ends in words to find it by.
fn record(session: &str, line: usize) -> String {
    let words = ["every", "third"];
    let words = words[..if line.is_multiple_of(3) { 2 } else { 1 }].join(" ");
    let text = format!("{} {session}-{line} {words}", "filler ".repeat(line % 40));
    let time = "2026-01-01T00:00:00Z";
    if session.starts_with("rollout") {
        let content = json!([{"type":"input_text","text":text}]);
        let payload = json!({"type":"message","role":"user","content":content});
        json!({"type":"response_item","timestamp":time,"payload":payload}).to_string() + "\n"
    } else {
        let message = json!({"role":"user","content":text});
        json!({"type":"user","uuid":format!("{session}-{line}"),"sessionId":session,"timestamp":time,"message":message})
            .to_string()
            + "\n"
    }
}

fn log(session: &str, records: usize) -> String {
    (1..=records).map(|line| record(session, line)).collect()
}

/// Logs last written in two months, by turns in the order of their paths, so
/// that the index goes back and forth between the two halves of a pack.
struct Logs {
    dir: tempfile::TempDir,
    roots: Vec<Root>,
}

impl Logs {
    fn new(claude: &[usize], codex: &[(&str, usize)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let roots = [(&CLAUDE, "claude"), (&CODEX, "codex")].map(|(agent, name)| {
            let path = dir.path().join(name);
            fs::create_dir(&path).unwrap();
            Root {
                source: RootKind::Agent(agent),
                path,
            }
        });
        for (session, records) in codex {
            let data = zstd::encode_all(log(session, *records).as_bytes(), 3).unwrap();
            fs::write(roots[1].path.join(format!("{session}.jsonl.zst")), data).unwrap();
        }
        let logs = Self {
            dir,
            roots: roots.into(),
        };
        logs.add(0, claude);
        logs
    }

    /// Writes logs of Claude Code, the first of them with the number `first`.
    fn add(&self, first: usize, claude: &[usize]) {
        let day = |days: u64| SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
        let project = self.roots[0].path.join("-work");
        fs::create_dir(&project).unwrap();
        for (n, records) in (first..).zip(claude) {
            let session = &format!("00000000-0000-4000-8000-{n:012}");
            let path = project.join(format!("{session}.jsonl"));
            fs::write(&path, log(session, *records)).unwrap();
            let time = day(if n % 2 == 0 { 100 } else { 200 });
            File::open(&path).unwrap().set_modified(time).unwrap();
        }
    }

    fn index(&self) -> Store {
        let mut store = Store::open(&self.dir.path().join("index.db")).unwrap();
        self.refresh(&mut store);
        store
    }

    fn refresh(&self, store: &mut Store) {
        let report = store.refresh(&self.roots, false, None).unwrap();
        assert!(!report.stale, "{report:?}");
    }

    /// Packs the logs of Claude Code in frames of `size` and deletes them.
    /// Returns how many frames hold them.
    fn pack(&self, store: &mut Store, size: usize) -> usize {
        let claude = &self.roots[..1];
        let archive = self.dir.path().join("archive");
        let (pack, _) = archive::pack(&archive, claude, true).unwrap();
        let frames = recut(&pack.unwrap().pack, size);
        store.archive = Some(ArchiveDir {
            path: archive,
            given: true,
        });
        fs::remove_dir_all(&claude[0].path).unwrap();
        fs::create_dir(&claude[0].path).unwrap();
        self.refresh(store);
        frames
    }
}

impl Logs {
    fn only_pack(&self) -> PathBuf {
        let mut packs = fs::read_dir(self.dir.path().join("archive")).unwrap();
        packs.next().unwrap().unwrap().path()
    }

    /// Puts what `change` makes of the second of a pack's `frames` in its place.
    fn damage(
        &self,
        store: &mut Store,
        frames: usize,
        change: impl Fn(&[u8]) -> Vec<u8>,
    ) -> PathBuf {
        let pack = self.only_pack();
        let mut bytes = fs::read(&pack).unwrap();
        let table = bytes.len() - 9 - 8 * (frames + 1);
        let size = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let (first, second) = (size(table), size(table + 8));
        let changed = change(&bytes[first..first + second]);
        bytes[table + 8..table + 12].copy_from_slice(&(changed.len() as u32).to_le_bytes());
        bytes.splice(first..first + second, changed);
        fs::write(&pack, &bytes).unwrap();
        self.refresh(store);
        pack
    }
}

fn zeros(frame: &[u8]) -> Vec<u8> {
    vec![0; frame.len()]
}

/// A frame that decodes to another first byte, and still has its checksum.
fn altered(frame: &[u8]) -> Vec<u8> {
    let mut data = zstd::decode_all(frame).unwrap();
    data[0] ^= 1;
    let mut changed = compress(&data);
    let checksum = changed.len() - 4;
    changed[checksum..].copy_from_slice(&frame[frame.len() - 4..]);
    changed
}

/// A frame as a pack has it, with a checksum at its end.
fn compress(data: &[u8]) -> Vec<u8> {
    let mut compressor = zstd::bulk::Compressor::new(1).unwrap();
    compressor.include_checksum(true).unwrap();
    compressor.compress(data).unwrap()
}

/// Writes a pack again with frames of `size`, but for the last, which holds the
/// manifest. Returns how many others there are.
fn recut(pack: &Path, size: usize) -> usize {
    let bytes = fs::read(pack).unwrap();
    let last = bytes.len() - 9 - 4;
    let manifest = u32::from_le_bytes(bytes[last..last + 4].try_into().unwrap());
    let tar = zstd::decode_all(bytes.as_slice()).unwrap();
    let (members, manifest) = tar.split_at(tar.len() - manifest as usize);
    let (mut out, mut table) = (Vec::new(), Vec::new());
    for data in members.chunks(size).chain([manifest]) {
        let frame = compress(data);
        table.extend((frame.len() as u32).to_le_bytes());
        table.extend((data.len() as u32).to_le_bytes());
        out.extend(frame);
    }
    let frames = table.len() / 8;
    table.extend((frames as u32).to_le_bytes());
    table.push(0);
    table.extend(0x8F92_EAB1_u32.to_le_bytes());
    out.extend(0x184D_2A5E_u32.to_le_bytes());
    out.extend((table.len() as u32).to_le_bytes());
    out.extend(table);
    fs::write(pack, out).unwrap();
    frames - 1
}

fn scan(
    store: &mut Store,
    pattern: &str,
    limit: usize,
    from: Option<&Continuation>,
    budget: Duration,
) -> (Vec<String>, Coverage) {
    let filters = Filters::default();
    let (hits, coverage) =
        query::scan(&mut store.db, pattern, &filters, limit, from, ROOM, budget).unwrap();
    (
        hits.into_iter().map(|hit| hit.reference).collect(),
        coverage,
    )
}

/// Every hit and the number of records read, on pages that are not ended by
/// time.
fn whole(store: &mut Store, pattern: &str) -> (Vec<String>, usize) {
    pages(store, pattern, 1000, |_| LONG)
}

fn pages(
    store: &mut Store,
    pattern: &str,
    limit: usize,
    budget: impl Fn(usize) -> Duration,
) -> (Vec<String>, usize) {
    let (mut hits, mut records, mut from) = (Vec::new(), 0, None);
    for page in 0..5_000 {
        let budget = budget(page);
        let (found, coverage) = scan(store, pattern, limit, from.as_ref(), budget);
        assert_eq!(coverage.unavailable_ranges, 0);
        // Else a scan that is stuck or starts over takes thousands of pages to fail.
        assert!(budget < LONG || !coverage.out_of_time, "{coverage:?}");
        assert!(found.iter().all(|hit| !hits.contains(hit)), "{found:?}");
        hits.extend(found);
        records += coverage.records;
        from = coverage.continuation;
        if from.is_none() {
            return (hits, records);
        }
    }
    panic!("grep does not advance");
}

/// How many records each session has.
const SESSIONS: [usize; 8] = [30, 90, 1, 400, 20, 20, 60, 10];

/// Rule: docs/formats.md `packed_frames`.
#[test]
fn a_frame_is_decoded_once_for_sessions_that_go_back_and_forth_between_frames() {
    // The longest log goes through several of them. In the second pack others
    // need the last frame of the fourth log before its first, with more frames
    // in between than are held, and those of the fifth follow, so that one
    // decoded twice is counted before the end.
    for (sessions, size) in [(&SESSIONS[..], 20_000), (&[80, 1, 80, 80, 300], 16_000)] {
        let logs = Logs::new(sessions, &[]);
        let mut store = logs.index();
        let live = whole(&mut store, "third");
        let count = sessions.iter().sum::<usize>();
        assert_eq!(live.1, count);
        let shown = |store: &Store| -> Vec<String> {
            let long = "00000000-0000-4000-8000-000000000003";
            let (records, coverage) = records(&store.db, long, 0).unwrap();
            assert_eq!(coverage.unavailable_ranges, 0);
            records.into_iter().map(|record| record.text).collect()
        };
        let text = shown(&store);
        let frames = logs.pack(&mut store, size);
        assert!(frames > 8, "{frames}");
        assert_eq!(whole(&mut store, "third"), live);
        assert_eq!(shown(&store), text);
        let (_, coverage) = scan(&mut store, "nothing", 20, None, LONG);
        assert_eq!((coverage.records, coverage.incomplete), (count, false));
        assert_eq!(coverage.decoded_frames, frames);
    }
}

/// Rule: docs/formats.md `grep_waiting`.
#[test]
fn a_page_ends_where_its_bytes_do_and_reads_no_frame_behind_a_full_one() {
    let logs = Logs::new(&[30, 60, 1, 40], &[("rollout-a", 40)]);
    let mut store = logs.index();
    let filters = Filters::default();
    for packed in [false, true] {
        if packed {
            logs.pack(&mut store, 20_000);
        }
        let mut page = |limit, from: Option<&Continuation>, room| {
            query::scan(&mut store.db, "every", &filters, limit, from, room, LONG).unwrap()
        };
        let (mut hits, mut from) = (Vec::new(), None);
        loop {
            let (found, coverage) = page(1000, from.as_ref(), ROOM);
            hits.extend(found);
            assert!(!coverage.out_of_time && hits.len() <= 171, "{coverage:?}");
            from = coverage.continuation;
            if from.is_none() {
                break;
            }
        }
        assert_eq!(hits.len(), 171);
        for format in [Format::Text, Format::Json] {
            for (limit, bytes) in [
                (1, 6_000),
                (7, 6_000),
                (1000, 300),
                (1000, 6_000),
                (1000, 24_000),
            ] {
                let room = Room { format, bytes };
                // The pages that a scan of one record after another makes.
                let mut left = &hits[..];
                let mut from = None;
                while !left.is_empty() {
                    let (mut used, mut fit) = (0, 0);
                    for hit in left.iter().take(limit) {
                        used += room.len(hit);
                        if fit > 0 && used > bytes {
                            break;
                        }
                        fit += 1;
                    }
                    let (found, coverage) = page(limit, from.as_ref(), room);
                    let refs = |hits: &[Hit]| -> Vec<_> {
                        hits.iter()
                            .map(|hit| (hit.reference.clone(), hit.text.clone()))
                            .collect()
                    };
                    assert_eq!(refs(&found), refs(&left[..fit]));
                    assert!(!coverage.out_of_time && coverage.unavailable_ranges == 0);
                    assert_eq!(coverage.records, fit);
                    if packed && from.is_none() && bytes < 24_000 {
                        assert_eq!(coverage.decoded_frames, 1, "{limit}, {bytes}");
                    }
                    left = &left[fit..];
                    from = coverage.continuation;
                    assert!(from.is_some() || left.is_empty());
                }
            }
        }
    }
}

/// Rule: docs/formats.md `packed_frames`.
#[test]
fn logs_in_two_packs_are_read_each_from_its_own() {
    let logs = Logs::new(&[20, 30], &[]);
    let mut store = logs.index();
    assert!(logs.pack(&mut store, 4_000) > 2);
    logs.add(2, &[25, 15]);
    logs.refresh(&mut store);
    let all = whole(&mut store, "every");
    assert_eq!(all.1, 90);
    logs.pack(&mut store, 4_000);
    assert_eq!(whole(&mut store, "every"), all);
}

/// Rule: docs/formats.md `grep_traversal`.
#[test]
fn pages_that_end_anywhere_add_up_to_the_whole() {
    let logs = Logs::new(&SESSIONS, &[("rollout-a", 700), ("rollout-b", 90)]);
    let mut store = logs.index();
    for packed in [false, true] {
        if packed {
            logs.pack(&mut store, 9_000);
        }
        for pattern in ["third", "every"] {
            let all = whole(&mut store, pattern);
            assert_eq!(all.1, 1421);
            assert_eq!(pages(&mut store, pattern, 7, |_| LONG), all);
            let short = |page| Duration::from_micros(500_u64 << (page % 7));
            assert_eq!(pages(&mut store, pattern, 40, short), all);
        }
    }
}

/// The index takes longer to name the first record than a page has, which no
/// machine is too fast for. Rule: docs/formats.md `grep_progress`.
#[test]
fn a_page_whose_time_is_short_still_reads_a_record() {
    // SQLite looks at the time while it goes through the rows of the second.
    let logs = Logs::new(&[3, 300, 2], &[("rollout-a", 70)]);
    let mut store = logs.index();
    // No frame holds a whole record, so the first of a page needs several.
    logs.pack(&mut store, 200);
    let all = whole(&mut store, "every");
    let budget = Duration::from_millis(150);
    let slow_from = Arc::new(AtomicI64::new(i64::MAX));
    let from = slow_from.clone();
    // Once a page, at the first record of a transcript with this ID or a later
    // one.
    let slow = move |ctx: &mut rusqlite::functions::Context<'_>| {
        let transcript = ctx.get::<i64>(0)?;
        match from.load(Ordering::SeqCst) {
            -1 => return Err(rusqlite::Error::InvalidQuery),
            first if first <= transcript => {
                from.store(i64::MAX, Ordering::SeqCst);
                std::thread::sleep(budget);
            }
            _ => {}
        }
        ctx.get::<Vec<u8>>(1)
    };
    (store.db)
        .create_scalar_function("slow", 2, FunctionFlags::SQLITE_UTF8, slow)
        .unwrap();
    store
        .db
        .execute_batch("CREATE TEMP VIEW records AS SELECT transcript_id,line_no,ts_ms,byte_off,byte_len,slow(transcript_id,digest) AS digest FROM main.records")
        .unwrap();
    let (mut hits, mut from) = (Vec::new(), None);
    // The records in the pack, one after another.
    for _ in 0..7 {
        slow_from.store(1, Ordering::SeqCst);
        let (found, coverage) = scan(&mut store, "every", 20, from.as_ref(), budget);
        assert!(coverage.records > 0 && coverage.out_of_time, "{coverage:?}");
        hits.extend(found);
        from = coverage.continuation;
    }
    assert_eq!(hits, all.0[..7]);

    // A page starts at the last record of the pack, and one behind it. The
    // compressed log is named late, and only the second still needs a record.
    for (line, next) in [(1, 304), (2, 305)] {
        let place = format!("0002-{line} every");
        let (_, before) = scan(&mut store, &place, 1, None, LONG);
        slow_from.store(4, Ordering::SeqCst);
        let from = before.continuation.as_ref();
        let (found, coverage) = scan(&mut store, "every", 20, from, budget);
        assert_eq!(found, all.0[next..=next]);
        assert_eq!((coverage.records, coverage.out_of_time), (1, true));
    }

    // An index that cannot be read is an error, and no page that ran out of time.
    slow_from.store(-1, Ordering::SeqCst);
    let filters = Filters::default();
    assert!(query::scan(&mut store.db, "every", &filters, 20, None, ROOM, LONG).is_err());
}

/// Rule: docs/formats.md `grep_progress`.
#[test]
fn a_page_whose_time_is_over_before_it_comes_to_a_pack_decodes_nothing() {
    let logs = Logs::new(&[3], &[]);
    let mut store = logs.index();
    logs.pack(&mut store, 1 << 20);
    let (hits, spent) = scan(&mut store, "every", 20, None, Duration::ZERO);
    assert_eq!((hits.len(), spent.records, spent.decoded_frames), (0, 0, 0));
    assert!(spent.out_of_time);
    let from = spent.continuation.unwrap();
    let (hits, rest) = scan(&mut store, "every", 20, Some(&from), LONG);
    assert_eq!((hits.len(), rest.records, rest.incomplete), (3, 3, false));
}

/// Counts the rows that a scan takes from the index. One behind the first
/// transcript takes a millisecond, and is selected only with `others`.
fn watch(store: &Store, others: bool) -> Arc<AtomicUsize> {
    let rows = Arc::new(AtomicUsize::new(0));
    let counter = rows.clone();
    let seen = move |ctx: &mut rusqlite::functions::Context<'_>| {
        counter.fetch_add(1, Ordering::Relaxed);
        let first = ctx.get::<i64>(0)? == 1;
        if !first {
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(first || others)
    };
    (store.db)
        .create_scalar_function("seen", 2, FunctionFlags::SQLITE_UTF8, seen)
        .unwrap();
    store
        .db
        .execute_batch("CREATE TEMP VIEW records AS SELECT * FROM main.records WHERE seen(transcript_id,line_no)")
        .unwrap();
    rows
}

/// Rule: docs/formats.md `grep_index_steps`.
#[test]
fn reading_ahead_in_the_index_ends_when_the_page_is_full() {
    // The first frame has a hit, and the next is that of ten logs, of which a
    // filter leaves all records or none.
    let taken = [true, false].map(|others| {
        let logs = Logs::new(&[3], &[]);
        let mut store = logs.index();
        logs.pack(&mut store, 1 << 20);
        logs.add(1, &[200; 10]);
        logs.refresh(&mut store);
        assert_eq!(logs.pack(&mut store, 1 << 20), 1);
        let rows = watch(&store, others);
        let (hits, coverage) = scan(&mut store, "every", 1, None, LONG);
        assert_eq!((hits.len(), coverage.decoded_frames), (1, 1));
        rows.load(Ordering::Relaxed)
    });
    assert!(taken.iter().all(|rows| *rows < 1_000), "{taken:?}");
}

/// Rule: docs/formats.md `grep_index_steps`.
#[test]
fn an_early_hit_in_a_long_log_leaves_the_rest_of_it_in_the_index() {
    const RECORDS: usize = 6_000;
    // The first record that the threads read, the last of their first chunk,
    // and the first of a pack.
    let taken = [("-65 ", false), ("-320 ", false), ("-1 ", true)].map(|(line, packed)| {
        let logs = if packed {
            Logs::new(&[RECORDS], &[])
        } else {
            Logs::new(&[], &[("rollout-a", RECORDS)])
        };
        let mut store = logs.index();
        // One frame holds more records than the index is asked for at once.
        let frames = if packed {
            logs.pack(&mut store, 500_000)
        } else {
            0
        };
        let rows = watch(&store, true);
        let (hits, coverage) = scan(&mut store, line, 1, None, LONG);
        assert_eq!((hits.len(), coverage.out_of_time), (1, false));
        let taken = rows.load(Ordering::Relaxed);
        let (_, coverage) = scan(&mut store, "nothing", 1, None, LONG);
        assert_eq!((coverage.records, coverage.incomplete), (RECORDS, false));
        assert_eq!(coverage.decoded_frames, frames);
        taken
    });
    // The compressed log in chunks of 256, the pack by two frames at most.
    assert!(
        taken[0] < 400 && taken[1] < 400 && taken[2] < 4_000,
        "{taken:?}"
    );
}

/// Rule: docs/formats.md `grep_index_steps`.
#[test]
fn a_log_that_is_gone_is_passed_over_to_its_end() {
    // Before the scan, compressed or not, or while the index names records of
    // its second chunk.
    for (compressed, late) in [(true, false), (false, false), (false, true)] {
        let (logs, path) = if compressed {
            let logs = Logs::new(&[], &[("rollout-0", 700), ("rollout-1", 1)]);
            (logs, "codex/rollout-0.jsonl.zst")
        } else {
            let log = "claude/-work/00000000-0000-4000-8000-000000000000.jsonl";
            (Logs::new(&[700, 1], &[]), log)
        };
        let mut store = logs.index();
        let path = logs.dir.path().join(path);
        assert!(path.exists());
        let gone = move |ctx: &mut rusqlite::functions::Context<'_>| {
            if !late || ctx.get::<i64>(0)? == 400 {
                let _ = fs::remove_file(&path);
            }
            Ok(true)
        };
        (store.db)
            .create_scalar_function("gone", 1, FunctionFlags::SQLITE_UTF8, gone)
            .unwrap();
        store
            .db
            .execute_batch(
                "CREATE TEMP VIEW records AS SELECT * FROM main.records WHERE gone(line_no)",
            )
            .unwrap();
        // The record of the second log.
        let (hits, coverage) = scan(&mut store, "1-1 every", 20, None, LONG);
        assert_eq!(
            (hits.len(), coverage.out_of_time),
            (1, false),
            "{coverage:?}"
        );
        assert_eq!(coverage.records, 701, "{coverage:?}");
        let lost = coverage.unavailable_ranges;
        assert!(lost == 700 || late && (1..700).contains(&lost), "{lost}");
    }
}

/// Rule: docs/formats.md `packed_frames`.
#[test]
fn what_a_damaged_frame_holds_is_counted_once_and_the_rest_is_read() {
    let logs = Logs::new(&SESSIONS, &[]);
    let mut store = logs.index();
    let frames = logs.pack(&mut store, 20_000);
    let records = whole(&mut store, "every").1;
    // Its records under a changed digest, which reads as another record's.
    let wrong = "UPDATE records SET digest=zeroblob(8) WHERE transcript_id=2 AND line_no IN (1,2)";
    store.db.execute_batch(wrong).unwrap();
    let (_, coverage) = scan(&mut store, "nothing", 20, None, LONG);
    assert_eq!(
        (coverage.records, coverage.unavailable_ranges),
        (records, 2)
    );
    let reason = coverage.unavailable_reason.unwrap();
    assert!(reason.contains("run sessidx index --full"), "{reason}");

    let pack = logs.damage(&mut store, frames, zeros);
    let lost: usize = store
        .db
        .query_row(
            "SELECT count(*) FROM records r JOIN transcripts t ON t.id=r.transcript_id JOIN pack_members m ON m.path=t.path
             WHERE (m.byte_off+r.byte_off<40000 AND m.byte_off+r.byte_off+r.byte_len>20000)
             OR r.digest=zeroblob(8)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(lost > 20);
    let (_, coverage) = scan(&mut store, "nothing", 20, None, LONG);
    assert_eq!(
        (coverage.records, coverage.unavailable_ranges),
        (records, lost)
    );
    assert_eq!(coverage.decoded_frames, frames);
    let named: Vec<_> = coverage.unreadable.into_keys().collect();
    assert_eq!(named, [pack.as_path()]);
}

/// Rule: docs/formats.md `source_read`.
#[test]
fn a_pack_is_named_only_for_a_record_that_the_page_came_to() {
    // The first frame has the first record of each log, and one of the third
    // log that ends in the second frame.
    let logs = Logs::new(&[1, 1, 100], &[]);
    let mut store = logs.index();
    let frames = logs.pack(&mut store, 8_000);
    let pack = logs.damage(&mut store, frames, zeros);
    for (limit, named) in [(2, None), (3, Some(pack))] {
        let (hits, coverage) = scan(&mut store, "[01]-1 every", limit, None, LONG);
        assert_eq!(hits.len(), 2);
        assert_eq!(coverage.unavailable_ranges > 0, named.is_some());
        assert_eq!(coverage.unavailable_source, named);
        assert!(coverage.unreadable.into_keys().eq(named));
    }
}

/// Rule: docs/formats.md `source_read`.
#[test]
fn a_record_across_two_frames_tells_a_damaged_pack_from_a_wrong_index() {
    // As above, the third log has a record that ends in the second frame, and
    // it is the first of them that cannot be read once that frame is altered.
    let long = "00000000-0000-4000-8000-000000000002";
    for sound in [true, false] {
        let logs = Logs::new(&[1, 1, 100], &[]);
        let mut store = logs.index();
        let frames = logs.pack(&mut store, 8_000);
        let (named, reason) = if sound {
            let wrong = "UPDATE records SET digest=zeroblob(8) WHERE transcript_id=(SELECT id FROM transcripts WHERE session_id=?)";
            assert_eq!(store.db.execute(wrong, [long]).unwrap(), 100);
            (None, "run sessidx index --full")
        } else {
            let pack = logs.damage(&mut store, frames, altered);
            (Some(pack), "it is damaged where a record lies")
        };
        let (_, searched) = scan(&mut store, "nothing", 20, None, LONG);
        let (_, shown) = records(&store.db, long, 0).unwrap();
        for coverage in [searched, shown] {
            let first = coverage.unavailable_reason.unwrap();
            assert!(first.contains(reason), "{first}");
            assert_eq!(coverage.unavailable_source, named);
            assert!(coverage.unreadable.into_keys().eq(named.clone()));
        }
    }
}

/// Rules: docs/formats.md `packed_frames`, `source_read`.
#[test]
fn a_frame_that_only_the_end_of_a_record_lies_in_is_checked_whole() {
    // Of the first log in the pack, which is all that is read, the last record
    // ends with the first frame, or goes on in the second.
    for goes_on in [false, true] {
        let logs = Logs::new(&[30, 30], &[]);
        let mut store = logs.index();
        logs.pack(&mut store, 1 << 20);
        let first = "SELECT t.session_id,m.byte_off+m.byte_len FROM pack_members m JOIN transcripts t ON t.path=m.path ORDER BY m.byte_off LIMIT 1";
        let (session, end): (String, usize) = (store.db)
            .query_row(first, [], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap();
        let frames = recut(&logs.only_pack(), end - usize::from(goes_on));
        // The checksum at the end of the second, far behind the record.
        let pack = logs.damage(&mut store, frames, |frame| {
            let mut frame = frame.to_vec();
            *frame.last_mut().unwrap() ^= 1;
            frame
        });
        let named = goes_on.then_some(pack);
        let filters = Filters {
            session: Some(session.clone()),
            ..Filters::default()
        };
        let (_, coverage) =
            query::scan(&mut store.db, "nothing", &filters, 20, None, ROOM, LONG).unwrap();
        let lost = usize::from(goes_on);
        assert_eq!((coverage.records, coverage.unavailable_ranges), (30, lost));
        assert_eq!(coverage.unavailable_source, named);
        assert!(coverage.unreadable.into_keys().eq(named));
        assert_eq!(coverage.decoded_frames, 1 + lost);
        let shown = records(&store.db, &format!("{session}:30"), 0);
        assert_eq!(shown.is_err(), goes_on);
    }
}

/// The index names more records of the first log than one job reads. Rules:
/// docs/formats.md `packed_frames`, `source_read`.
#[test]
fn a_pack_that_goes_before_or_during_a_scan_is_named_and_passed_over() {
    for late in [false, true] {
        let logs = Logs::new(&[700, 1], &[]);
        let mut store = logs.index();
        logs.pack(&mut store, 20_000);
        let pack = logs.only_pack();
        if !late {
            fs::remove_file(&pack).unwrap();
        }
        // The frame table was read before the first row, and no frame yet.
        let path = pack.clone();
        let gone = move |_: &mut rusqlite::functions::Context<'_>| {
            let _ = fs::remove_file(&path);
            Ok(true)
        };
        (store.db)
            .create_scalar_function("gone", 1, FunctionFlags::SQLITE_UTF8, gone)
            .unwrap();
        store
            .db
            .execute_batch(
                "CREATE TEMP VIEW records AS SELECT * FROM main.records WHERE gone(line_no)",
            )
            .unwrap();
        let (hits, coverage) = scan(&mut store, "every", 20, None, LONG);
        assert_eq!((hits.len(), coverage.out_of_time), (0, false));
        assert_eq!(
            (coverage.records, coverage.unavailable_ranges),
            (701, 701),
            "{late}"
        );
        assert_eq!(
            (coverage.decoded_frames, coverage.continuation.is_none()),
            (0, true)
        );
        let reason = coverage.unavailable_reason.unwrap();
        assert!(reason.contains("it is gone"), "{reason}");
        assert_eq!(coverage.unavailable_source, Some(pack));
    }
}
