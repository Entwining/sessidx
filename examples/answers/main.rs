//! Summarize anonymized observations from a lookup trial. Feed JSON Lines on stdin.
//!
//! ```sh
//! cargo run --example answers <<'EOF'
//! {"case":"q1","variant":"a","attempt":{"runtime":"r","model":"m","effort":"high","correct":false,"turns":3,"tool_calls":4,"shell_commands":6,"input_tokens":900,"output_tokens":80,"elapsed_ms":7250}}
//! {"case":"q2","variant":"a","attempt":{"runtime":"r","model":"m","effort":"high","correct":true,"turns":1,"elapsed_ms":2200}}
//! EOF
//! ```
//!
//! Freeze questions and grading before comparing variants. Match runs by
//! `case`. Keep trial data outside the repository.
//!
//! One `attempt` covers a run from question to final answer or timeout. Include
//! the cost of every failure and retry in that run. Give each independently
//! graded repeat a new case key, even for the same question. Set `correct` from
//! the final grade against all required facts and what the agent saw. A supported
//! conclusion that the history is insufficient can be correct.
//!
//! Count model turns, tool calls and shell commands separately. Include cache
//! reads and writes in input and reasoning in output, each once. Give elapsed
//! milliseconds. Only `runtime` is required in `attempt`. Omit unknown values
//! or use `null`.
//!
//! Each runtime, model, effort and variant gets totals over all attempts, with
//! time in seconds. A missing measurement makes its total unknown. `per_correct`
//! divides that total by the number correct when all grades are known and at
//! least one answer was correct.
//!
//! Within each runtime, model and effort group,
//! `shared_cases` counts keys present in every variant, even with missing data
//! (`null` for a single variant). With two variants, `both_correct` repeats the
//! cost calculation on shared keys with two correct final grades.

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{self, BufRead};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    case: String,
    variant: String,
    attempt: Attempt,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attempt {
    runtime: String,
    model: Option<String>,
    effort: Option<String>,
    correct: Option<bool>,
    turns: Option<u64>,
    tool_calls: Option<u64>,
    shell_commands: Option<u64>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    elapsed_ms: Option<u64>,
}

fn costs<'a>(attempts: impl Iterator<Item = &'a Attempt>) -> Result<Value> {
    let attempts: Vec<_> = attempts.collect();
    let correct = attempts.iter().filter(|a| a.correct == Some(true)).count();
    let incorrect = attempts.iter().filter(|a| a.correct == Some(false)).count();
    let unknown = attempts.len() - correct - incorrect;
    let metric = |read: fn(&Attempt) -> Option<u64>, seconds: bool| -> Result<Value> {
        let mut missing = 0_usize;
        let mut sum = 0_u64;
        for attempt in &attempts {
            if let Some(n) = read(attempt) {
                sum = sum.checked_add(n).context("counter total overflow")?;
            } else {
                missing += 1;
            }
        }
        let total = match missing {
            0 if seconds => json!(sum as f64 / 1000.0),
            0 => json!(sum),
            _ => Value::Null,
        };
        let per_correct = total
            .as_f64()
            .filter(|_| unknown == 0 && correct > 0)
            .map(|n| n / correct as f64);
        Ok(json!({"missing": missing, "total": total, "per_correct": per_correct}))
    };
    let count = |read| metric(read, false);
    Ok(json!({
        "attempts": attempts.len(), "correct": correct, "incorrect": incorrect, "unknown": unknown,
        "turns": count(|a| a.turns)?,
        "tool_calls": count(|a| a.tool_calls)?,
        "shell_commands": count(|a| a.shell_commands)?,
        "input_tokens": count(|a| a.input_tokens)?,
        "output_tokens": count(|a| a.output_tokens)?,
        "seconds": metric(|a| a.elapsed_ms, true)?,
    }))
}

fn report(input: impl BufRead) -> Result<Vec<Value>> {
    let mut runs = BTreeMap::<_, BTreeMap<_, BTreeMap<_, Attempt>>>::new();
    for (i, line) in input.lines().enumerate() {
        let n = i + 1;
        let row: Observation = serde_json::from_str(&line?).with_context(|| format!("line {n}"))?;
        ensure!(
            !row.case.trim().is_empty() && !row.variant.trim().is_empty(),
            "line {n}: expected case and variant"
        );
        let attempt = row.attempt;
        ensure!(
            !attempt.runtime.trim().is_empty(),
            "line {n}: expected runtime"
        );
        let group = (
            attempt.runtime.clone(),
            attempt.model.clone(),
            attempt.effort.clone(),
        );
        let previous = runs
            .entry(group)
            .or_default()
            .entry(row.variant)
            .or_default()
            .insert(row.case, attempt);
        ensure!(
            previous.is_none(),
            "line {n}: duplicate case in group, give each replicate its own key"
        );
    }
    ensure!(!runs.is_empty(), "supply attempts on stdin");
    let mut rows = Vec::new();
    for ((runtime, model, effort), variants) in runs {
        let shared = (variants.len() > 1).then(|| {
            variants
                .values()
                .next()
                .unwrap()
                .keys()
                .filter(|key| variants.values().skip(1).all(|v| v.contains_key(*key)))
                .count()
        });
        for (variant, cases) in &variants {
            let mut row = json!({
                "type": "cost", "variant": variant, "runtime": runtime, "model": model, "effort": effort,
                "shared_cases": shared, "all": costs(cases.values())?,
            });
            if variants.len() == 2 {
                let paired = cases
                    .iter()
                    .filter(|(case, _)| {
                        variants
                            .values()
                            .all(|v| v.get(*case).is_some_and(|a| a.correct == Some(true)))
                    })
                    .map(|(_, attempt)| attempt);
                row["both_correct"] = costs(paired)?;
            }
            rows.push(row);
        }
    }
    Ok(rows)
}

