use super::{pool::Pool, read::*, *};

/// Rule: docs/formats.md `grep_threads`.
#[test]
fn a_job_that_panics_is_answered_and_its_thread_goes_on() {
    std::thread::scope(|scope| {
        let mut pool = Pool::start(scope, 1, |job: u32| {
            assert_ne!(job, 1, "a synthetic panic");
            job
        });
        for job in 0..3 {
            pool.send(job, job).unwrap();
        }
        assert_eq!(pool.running, 3);
        let answers: Vec<_> = (0..3).map(|_| pool.wait().ok()).collect();
        assert_eq!(answers, [Some(0), None, Some(2)]);
        assert_eq!(pool.running, 0);
    });
}

/// Rule: docs/formats.md `grep_threads`.
#[test]
fn the_job_that_comes_first_in_the_scan_is_run_first() {
    let (go, wait) = std::sync::mpsc::channel();
    let wait = &std::sync::Mutex::new(wait);
    std::thread::scope(|scope| {
        let mut pool = Pool::start(scope, 1, |job: u32| {
            wait.lock().unwrap().recv().unwrap();
            job
        });
        pool.send(9, 9).unwrap();
        go.send(()).unwrap();
        assert_eq!(pool.running, 1);
        assert_eq!(pool.wait().unwrap(), 9);
        // The thread may take the first of these before the others are there.
        for job in [0, 8, 5, 7] {
            pool.send(job, job).unwrap();
        }
        (0..4).for_each(|_| go.send(()).unwrap());
        let order: Vec<_> = (0..4).map(|_| pool.wait().unwrap()).collect();
        assert_eq!(order, [0, 5, 7, 8]);
    });
}

/// Rule: docs/formats.md `grep_waiting`.
#[test]
fn a_job_stops_at_the_first_hit_that_does_not_fit_on_the_page() {
    // Five lines match, whose texts take 26 bytes each, when what a text page
    // leaves out is not counted.
    let piece = piece(9);
    let odd = format!("{{\"line\":1,\"word\":\"needle{}\"}}", "\u{7f}".repeat(99));
    for (room, hits) in [(0, 2), (51, 2), (52, 3), (129, 5), (200, 5)] {
        let mut search = search(9, Instant::now() + Duration::from_secs(60));
        search.room = room;
        let mut texts: Vec<_> = (1..=9).map(text).collect();
        texts[0] = odd.clone();
        let part = read(&mut Turn::new(&search), &piece, texts);
        assert_eq!((part.hits(), part.whole), (hits, hits == 5), "{room}");
    }
}

fn search(limit: usize, deadline: Instant) -> Search {
    Search {
        pattern: Regex::new("needle").unwrap(),
        deadline,
        limit,
        room: usize::MAX,
        over: AtomicBool::new(false),
    }
}

/// A record that matches at each odd line.
fn text(line: i64) -> String {
    let word = if line % 2 == 1 { "needle" } else { "hay" };
    format!("{{\"line\":{line},\"word\":\"{word}\"}}")
}

fn read(turn: &mut Turn, piece: &Piece, texts: Vec<String>) -> Part {
    let texts: Vec<_> = texts.into_iter().map(|t| Ok(t.into_bytes())).collect();
    let (texts, buf) = (texts.into_iter(), &mut Vec::new());
    turn.read(piece, &mut Bytes::Held { texts, buf })
}

fn lines(turn: &mut Turn, lines: i64) -> Part {
    read(turn, &piece(lines), (1..=lines).map(text).collect())
}

fn piece(lines: i64) -> Piece {
    let row = |line| Row {
        line,
        offset: None,
        length: text(line).len() as u64,
        digest: [0; 8],
    };
    Piece {
        key: (0, 0),
        file: Arc::new(SelectedFile {
            transcript_id: 1,
            path: "log".into(),
            agent: crate::adapters::CLAUDE.name.into(),
            dev: 0,
            inode: 0,
            pack: None,
            length: 0,
            last: i64::MAX,
        }),
        rows: (1..=lines).map(row).collect(),
        last: true,
        cut: false,
        first: false,
    }
}

/// Nothing is read behind a record that ends the command. Rule: docs/formats.md
/// `grep_index_steps`.
#[test]
fn a_part_with_a_record_that_cannot_be_printed_is_not_whole() {
    let search = search(9, Instant::now() + Duration::from_secs(60));
    // The adapter leaves out what is too deep to parse whole.
    let (open, close) = ("[".repeat(140), "]".repeat(140));
    let deep = format!(
        r#"{{"type":"assistant","uuid":"u","sessionId":"s","timestamp":"2026-10-01T00:00:00Z","message":{{"role":"assistant","content":[{{"type":"text","text":"needle"}},{{"type":"image","source":{open}1{close}}}]}}}}"#
    );
    let part = read(
        &mut Turn::new(&search),
        &piece(3),
        vec![text(1), deep, text(3)],
    );
    assert!(part.error.is_some() && !part.whole);
    assert_eq!(records(&part), 1);
}

