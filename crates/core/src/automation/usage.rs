//! What a run used, one entry per model: the `usage` list of a run record.
//!
//! A runner reports it and the server only carries it. The list is read
//! field by field, so a value that is wrong is left out and the run is still
//! recorded. The model id is free text of the runner's and is cleaned as it
//! is read, because an AWS address holds an account number.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// The most entries a run record keeps; the ones after them are left out.
pub const USAGE_MAX_ENTRIES: usize = 20;

/// The most characters a model id may have; a longer one is [`OTHER_MODEL`].
pub const MODEL_MAX_CHARS: usize = 128;

/// The model id that stands for one that may not be kept as it is.
pub const OTHER_MODEL: &str = "other";

/// How the cost of a run is paid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Billing {
    /// Paid per call.
    Api,
    /// The list price of a run on a subscription: nobody pays it.
    Plan,
}

impl Billing {
    /// The wire word, as serde writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Billing::Api => "api",
            Billing::Plan => "plan",
        }
    }
}

/// What a run used of one model. A number that is absent is not known,
/// which is not the same as 0.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelUsage {
    /// The model id, cleaned ([`clean_model`]).
    pub model: String,
    /// Input tokens without the cached ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    /// Output tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
    /// Tokens read from the cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<u64>,
    /// Tokens written to the cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<u64>,
    /// The cost in millionths of a US dollar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_microusd: Option<u64>,
    /// How the cost is paid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing: Option<Billing>,
}

/// Read a `usage` list as a runner sent it: the entries that can be kept,
/// and the name of every field that was left out (`usage[0].input`), never
/// its value. Null is an empty list.
pub fn read_usage(value: &Value) -> (Vec<ModelUsage>, Vec<String>) {
    let entries = match value {
        Value::Null => return (Vec::new(), Vec::new()),
        Value::Array(entries) => entries,
        _ => return (Vec::new(), vec!["usage".to_string()]),
    };
    let mut dropped = Vec::new();
    let mut usage = Vec::new();
    for (i, entry) in entries.iter().take(USAGE_MAX_ENTRIES).enumerate() {
        let Some(entry) = entry.as_object() else {
            dropped.push(format!("usage[{i}]"));
            continue;
        };
        let Some(model) = entry.get("model").and_then(Value::as_str) else {
            dropped.push(format!("usage[{i}].model"));
            continue;
        };
        let mut number = |field: &str| match entry.get(field) {
            None | Some(Value::Null) => None,
            Some(value) => {
                let number = value.as_u64();
                if number.is_none() {
                    dropped.push(format!("usage[{i}].{field}"));
                }
                number
            }
        };
        let input = number("input");
        let output = number("output");
        let cache_read = number("cache_read");
        let cache_write = number("cache_write");
        let cost_microusd = number("cost_microusd");
        let billing = match entry.get("billing") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let billing = Billing::deserialize(value).ok();
                if billing.is_none() {
                    dropped.push(format!("usage[{i}].billing"));
                }
                billing
            }
        };
        usage.push(ModelUsage {
            model: clean_model(model),
            input,
            output,
            cache_read,
            cache_write,
            cost_microusd,
            billing,
        });
    }
    if entries.len() > USAGE_MAX_ENTRIES {
        dropped.push(format!("usage[{USAGE_MAX_ENTRIES}..]"));
    }
    (usage, dropped)
}

/// The model id as it may be stored and shown: ASCII letters, digits and
/// `.`, `_`, `:`, `-`, at most [`MODEL_MAX_CHARS`] of them. Anything else is
/// [`OTHER_MODEL`], and so is every id that may name an AWS account: an AWS
/// address (`arn:` at the start or after a sign) and a run of exactly 12
/// digits.
pub fn clean_model(raw: &str) -> String {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-');
    let clean = !raw.is_empty()
        && raw.len() <= MODEL_MAX_CHARS
        && raw.chars().all(allowed)
        && !has_aws_address(raw)
        && !has_account_number(raw);
    if clean { raw } else { OTHER_MODEL }.to_string()
}

/// Whether an AWS address starts in `raw`: `arn:` in any case, not as the
/// end of a word like `learn:`.
pub fn has_aws_address(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower
        .match_indices("arn:")
        .any(|(at, _)| !lower[..at].ends_with(|c: char| c.is_ascii_alphanumeric()))
}

/// The digits of an AWS account number.
pub const ACCOUNT_NUMBER_DIGITS: usize = 12;

/// The length of every run of digits in `raw`, and 0 between two signs that
/// are no digits.
pub fn digit_runs(raw: &str) -> impl Iterator<Item = usize> + '_ {
    raw.split(|c: char| !c.is_ascii_digit()).map(str::len)
}