fn main() -> Result<()> {
    for row in report(io::stdin().lock())? {
        println!("{row}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paired_costs_use_only_shared_runs_with_two_correct_grades() {
        let rows = report(br#"{"case":"1","variant":"a","attempt":{"runtime":"r","correct":true,"turns":2,"tool_calls":1,"shell_commands":3,"input_tokens":200,"output_tokens":50,"elapsed_ms":1250}}
{"case":"2","variant":"a","attempt":{"runtime":"r","correct":false,"turns":4,"elapsed_ms":8000}}
{"case":"3","variant":"a","attempt":{"runtime":"r","correct":true,"turns":1,"elapsed_ms":250}}
{"case":"2","variant":"b","attempt":{"runtime":"r","correct":true,"turns":8}}
{"case":"1","variant":"b","attempt":{"runtime":"r","correct":true,"turns":5}}
"#.as_slice()).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["shared_cases"], 2);
        assert_eq!(rows[1]["shared_cases"], 2);
        let all = &rows[0]["all"];
        assert_eq!(all["attempts"], 3);
        assert_eq!(all["correct"], 2);
        assert_eq!(all["incorrect"], 1);
        assert_eq!(
            all["turns"],
            json!({"missing":0,"total":7,"per_correct":3.5})
        );
        assert_eq!(all["seconds"]["per_correct"], 4.75);
        assert_eq!(
            all["input_tokens"],
            json!({"missing":2,"total":null,"per_correct":null})
        );
        let paired = &rows[0]["both_correct"];
        assert_eq!(paired["attempts"], 1);
        assert_eq!(paired["turns"]["total"], 2);
        assert_eq!(paired["tool_calls"]["total"], 1);
        assert_eq!(paired["shell_commands"]["total"], 3);
        assert_eq!(paired["input_tokens"]["total"], 200);
        assert_eq!(paired["output_tokens"]["total"], 50);
        assert_eq!(rows[1]["both_correct"]["turns"]["total"], 5);
        assert_eq!(rows[1]["both_correct"]["input_tokens"]["missing"], 1);
    }

    #[test]
    fn equal_counts_can_hide_disjoint_cases() {
        let rows = report(
            br#"{"case":"1","variant":"a","attempt":{"runtime":"r","correct":true}}
{"case":"2","variant":"b","attempt":{"runtime":"r","correct":true}}
"#
            .as_slice(),
        )
        .unwrap();
        for row in rows {
            assert_eq!(row["shared_cases"], 0);
            assert_eq!(row["both_correct"]["attempts"], 0);
        }
    }

    #[test]
    fn unknown_grades_and_zero_correct_have_no_cost_per_correct_answer() {
        let rows = report(br#"{"case":"1","variant":"a","attempt":{"runtime":"r","model":"x","correct":false,"turns":0}}
{"case":"1","variant":"a","attempt":{"runtime":"r","model":"y","correct":true,"turns":1}}
{"case":"2","variant":"a","attempt":{"runtime":"r","model":"y","correct":null,"turns":2}}
{"case":"1","variant":"a","attempt":{"runtime":"r","model":"y","effort":"high","correct":true}}
{"case":"1","variant":"a","attempt":{"runtime":"s","model":"y","correct":true}}
"#.as_slice()).unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].get("shared_cases"), Some(&Value::Null));
        assert_eq!(
            rows[0]["all"]["turns"],
            json!({"missing":0,"total":0,"per_correct":null})
        );
        assert_eq!(rows[1]["all"]["unknown"], 1);
        assert_eq!(
            rows[1]["all"]["turns"],
            json!({"missing":0,"total":3,"per_correct":null})
        );
    }

    #[test]
    fn bad_observations_cannot_silently_change_the_totals() {
        let first = r#"{"case":"1","variant":"a","attempt":{"runtime":"r","turns":1}}"#;
        for next in [
            first,
            r#"{"case":"2","variant":"a","attempt":{"runtime":"r","turns":18446744073709551615}}"#,
            r#"{"case":"2","variant":"a","attempt":{"runtime":"r","turns":-1}}"#,
            r#"{"case":"2","variant":"a","attempt":{"runtime":"r","turn":1}}"#,
            r#"{"case":"2","variant":"a"}"#,
        ] {
            assert!(
                report(format!("{first}\n{next}").as_bytes()).is_err(),
                "{next}"
            );
        }
    }
}
