use crate::common::{serial, sessidx, shell, stream};
use sessidx::{
    adapters::{self, CLAUDE},
    discovery::{Root, RootKind},
};
use std::{
    fs::{self, File},
    os::unix::fs::PermissionsExt,
    time::{Duration, SystemTime},
};

/// The way out that needs no Sessidx: any `zstd` and any `tar`.
/// Rule: docs/formats.md `archive_pack`.
#[test]
fn a_pack_is_private_reported_and_restored_by_plain_zstd_and_tar() {
    const SESSION: &str = "00000000-0000-4000-8000-000000000001";
    const TEXT: &str = "{\"type\":\"user\",\"text\":\"periwinkle\"}\n";
    let serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.db");
    let projects = dir.path().join("logs/projects");
    // Longer than the 155 bytes a `tar` header has for the directories.
    let name = "-work".repeat(40);
    let project = projects.join(&name);
    fs::create_dir_all(&project).unwrap();
    let log = project.join(format!("{SESSION}.jsonl"));
    fs::write(&log, TEXT).unwrap();
    let old = SystemTime::now() - Duration::from_secs(91 * 24 * 60 * 60);
    File::open(&log).unwrap().set_modified(old).unwrap();
    let roots = [Root {
        source: RootKind::Agent(&CLAUDE),
        path: projects,
    }];
    let archive = dir.path().join("archive");
    let own = ["--archive", archive.to_str().unwrap()];
    let run = |args: &[&str], exit| {
        let args = [&["archive"], args].concat();
        let own = if args.contains(&"--archive") {
            &[][..]
        } else {
            &own
        };
        let args = [&args, own].concat();
        stream(
            &sessidx(&serial, &db, &roots, &args).output().unwrap(),
            exit,
        )
    };

    assert_eq!(run(&["verify"], 1)[0]["complete"], true);
    // An archive that cannot be read is not an empty one.
    let file = log.to_str().unwrap();
    assert!(run(&["verify", "--archive", file], 2)[0]["error"].is_string());
    let packed = run(&["pack"], 0);
    assert_eq!(packed[0]["members"], 1);
    assert_eq!(packed[1]["recent_sessions"], 0);
    assert_eq!(packed[1]["searched"]["records"], 1);
    assert_eq!(packed[1]["searched"]["bytes"], TEXT.len());
    let pack = packed[0]["pack"].as_str().unwrap();
    assert!(pack.starts_with(archive.to_str().unwrap()));
    let mode = |path: &str| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(archive.to_str().unwrap()), 0o700);
    assert_eq!(mode(pack), 0o600);

    let again = run(&["pack"], 0);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0]["archived_files"], 1);
    assert_eq!(again[0]["complete"], true);
    assert_eq!(run(&["verify"], 0)[0]["bytes"], TEXT.len());

    let out = dir.path().join("out");
    run(&["restore", SESSION, "--to", out.to_str().unwrap()], 0);
    let plain = dir.path().join("plain");
    fs::create_dir(&plain).unwrap();
    let extract = format!("zstd -dc '{pack}' | tar -x -C '{}'", plain.display());
    assert!(shell(&serial, &extract).status().unwrap().success());
    let member = format!("claude/projects/{name}/{SESSION}.jsonl");
    for dir in [&out, &plain] {
        assert_eq!(fs::read_to_string(dir.join(&member)).unwrap(), TEXT);
    }
    assert!(!db.exists(), "the archive needs no index");

    let mut bytes = fs::read(pack).unwrap();
    bytes[20] ^= 1;
    fs::write(pack, bytes).unwrap();
    let damaged = run(&["verify"], 2);
    assert!(damaged[0]["error"].is_string());
    assert_eq!(damaged[1]["complete"], false);
    fs::remove_file(pack).unwrap();

    // What is not archived is said: a file left, an agent not covered, and a
    // root that is not there.
    std::os::unix::fs::symlink(dir.path(), project.join(SESSION)).unwrap();
    let agy = Root {
        source: RootKind::Agent(adapters::named("agy").unwrap()),
        path: dir.path().join("logs"),
    };
    let both = [roots[0].clone(), agy];
    let pack = |roots: &[Root], exit| {
        let args = [&["archive", "pack"], &own[..]].concat();
        let mut command = sessidx(&serial, &db, roots, &args);
        stream(&command.output().unwrap(), exit)
    };
    let left = pack(&both, 2);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["complete"], false);
    assert!(left[0]["left"][0]["reason"].is_string());
    assert_eq!(left[0]["not_covered"], serde_json::json!(["agy"]));
    let gone = [Root {
        source: RootKind::Agent(&CLAUDE),
        path: dir.path().join("gone"),
    }];
    let error = pack(&gone, 2)[0]["error"].as_str().unwrap().to_owned();
    assert!(error.contains("is not there"));
}
