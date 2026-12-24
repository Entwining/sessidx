//! Measures `sessidx` on this machine's own session logs, for a real-corpus claim
//! in a pull request or a release:
//!
//! ```sh
//! cargo build --release
//! cargo run --release --example measure -- --candidate target/release/sessidx \
//!     --baseline "$BASE/target/release/sessidx" --scratch "$(mktemp -d)" > "$OUT/measure.jsonl"
//! ```
//!
//! where `$BASE` is a release build of the base branch for a pull request, or
//! the previous release for a release. A full history takes tens of minutes,
//! longer than many agents' default shell timeout, so run it in the background.
//! The scratch directory then holds two full indexes of the real logs, redacted
//! text included; delete it when done.
//!
//! Each binary builds its own scratch index from the real roots under
//! `/usr/bin/time -l`, the candidate first. The workload is each verb's most
//! recent invocations that this index itself recorded with a tool result that
//! is not a recognized denial, replayed unchanged, so it follows how `sessidx` is
//! used rather than what a measurer picks; a result shows that the shell line
//! ran, not that this invocation in it did. Each transcript supplies at most
//! one, its most recent that a more recent transcript has not already
//! supplied, since a session that retries a query with small changes would
//! otherwise fill a verb's sample by itself. An untimed run of each command per
//! binary drops the command when a binary exits 2 in less than two seconds,
//! which counts as refusing the invocation, as for an option renamed since it
//! was recorded. A command that exits 2 later is kept and timed, since a query
//! that fails at its time limit does so. A refresh that spends its own budget
//! first, as when another process writes session logs, can keep a refused
//! invocation too; `exit_2` then shows it. Every binary reads only the roots
//! that all of them accept, because a binary from before a source existed, such
//! as the `shell` log, rejects its `--root` even when the path is absent; the header's
//! `sources_left_out` names what a comparison left out, which the candidate
//! measured alone or against a baseline that reads it covers. The candidate
//! must accept every root, so a malformed `--root` fails the run before the
//! report starts, and a candidate older than a default source, as when the
//! binaries are swapped, needs `--root` for each other source.
//!
//! Each verb times up to 32 commands, each `--runs` times per binary, the
//! binaries alternating so that drift falls on both. A percentile pooled over
//! every run reflects the spread between commands only while no command holds
//! 5% of the runs; a command that holds more puts the nearest-rank p95 inside
//! its own runs, which then report its typical time. In the `warm` condition
//! every command runs with nothing new to index; in the `append` condition the
//! four most recent commands of each verb run with records appended to a
//! synthetic transcript before every pair, as when an agent queries while its
//! own transcript grows. Run it from an ordinary shell on an otherwise idle
//! machine: agent sandboxes break `/usr/bin/time -l`, and anything else
//! writing session logs shows up in the refresh tallies.
//!
//! The JSON Lines report never holds a command's text, a path, or a session ID,
//! so it can be pasted into a pull request:
//!
//! - `header`: the machine, the run's settings, the sources left out, and each
//!   binary's version and SHA-256.
//! - `build` per binary: transcripts, records, database bytes, and the wall
//!   seconds and peak RSS of one full build. The transcripts and records differ
//!   between the binaries only by what was written in between, unless one
//!   indexes differently. The seconds and peak RSS are single samples to judge
//!   against the targets, not against each other: the second build runs on a
//!   page cache the first warmed, and peak RSS counts resident file pages, so
//!   the same binary's can differ widely between two builds. Swap `--candidate`
//!   and `--baseline` to see the order's effect. Records include the lines of
//!   a shell log.
//! - `workload` per verb: the commands timed, one per transcript; the
//!   transcripts and invocations recorded in the window, of which `unreplayable`
//!   invocations cannot be replayed faithfully; and how many commands each
//!   binary refused, a command any binary refused being dropped.
//! - `timing` per condition, verb, and binary: p50, nearest-rank p95, and
//!   maximum seconds over every run of the verb's commands, however long it
//!   took; each command's p50 in workload order, the same order for every
//!   binary; the runs that exited 0, 1, and 2; the runs whose
//!   answer was not complete, a page with a cursor to continue included, since
//!   `grep` returns one both at its limit and at its deadline; the stale runs;
//!   the runs that refreshed something, with the records they indexed; and
//!   the records returned and source bytes searched, summed over the runs, or
//!   null where the binary does not say, as `sql` and `count` name no bytes. A
//!   binary whose pages return more cannot be compared by seconds per run
//!   alone: a `grep` page of excerpts holds more hits than one of whole
//!   records, so it reads further before it fills. Runs that took at least the
//!   two seconds of `sessidx::BUDGET` are also counted apart in `past_budget`,
//!   with the source bytes they searched per second, and
//!   `p95_seconds_within_budget` leaves them out. That is one reference for
//!   every verb and binary, not a sign that a deadline ended the run: a `grep`
//!   page may read for `sessidx::GREP_BUDGET` after its refresh, or for less in
//!   an earlier release, so one counted there can be complete, and one that its
//!   deadline ended takes that long however fast the scan is.
//! - `agreement` per verb when a baseline is given: over the warm runs, paired
//!   by run number so that each pair ran back to back, the commands whose data
//!   records differed in more than half of the pairs, and those the baseline
//!   answered completely and the candidate did not in more than half, so that
//!   doing less cannot pass for being faster while one run that its time limit
//!   ended, which `exit_2` and `incomplete` show, does not pass for a
//!   difference. A difference is a lead, not a verdict: a `sql` query without
//!   `ORDER BY`, or a page both binaries cut at their deadline, can
//!   legitimately differ.
//! - `upgrade` when a baseline is given: the candidate on a byte copy of the
//!   baseline's index, as a user who upgrades meets it. `first` is one
//!   `count failures`: its exit, seconds, completeness, staleness, whether it
//!   failed, and the `recovery` it names, `index` for an error naming it or a
//!   refresh that stopped with a continuation. `recovery` then holds that
//!   command's wall seconds and peak RSS, and `after` the same query once it
//!   ran.
//! - `end`: the load average and the run's seconds.