/// Rules: docs/formats.md `source_read`, `grep_waiting`.
#[test]
fn a_source_that_cannot_be_read_is_named_behind_another_cause() {
    let search = search(9, Instant::now() + Duration::from_secs(60));
    let named = |file: &str| {
        Err(crate::query::ranges::unreadable_pack(
            file.as_ref(),
            "r".into(),
        ))
    };
    let other = || Err(anyhow::anyhow!("changed"));
    let texts = vec![other(), named("a"), other(), named("a")].into_iter();
    let buf = &mut Vec::new();
    let part = Turn::new(&search).read(&piece(4), &mut Bytes::Held { texts, buf });
    // One sum up to the first that is named, and one from there on.
    assert_eq!(part.steps.len(), 2);
    let mut coverage = Coverage::default();
    for step in part.steps {
        let Step::Passed(run) = step else {
            panic!("a hit")
        };
        let (count, reason) = run.unavailable.unwrap();
        coverage.unavailable(count, &reason);
    }
    assert_eq!(coverage.unavailable_ranges, 4);
    assert_eq!(coverage.unavailable_reason.as_deref(), Some("changed"));
    assert_eq!(coverage.unavailable_source, None);
    let named: Vec<_> = coverage.unreadable.into_keys().collect();
    assert_eq!(named, [Path::new("a")]);
}

fn records(part: &Part) -> usize {
    let of = |step: &Step| match step {
        Step::Passed(run) => run.records,
        Step::Hit { .. } => 1,
    };
    part.steps.iter().map(of).sum()
}

/// Rule: docs/formats.md `grep_progress`.
#[test]
fn the_first_record_of_a_page_is_read_however_late_it_is() {
    let late = search(9, Instant::now());
    for (first, count) in [(true, 1), (false, 0)] {
        let piece = Piece { first, ..piece(4) };
        let texts = (1..=4).map(text).collect();
        let part = read(&mut Turn::new(&late), &piece, texts);
        assert_eq!((records(&part), part.whole), (count, false));
    }
    let in_time = search(9, Instant::now() + Duration::from_secs(60));
    let mut turn = Turn::new(&in_time);
    let part = lines(&mut turn, 4);
    assert_eq!((records(&part), part.whole), (4, true));
    in_time.over.store(true, Ordering::Relaxed);
    assert_eq!(records(&lines(&mut turn, 4)), 0);
}

/// Rule: docs/formats.md `grep_waiting`.
#[test]
fn a_job_keeps_no_more_hits_than_a_page_may_have() {
    let search = search(3, Instant::now() + Duration::from_secs(60));
    let mut turn = Turn::new(&search);
    let parts = [4, 9, 9].map(|count| lines(&mut turn, count));
    assert_eq!(parts.each_ref().map(Part::hits), [2, 1, 0]);
    assert_eq!(parts.each_ref().map(records), [4, 1, 0]);
    assert_eq!(parts.map(|part| part.whole), [true, false, false]);
}

/// Rule: docs/formats.md `grep_waiting`.
#[test]
fn hits_that_wait_fill_a_page_together_with_those_on_it() {
    let db = Connection::open_in_memory().unwrap();
    let mut display = db
        .prepare(&format!(
            "SELECT '{}','s','log','s',?2,NULL,NULL,0,?1,0,'user',NULL,NULL,NULL,NULL,0,NULL",
            crate::adapters::CLAUDE.name
        ))
        .unwrap();
    let mut state = ScanState {
        next: (1, 0),
        hits: Vec::new(),
        coverage: Coverage::default(),
        used: 0,
        limit: 6,
        room: Room {
            format: crate::output::Format::Text,
            bytes: 10_000,
        },
        full: false,
    };
    let search = search(9, Instant::now() + Duration::from_secs(60));
    let part = lines(&mut Turn::new(&search), 4);
    assert!(!state.commit(1, part, &mut display).unwrap());
    assert_eq!(state.hits.len(), 2);
    assert_eq!(
        [3, 4].map(|waiting| state.filled_by(waiting)),
        [false, true]
    );
}

/// Rule: docs/formats.md `grep_waiting`.
#[test]
fn hits_that_wait_are_counted_up_to_where_reading_stands() {
    let search = search(9, Instant::now() + Duration::from_secs(60));
    let part = |count| lines(&mut Turn::new(&search), count);
    let mut ready = Ready::default();
    ready.insert((1, 0), part(5));
    ready.insert((2, 0), part(1));
    assert_eq!(ready.hits, 0);
    ready.count_to((2, 0));
    assert_eq!(ready.hits, 3);
    ready.insert((0, 0), part(3));
    ready.insert((2, 1), part(1));
    assert_eq!(ready.hits, 5);
    assert_eq!([(2, 0), (2, 1)].map(|key| ready.hits_in_file(key)), [1, 2]);
    for (key, left) in [((0, 0), 3), ((2, 0), 3), ((1, 0), 0)] {
        assert!(ready.take(key).is_some());
        assert_eq!(ready.hits, left);
    }
    // What comes in where reading stands is counted once that goes on.
    ready.insert((2, 0), part(1));
    assert_eq!(ready.hits, 0);
    ready.count_to((3, 0));
    assert_eq!(ready.hits, 2);
}