/// An AWS account number: a run of exactly [`ACCOUNT_NUMBER_DIGITS`] digits.
fn has_account_number(raw: &str) -> bool {
    digit_runs(raw).any(|digits| digits == ACCOUNT_NUMBER_DIGITS)
}

/// `RunReport.usage` as serde reads it: [`read_usage`], which never fails.
pub(super) fn lenient<'de, D: Deserializer<'de>>(from: D) -> Result<Vec<ModelUsage>, D::Error> {
    Ok(read_usage(&Value::deserialize(from)?).0)
}

#[cfg(test)]
mod tests {
    use super::super::{RunOutcome, RunReport};
    use super::*;
    use serde_json::json;

    /// The report a runner sends, with `usage` when it sends one.
    fn report(usage: Option<Value>) -> RunReport {
        let mut sent = json!({
            "started_at": "", "outcome": "done", "done": 2, "summary": "ok",
        });
        if let Some(usage) = usage {
            sent["usage"] = usage;
        }
        let read: RunReport = serde_json::from_value(sent).expect("the report parses");
        assert_eq!((read.outcome, read.done), (RunOutcome::Done, 2));
        read
    }

    /// An entry that names only its model.
    fn bare(model: &str) -> ModelUsage {
        ModelUsage {
            model: model.to_string(),
            input: None,
            output: None,
            cache_read: None,
            cache_write: None,
            cost_microusd: None,
            billing: None,
        }
    }

    #[test]
    fn a_report_without_usage_and_with_null_has_none_and_writes_none() {
        for usage in [None, Some(Value::Null), Some(json!([]))] {
            let read = report(usage.clone());
            assert_eq!(read.usage, [], "{usage:?}");
            let written = serde_json::to_value(&read).unwrap();
            assert!(written.get("usage").is_none(), "{written}");
        }
        assert_eq!(read_usage(&Value::Null), (vec![], vec![]));
    }

    #[test]
    fn a_full_entry_reads_and_round_trips() {
        let sent = json!([
            { "model": "us.anthropic.claude-sonnet-5-6", "input": 300, "output": 0,
              "cache_read": 600, "cache_write": 100, "cost_microusd": 12346, "billing": "api" },
            { "model": "claude-haiku-5-5", "input": u64::MAX, "billing": "plan" },
        ]);
        let full = ModelUsage {
            input: Some(300),
            output: Some(0),
            cache_read: Some(600),
            cache_write: Some(100),
            cost_microusd: Some(12346),
            billing: Some(Billing::Api),
            ..bare("us.anthropic.claude-sonnet-5-6")
        };
        let part = ModelUsage {
            input: Some(u64::MAX),
            billing: Some(Billing::Plan),
            ..bare("claude-haiku-5-5")
        };
        assert_eq!(
            read_usage(&sent),
            (vec![full.clone(), part.clone()], vec![])
        );
        let read = report(Some(sent.clone()));
        assert_eq!(read.usage, [full, part]);
        let written = serde_json::to_value(&read).unwrap();
        assert_eq!(written["usage"], sent);
        assert_eq!(
            serde_json::from_value::<RunReport>(written).unwrap(),
            read,
            "what is written reads the same"
        );
        for billing in [Billing::Api, Billing::Plan] {
            assert_eq!(json!(billing), billing.as_str());
        }
    }

    #[test]
    fn one_bad_number_drops_only_that_field() {
        let too_big: Value = serde_json::from_str("18446744073709551616").unwrap();
        for bad in [json!(-1), json!(1.5), json!("12"), too_big, json!([1])] {
            for field in [
                "input",
                "output",
                "cache_read",
                "cache_write",
                "cost_microusd",
            ] {
                let mut entry = json!({
                    "model": "m", "input": 1, "output": 2, "cache_read": 3, "cache_write": 4,
                    "cost_microusd": 5, "billing": "api",
                });
                let mut kept = entry.clone();
                entry[field] = bad.clone();
                kept.as_object_mut().unwrap().remove(field);
                let sent = json!([{ "model": "first" }, entry]);
                let (read, dropped) = read_usage(&sent);
                assert_eq!(json!(read), json!([{ "model": "first" }, kept]), "{bad}");
                assert_eq!(dropped, [format!("usage[1].{field}")], "{bad}");
                assert_eq!(report(Some(sent)).usage, read);
            }
        }
        // Null is a number the runner does not know, not a wrong one.
        let (read, dropped) = read_usage(&json!([{ "model": "m", "input": null }]));
        assert_eq!((read, dropped), (vec![bare("m")], vec![]));
    }