#[path = "../shared/answer.rs"]
mod answer;
mod timing;
mod workload;

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use jiff::Timestamp;
use serde_json::{Value, json};
use sessidx::normalize::stored_time;
use sha2::{Digest, Sha256};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Instant;
use timing::{Run, agreement, finished, time, timing, validate};
use workload::workload;

/// Synthetic records appended before each pair of runs in the `append` condition.
const APPENDED: usize = 20;

/// Commands of each verb, the most recent first, timed in the `append` condition.
const APPEND_COMMANDS: usize = 4;

#[derive(Parser)]
struct Args {
    /// Binary to measure
    #[arg(long, value_name = "PATH")]
    candidate: PathBuf,
    /// Binary to compare with, run alternately with the candidate on its own index
    #[arg(long, value_name = "PATH")]
    baseline: Option<PathBuf>,
    /// Empty directory for the scratch indexes and the synthetic transcript
    #[arg(long, value_name = "DIR")]
    scratch: PathBuf,
    /// Timed runs of each command per binary
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u32).range(5..))]
    runs: u32,
    /// Take commands recorded at or after this UTC date or RFC 3339 timestamp
    #[arg(long, value_name = "TIME", value_parser = sessidx::query::date)]
    since: Option<Timestamp>,
    /// Take commands recorded before this UTC date or RFC 3339 timestamp, such as a window a change was not tuned on
    #[arg(long, value_name = "TIME", value_parser = sessidx::query::date)]
    until: Option<Timestamp>,
    /// Root to index instead of the defaults, as `sessidx --root` takes it; repeat for each root
    #[arg(long = "root", value_name = "SOURCE=PATH")]
    roots: Vec<String>,
}

