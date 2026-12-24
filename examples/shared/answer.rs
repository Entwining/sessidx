//! Reads what a `sessidx` prints, which can be an earlier release than this
//! checkout: the installed one, or a baseline. Up to 0.0.27 every verb printed
//! JSON Lines without `--json`, and each row of `sql` and `count` stood in
//! `data` of a record whose `type` is `row`.

use serde_json::Value;

/// The rows or data records of an answer, and its last record, which says how
/// it ended. None for a text, or an answer without such a record.
pub fn read(stdout: &str) -> Option<(Vec<Value>, Value)> {
    let mut records: Vec<Value> = stdout
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()
        .ok()?;
    let marked = |record: &Value, mark: &str| record["type"] == mark || record["sessidx"] == mark;
    let end = records.pop().filter(|last| marked(last, "end"))?;
    if records.first().is_some_and(|first| marked(first, "begin")) {
        records.remove(0);
    }
    for record in &mut records {
        if record["type"] == "row" && record["data"].is_object() {
            *record = record["data"].take();
        }
    }
    Some((records, end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rows_are_read_as_every_release_prints_them() {
        let earlier = "{\"type\":\"begin\"}\n{\"type\":\"row\",\"data\":{\"n\":1}}\n{\"type\":\"end\",\"complete\":true}\n";
        let bare = "{\"sessidx\":\"begin\"}\n{\"n\":1}\n{\"sessidx\":\"end\",\"complete\":true}\n";
        for stdout in [earlier, bare] {
            let (rows, end) = read(stdout).unwrap();
            assert_eq!(rows, [json!({"n": 1})]);
            assert_eq!(end["complete"], true);
        }
        let failed = "{\"sessidx\":\"end\",\"complete\":false,\"error\":\"x\"}\n";
        assert_eq!(read(failed).unwrap().0, [Value::Null; 0]);
        assert!(read("sessidx search: 1 session · complete\n").is_none());
        assert!(read("{\"n\":1}\n").is_none());
        assert!(read("").is_none());
    }
}