    #[test]
    fn a_usage_that_is_no_list_is_empty_and_named() {
        for wrong in [json!("12"), json!(12), json!(true), json!({ "model": "m" })] {
            assert_eq!(
                read_usage(&wrong),
                (vec![], vec!["usage".to_string()]),
                "{wrong}"
            );
            assert_eq!(report(Some(wrong)).usage, []);
        }
    }

    #[test]
    fn an_entry_without_a_model_is_dropped() {
        let sent = json!([
            { "input": 1 }, { "model": null, "input": 1 }, { "model": 7 }, "text",
            { "model": "m", "input": 1 },
        ]);
        let (read, dropped) = read_usage(&sent);
        assert_eq!(
            read,
            [ModelUsage {
                input: Some(1),
                ..bare("m")
            }]
        );
        assert_eq!(
            dropped,
            [
                "usage[0].model",
                "usage[1].model",
                "usage[2].model",
                "usage[3]"
            ]
        );
        assert_eq!(report(Some(sent)).usage, read);
    }

    #[test]
    fn an_unknown_billing_is_dropped() {
        for wrong in [json!("card"), json!("API"), json!(1)] {
            let sent = json!([{ "model": "m", "input": 1, "billing": wrong }]);
            let (read, dropped) = read_usage(&sent);
            assert_eq!(
                read,
                [ModelUsage {
                    input: Some(1),
                    ..bare("m")
                }]
            );
            assert_eq!(dropped, ["usage[0].billing"]);
            assert_eq!(report(Some(sent)).usage, read);
        }
    }

    #[test]
    fn more_than_twenty_entries_keep_the_first_twenty() {
        let entries = |n: usize| -> Value {
            (0..n)
                .map(|i| json!({ "model": format!("m{i}") }))
                .collect()
        };
        let (read, dropped) = read_usage(&entries(20));
        assert_eq!((read.len(), dropped.len()), (20, 0));
        let (read, dropped) = read_usage(&entries(500));
        let expected: Vec<ModelUsage> = (0..20).map(|i| bare(&format!("m{i}"))).collect();
        assert_eq!(read, expected);
        assert_eq!(dropped, ["usage[20..]"], "one name for all of them");
        assert_eq!(report(Some(entries(500))).usage, expected);
    }

    /// A newer runner may send a field this server does not know, in the
    /// report and in an entry. That is how a server from before `usage`
    /// reads a report that holds it.
    #[test]
    fn a_field_nobody_knows_is_ignored() {
        let read: RunReport = serde_json::from_value(json!({
            "started_at": "", "outcome": "done", "done": 2, "summary": "ok",
            "later": { "x": 1 }, "usage": [{ "model": "m", "later": -1 }],
        }))
        .unwrap();
        assert_eq!(read.usage, [bare("m")]);
        let (_, dropped) = read_usage(&json!([{ "model": "m", "later": -1 }]));
        assert_eq!(dropped, Vec::<String>::new());
    }

    #[test]
    fn a_model_id_that_may_name_an_account_is_other() {
        let longest = "m".repeat(MODEL_MAX_CHARS);
        for kept in [
            "us.anthropic.claude-sonnet-5-6",
            "anthropic.claude-x-v1:0",
            "my_model",
            longest.as_str(),
            // A date of 8 digits and a run of 13 or 11 are no account number.
            "claude-haiku-4-5-20251001-v1:0",
            "m-1234567890123",
            "m-12345678901",
            // `arn:` inside a word is no address.
            "learn:7b",
            "Yarn:13b",
        ] {
            assert_eq!(clean_model(kept), kept);
        }
        let too_long = "m".repeat(MODEL_MAX_CHARS + 1);
        for other in [
            "arn:aws:bedrock:eu-west-1:123456789012:inference-profile/x",
            "arn:aws:bedrock:eu-west-1:123456789012",
            "ARN:AWS:bedrock:eu-west-1:123456789012",
            "a/b",
            too_long.as_str(),
            "a b",
            "",
            "modèle",
            "123456789012.my-model",
            "aws:bedrock:eu-west-1:123456789012",
            "m-123456789012",
            "arn:x",
            "my-Arn:x",
        ] {
            assert_eq!(clean_model(other), OTHER_MODEL, "{other:?}");
        }
        let (read, dropped) = read_usage(&json!([{
            "model": "arn:aws:bedrock:eu-west-1:123456789012:inference-profile/x", "input": 1,
        }]));
        assert_eq!(
            read,
            [ModelUsage {
                input: Some(1),
                ..bare(OTHER_MODEL)
            }]
        );
        assert_eq!(
            dropped,
            Vec::<String>::new(),
            "a cleaned id is kept, not dropped"
        );
    }
}