/// Each verb with the argument lists of its commands.
type Workload = Vec<(&'static str, Vec<Vec<String>>)>;

struct Binary {
    name: &'static str,
    path: PathBuf,
    db: PathBuf,
    /// It prints text without `--json`, which has fewer numbers.
    json: bool,
}

impl Binary {
    fn new(name: &'static str, path: &Path, db: PathBuf) -> Result<Self> {
        let takes_json = command(path).args(["--json", "--version"]).output()?;
        Ok(Self {
            name,
            path: path.to_owned(),
            db,
            json: takes_json.status.success(),
        })
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    ensure!(
        fs::read_dir(&args.scratch)
            .with_context(|| format!("cannot read {}", args.scratch.display()))?
            .next()
            .is_none(),
        "{} is not empty",
        args.scratch.display()
    );
    let synthetic = args.scratch.join("synthetic");
    fs::create_dir(&synthetic)?;
    let transcript = synthetic.join("measure.jsonl");
    let mut appended = 0;
    append(&transcript, &mut appended, 1)?;

    let mut binaries = vec![Binary::new(
        "candidate",
        &args.candidate,
        args.scratch.join("candidate.db"),
    )?];
    if let Some(path) = &args.baseline {
        binaries.push(Binary::new(
            "baseline",
            path,
            args.scratch.join("baseline.db"),
        )?);
    }
    let (roots, left_out) = shared_roots(&binaries, roots(&args.roots, &synthetic)?)?;
    let started = Instant::now();
    emit(header(&args, &binaries, &left_out)?);

    for b in &binaries {
        emit(build(b, &roots)?);
    }

    let workload = replayed(&binaries, &roots, &args)?;

    for (verb, commands) in &workload {
        let runs = time(
            binaries.len(),
            commands,
            args.runs,
            || Ok(()),
            |b, argv| run(&binaries[b], &roots, argv),
        )?;
        for (b, per_command) in binaries.iter().zip(&runs) {
            emit(timing("warm", verb, b.name, per_command));
        }
        if let [candidate, baseline] = &runs[..] {
            emit(agreement(verb, candidate, baseline));
        }
    }
    for (verb, commands) in &workload {
        if commands.is_empty() {
            continue;
        }
        let runs = time(
            binaries.len(),
            &commands[..commands.len().min(APPEND_COMMANDS)],
            args.runs,
            || append(&transcript, &mut appended, APPENDED),
            |b, argv| run(&binaries[b], &roots, argv),
        )?;
        for (b, per_command) in binaries.iter().zip(&runs) {
            emit(timing("append", verb, b.name, per_command));
        }
    }
    if let [candidate, baseline] = &binaries[..] {
        emit(upgrade(candidate, baseline, &args.scratch, &roots)?);
    }
    emit(json!({
        "type": "end",
        "load_1m": load()?,
        "seconds": started.elapsed().as_secs_f64(),
    }));
    Ok(())
}

/// Each verb's recorded commands that every binary accepts, after bringing
/// each index up to the logs written while the binaries built, outside the
/// refresh budget, so that the timed runs start from the same state.
fn replayed(binaries: &[Binary], roots: &[String], args: &Args) -> Result<Workload> {
    let candidates = workload(&binaries[0].db, args.since, args.until)?;
    for b in binaries {
        check(
            b,
            "index",
            &command(&b.path)
                .args(invocation(b, roots, &["index".into()]))
                .output()?,
        )?;
    }
    let mut workload = Vec::new();
    for (verb, list) in candidates {
        let (kept, refused) = validate(binaries.len(), list.replayable, |b, argv| {
            run(&binaries[b], roots, argv)
        })?;
        emit(json!({
            "type": "workload",
            "verb": verb,
            "commands": kept.len(),
            "transcripts": list.transcripts,
            "invocations": list.invocations,
            "unreplayable": list.unreplayable,
            "refused": binaries
                .iter()
                .zip(refused)
                .map(|(b, n)| (b.name.to_owned(), n.into()))
                .collect::<serde_json::Map<_, _>>(),
        }));
        workload.push((verb, kept));
    }
    Ok(workload)
}

/// The session roots to index, given or the defaults, and the synthetic one.
fn roots(given: &[String], synthetic: &Path) -> Result<Vec<String>> {
    let mut roots = if given.is_empty() {
        let home = std::env::home_dir().context("home directory unknown")?;
        sessidx::discovery::defaults(&home)
            .into_iter()
            .map(|r| format!("{}={}", r.source.name(), r.path.display()))
            .collect()
    } else {
        given.to_vec()
    };
    roots.push(format!("claude={}", synthetic.display()));
    Ok(roots)
}

/// The roots every binary accepts, and the sources of the others. The
/// candidate, the first binary, must accept every root, so a malformed one
/// fails the run instead of being left out.
fn shared_roots(binaries: &[Binary], roots: Vec<String>) -> Result<(Vec<String>, Vec<String>)> {
    let probe = |b: &Binary, root: &str| {
        command(&b.path)
            .args(["--root", root, "--version"])
            .output()
    };
    let (candidate, others) = binaries.split_first().context("no binary")?;
    for root in &roots {
        let out = probe(candidate, root)?;
        ensure!(
            out.status.success(),
            "the candidate rejects --root {root}: {}",
            String::from_utf8_lossy(&out.stdout).trim()
        );
    }
    let mut shared = Vec::new();
    let mut left_out = Vec::new();
    'roots: for root in roots {
        for b in others {
            if !probe(b, &root)?.status.success() {
                let (source, _) = root.split_once('=').context("the candidate accepted it")?;
                if !left_out.iter().any(|s| s == source) {
                    left_out.push(source.to_owned());
                }
                continue 'roots;
            }
        }
        shared.push(root);
    }
    Ok((shared, left_out))
}

fn header(args: &Args, binaries: &[Binary], left_out: &[String]) -> Result<Value> {
    let mut identities = serde_json::Map::new();
    for b in binaries {
        identities.insert(
            b.name.into(),
            json!({
                "version": output(&b.path, &["--version"])?,
                "sha256": hex::encode(Sha256::digest(fs::read(&b.path)?)),
            }),
        );
    }
    Ok(json!({
        "type": "header",
        "date": format!("{:.0}", Timestamp::now()),
        "commit": output("git", &["rev-parse", "HEAD"])?,
        "binaries": identities,
        "chip": output("sysctl", &["-n", "machdep.cpu.brand_string"])?,
        "cores": output("sysctl", &["-n", "hw.ncpu"])?.parse::<u32>()?,
        "memory_bytes": output("sysctl", &["-n", "hw.memsize"])?.parse::<u64>()?,
        "load_1m": load()?,
        "since": args.since,
        "until": args.until,
        "runs": args.runs,
        "appended_per_pair": APPENDED,
        "sources_left_out": left_out,
    }))
}

#[expect(
    clippy::disallowed_methods,
    reason = "the harness spawns the binaries it measures and runs alone"
)]
fn command(program: impl AsRef<OsStr>) -> Command {
    Command::new(program)
}

fn output(program: impl AsRef<OsStr>, args: &[&str]) -> Result<String> {
    let program = program.as_ref();
    let out = command(program).args(args).output()?;
    ensure!(
        out.status.success(),
        "{} failed: {}",
        program.display(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

/// The 1-minute load average, context for a reader rather than proof of an idle machine.
fn load() -> Result<f64> {
    let text = output("sysctl", &["-n", "vm.loadavg"])?;
    let first = text.trim_start_matches('{').split_whitespace().next();
    Ok(first.context("unexpected vm.loadavg")?.parse()?)
}

fn emit(record: Value) {
    println!("{record}");
}

/// The arguments that run `args` on `binary`'s scratch index.
fn invocation(binary: &Binary, roots: &[String], args: &[String]) -> Vec<OsString> {
    let mut argv = vec!["--db".into(), binary.db.clone().into()];
    for r in roots {
        argv.extend(["--root".into(), r.into()]);
    }
    argv.extend(args.iter().map(Into::into));
    let prints_text = |verb| ["search", "grep", "show", "memory"].contains(&verb);
    if binary.json
        && args.first().is_some_and(|verb| prints_text(verb))
        && !(args.iter().take_while(|arg| *arg != "--")).any(|arg| arg == "--json")
    {
        // Behind the verb, since a `--` can end the options.
        let verb = argv.len() - args.len();
        argv.insert(verb + 1, "--json".into());
    }
    argv
}

/// Fails a maintenance command that did not exit 0 with its `end` record, or
/// with its stderr when it printed none.
fn check(binary: &Binary, what: &str, out: &Output) -> Result<()> {
    if out.status.success() {
        return Ok(());
    }
    let detail = record(&String::from_utf8_lossy(&out.stdout), "end").map_or_else(
        |_| String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        |end| end.to_string(),
    );
    bail!("{} {what} failed ({}): {detail}", binary.name, out.status)
}

/// Runs an `index` command under `/usr/bin/time -l`, returning its wall
/// seconds and peak RSS bytes.
fn timed_index(binary: &Binary, roots: &[String], args: &[&str]) -> Result<(f64, u64)> {
    let args: Vec<String> = args.iter().map(|&a| a.to_owned()).collect();
    let out = command("/usr/bin/time")
        .arg("-l")
        .arg(&binary.path)
        .args(invocation(binary, roots, &args))
        .output()?;
    check(binary, &args.join(" "), &out)?;
    time_stats(&String::from_utf8_lossy(&out.stderr)).context(
        "/usr/bin/time -l reported no wall time or peak RSS; run outside any agent sandbox",
    )
}

fn build(binary: &Binary, roots: &[String]) -> Result<Value> {
    let (wall, rss) = timed_index(binary, roots, &["index", "--full"])?;
    let out = command(&binary.path)
        .args(invocation(binary, roots, &["doctor".into()]))
        .output()?;
    check(binary, "doctor", &out)?;
    let doctor = record(std::str::from_utf8(&out.stdout)?, "doctor")
        .with_context(|| format!("{} doctor", binary.name))?;
    Ok(json!({
        "type": "build",
        "binary": binary.name,
        "transcripts": doctor["sessions"],
        "records": doctor["records"],
        "database_bytes": fs::metadata(&binary.db)?.len(),
        "seconds": wall,
        "peak_rss_bytes": rss,
    }))
}

/// The candidate on a byte copy of the baseline's index, as a user who upgrades
/// meets it: the first query, the recovery its `end` names, and a query after.
fn upgrade(
    candidate: &Binary,
    baseline: &Binary,
    scratch: &Path,
    roots: &[String],
) -> Result<Value> {
    let upgraded = Binary {
        name: "upgraded",
        path: candidate.path.clone(),
        db: scratch.join("upgraded.db"),
        json: candidate.json,
    };
    // A byte copy: rewriting an APFS clone in place scatters its blocks.
    for suffix in ["", "-wal"] {
        let from = PathBuf::from(format!("{}{suffix}", baseline.db.display()));
        if from.exists() {
            io::copy(
                &mut File::open(&from)?,
                &mut File::create_new(format!("{}{suffix}", upgraded.db.display()))?,
            )?;
        }
    }
    let (first, recovery) = upgrade_query(&upgraded, roots)?;
    let recovered = match recovery {
        Some(ran) => {
            let (seconds, rss) =
                timed_index(&upgraded, roots, &ran.split(' ').collect::<Vec<_>>())?;
            json!({"ran": ran, "seconds": seconds, "peak_rss_bytes": rss})
        }
        None => Value::Null,
    };
    let (after, _) = upgrade_query(&upgraded, roots)?;
    Ok(json!({"type": "upgrade", "first": first, "recovery": recovered, "after": after}))
}

/// One `count failures` on `binary`'s index and the recovery its `end` names.
fn upgrade_query(binary: &Binary, roots: &[String]) -> Result<(Value, Option<&'static str>)> {
    let start = Instant::now();
    let out = command(&binary.path)
        .args(invocation(
            binary,
            roots,
            &["count".into(), "failures".into()],
        ))
        .output()?;
    let seconds = start.elapsed().as_secs_f64();
    let (_, end) = answer::read(&String::from_utf8_lossy(&out.stdout)).context("no end record")?;
    let recovery = recovery(&end);
    Ok((
        json!({
            "exit": out.status.code(),
            "seconds": seconds,
            "complete": end["complete"],
            "stale": end["stale"],
            "error": !end["error"].is_null(),
            "recovery": recovery,
        }),
        recovery,
    ))
}

/// The index command an `end` record asks for: its error's recovery
/// instruction, or `index` for a refresh that left a continuation.
fn recovery(end: &Value) -> Option<&'static str> {
    let error = end["error"].as_str().unwrap_or_default();
    if error.contains("sessidx index") || !end["refresh"]["continuation"].is_null() {
        Some("index")
    } else {
        None
    }
}

/// Wall seconds and peak RSS bytes from the stderr of macOS `/usr/bin/time -l`.
fn time_stats(stderr: &str) -> Option<(f64, u64)> {
    let wall = stderr.lines().find_map(|l| {
        let mut words = l.split_whitespace();
        let value = words.next()?;
        (words.next()? == "real")
            .then_some(value)?
            .parse::<f64>()
            .ok()
    });
    let rss = stderr.lines().find_map(|l| {
        l.trim()
            .strip_suffix("maximum resident set size")?
            .trim()
            .parse::<u64>()
            .ok()
    });
    Some((wall?, rss?))
}

/// The record of type `kind` in a command's output, searched from the end.
fn record(stdout: &str, kind: &str) -> Result<Value> {
    stdout
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["type"] == kind)
        .with_context(|| format!("no {kind} record"))
}

fn run(binary: &Binary, roots: &[String], args: &[String]) -> Result<Run> {
    let mut cmd = command(&binary.path);
    cmd.args(invocation(binary, roots, args));
    let start = Instant::now();
    let out = cmd.output()?;
    let seconds = start.elapsed().as_secs_f64();
    finished(seconds, &out).with_context(|| {
        format!(
            "{} printed no end record ({}): {}",
            binary.name,
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )
    })
}

/// Appends `n` user messages with fresh identifiers to the synthetic Claude transcript.
fn append(path: &Path, appended: &mut usize, n: usize) -> Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let ts = stored_time(Timestamp::now());
    for _ in 0..n {
        *appended += 1;
        let record = json!({
            "type": "user",
            "uuid": format!("measure-{appended}"),
            "sessionId": "measure",
            "timestamp": ts,
            "message": {"role": "user", "content": format!("measure append {appended}: the quick brown fox jumps over the lazy dog while the index refreshes")},
        });
        writeln!(file, "{record}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_l_output_gives_wall_seconds_and_peak_rss() {
        let stderr = "      331.51 real       900.10 user        40.20 sys\n           236290048  maximum resident set size\n                   0  average shared memory size\n";
        assert_eq!(time_stats(stderr), Some((331.51, 236290048)));
        assert_eq!(
            time_stats("time: sysctl kern.clockrate: Operation not permitted\n"),
            None
        );
    }

    #[test]
    fn an_upgraded_index_names_the_recovery_its_end_record_asks_for() {
        let end = |error: Value, continuation: Value| json!({"type": "end", "error": error, "refresh": {"continuation": continuation}});
        let schema = end(
            json!("an earlier Sessidx wrote this index; run `sessidx index`"),
            Value::Null,
        );
        assert_eq!(recovery(&schema), Some("index"));
        let compact = end(
            json!(
                "most of the index was written since it was last compacted; run `sessidx index` to compact it"
            ),
            Value::Null,
        );
        assert_eq!(recovery(&compact), Some("index"));
        assert_eq!(
            recovery(&end(Value::Null, json!("/x.jsonl"))),
            Some("index")
        );
        assert_eq!(recovery(&end(Value::Null, Value::Null)), None);
        assert_eq!(
            recovery(&end(json!("deadline exceeded"), Value::Null)),
            None
        );
    }

    #[test]
    fn a_binary_that_rejects_a_source_leaves_its_roots_out_for_every_binary() {
        // A concurrent fork can inherit a newly written script's writable
        // descriptor and make exec fail with ETXTBSY on Linux.
        let binary = |name, path: &str| Binary {
            name,
            path: path.into(),
            db: "unused.db".into(),
            json: true,
        };
        let old = binary("baseline", "tests/fixtures/claude-only.sh");
        let new = binary("candidate", "/usr/bin/true");
        let roots = || vec!["claude=/c".to_owned(), "shell=/s".to_owned()];
        assert_eq!(
            shared_roots(&[new, old], roots()).unwrap(),
            (vec!["claude=/c".to_owned()], vec!["shell".to_owned()])
        );
        let new = binary("candidate", "/usr/bin/true");
        assert_eq!(shared_roots(&[new], roots()).unwrap(), (roots(), vec![]));
        // A root the candidate rejects is malformed, not a source to leave out.
        for malformed in ["/s", "bogus=/s"] {
            let new = binary("candidate", "tests/fixtures/claude-only.sh");
            let old = binary("baseline", "/usr/bin/false");
            assert!(shared_roots(&[new, old], vec![malformed.to_owned()]).is_err());
        }
    }

    #[test]
    fn a_binary_that_prints_text_is_asked_for_json() {
        let binary = |json| Binary {
            name: "candidate",
            path: "unused".into(),
            db: "x.db".into(),
            json,
        };
        let given = |binary: &Binary, args: &str| -> String {
            let args: Vec<String> = args.split(' ').map(str::to_owned).collect();
            let argv = invocation(binary, &[], &args);
            argv[2..].join(OsStr::new(" ")).into_string().unwrap()
        };
        let new = binary(true);
        assert_eq!(given(&new, "grep -- -x"), "grep --json -- -x");
        assert_eq!(given(&new, "show s --json"), "show s --json");
        assert_eq!(given(&new, "grep -- --json"), "grep --json -- --json");
        assert_eq!(given(&new, "sql q"), "sql q");
        assert_eq!(given(&binary(false), "grep x"), "grep x");
    }

    #[test]
    fn a_run_without_an_end_record_reports_how_the_binary_exited() {
        let binary = Binary {
            name: "candidate",
            path: "/usr/bin/false".into(),
            db: "unused.db".into(),
            json: true,
        };
        let error = run(&binary, &[], &[]).err().unwrap().to_string();
        assert!(error.contains("exit status: 1"), "{error}");
    }
}
