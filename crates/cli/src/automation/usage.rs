//! What Claude Code says a run used: the `modelUsage` of its `result`
//! event, as the `usage` list of the run record.
//!
//! A number that is missing or wrong is left out and never read as 0. The
//! cost is Claude Code's own estimate from list prices.

use std::collections::BTreeMap;

use crystalline_core::automation::{Billing, ModelUsage, clean_model};
use serde_json::Value;

/// The login variables that win over the subscription token. Each means that
/// every call is paid.
const PAID_LOGINS: &[&str] = &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"];

/// The switches for a cloud provider, which win over every other login. `0`
/// and `false` mean off.
const CLOUD_SWITCHES: &[&str] = &[
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_MANTLE",
];

/// The variable that holds the token of a subscription.
const SUBSCRIPTION_LOGIN: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// What a `result` event says the run used, one entry per model, sorted by
/// model and without `billing`. Empty when it says nothing usable.
pub(super) fn of_result(event: &Value) -> Vec<ModelUsage> {
    let mut models: BTreeMap<String, ModelUsage> = BTreeMap::new();
    for (key, entry) in event["modelUsage"].as_object().into_iter().flatten() {
        let Some(usage) = of_model(key, entry) else {
            continue;
        };
        match models.get_mut(&usage.model) {
            Some(sum) => add(sum, &usage),
            None => {
                models.insert(usage.model.clone(), usage);
            }
        }
    }
    models.into_values().collect()
}

/// One entry of `modelUsage`, or `None` when no number in it is above 0.
fn of_model(key: &str, entry: &Value) -> Option<ModelUsage> {
    let name = entry["canonicalModel"]
        .as_str()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| key.strip_suffix("[1m]").unwrap_or(key));
    let usage = ModelUsage {
        model: clean_model(name),
        input: entry["inputTokens"].as_u64(),
        output: entry["outputTokens"].as_u64(),
        cache_read: entry["cacheReadInputTokens"].as_u64(),
        cache_write: entry["cacheCreationInputTokens"].as_u64(),
        cost_microusd: cost_microusd(entry),
        billing: None,
    };
    let numbers = [
        usage.input,
        usage.output,
        usage.cache_read,
        usage.cache_write,
        usage.cost_microusd,
    ];
    numbers
        .iter()
        .any(|n| n.is_some_and(|n| n > 0))
        .then_some(usage)
}

/// The cost in millionths of a US dollar. A cost of 0 means that Claude Code
/// knows no price, and so does `costBasis: "unknown"`. A cost that rounds to
/// 0 is no cost either.
fn cost_microusd(entry: &Value) -> Option<u64> {
    if entry["costBasis"] == "unknown" {
        return None;
    }
    entry["costUSD"]
        .as_f64()
        .filter(|usd| usd.is_finite())
        // A negative cost becomes 0 here and goes with it.
        .map(|usd| (usd * 1e6).round() as u64)
        .filter(|microusd| *microusd > 0)
}

/// Add `more` to `sum`. A number that one of the two does not know stays
/// unknown, since half a sum would look like the whole one.
fn add(sum: &mut ModelUsage, more: &ModelUsage) {
    let both = |a: Option<u64>, b: Option<u64>| Some(a?.saturating_add(b?));
    sum.input = both(sum.input, more.input);
    sum.output = both(sum.output, more.output);
    sum.cache_read = both(sum.cache_read, more.cache_read);
    sum.cache_write = both(sum.cache_write, more.cache_write);
    sum.cost_microusd = both(sum.cost_microusd, more.cost_microusd);
}

/// How the run is paid, by the login variables Claude Code reads, in its
/// order: a cloud provider, a token or key that pays per call, then the
/// subscription token. `None` when no variable is set, because a login made
/// with `/login` does not show which kind it is. An empty variable is not
/// set. The values are only looked at, never kept or shown.
pub(super) fn billing(var: impl Fn(&str) -> Option<String>) -> Option<Billing> {
    let set = |name: &&str| var(name).is_some_and(|value| !value.is_empty());
    let on = |name: &&str| {
        var(name).is_some_and(|value| {
            !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
        })
    };
    if CLOUD_SWITCHES.iter().any(on) || PAID_LOGINS.iter().any(set) {
        Some(Billing::Api)
    } else if set(&SUBSCRIPTION_LOGIN) {
        Some(Billing::Plan)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// What a `result` event with this `modelUsage` gives, as it is sent.
    fn read(model_usage: Value) -> Value {
        json!(of_result(
            &json!({ "type": "result", "modelUsage": model_usage })
        ))
    }

    #[test]
    fn one_model_is_read_field_by_field() {
        assert_eq!(
            read(json!({ "claude-haiku-4-5-20251001": {
                "inputTokens": 570, "outputTokens": 707, "cacheReadInputTokens": 74642,
                "cacheCreationInputTokens": 11703, "costUSD": 0.0349752,
            } })),
            json!([{
                "model": "claude-haiku-4-5-20251001", "input": 570, "output": 707,
                "cache_read": 74642, "cache_write": 11703, "cost_microusd": 34975,
            }])
        );
    }

    #[test]
    fn two_models_are_two_entries() {
        assert_eq!(
            read(json!({
                "claude-sonnet-5-6": { "inputTokens": 2 },
                "claude-haiku-5-5": { "inputTokens": 1 },
            })),
            json!([
                { "model": "claude-haiku-5-5", "input": 1 },
                { "model": "claude-sonnet-5-6", "input": 2 },
            ])
        );
    }

    #[test]
    fn the_canonical_name_wins_and_same_names_add_up() {
        assert_eq!(
            read(json!({
                "claude-opus-5-6[1m]": { "inputTokens": 100 },
                "claude-opus-5-6": { "inputTokens": 20, "canonicalModel": "claude-opus-5-6" },
            })),
            json!([{ "model": "claude-opus-5-6", "input": 120 }])
        );
        assert_eq!(
            read(json!({ "my-alias": { "inputTokens": 1, "canonicalModel": "claude-opus-5-6" } })),
            json!([{ "model": "claude-opus-5-6", "input": 1 }])
        );
    }

    /// Half a sum would look like the whole one.
    #[test]
    fn a_sum_with_an_unknown_part_is_unknown() {
        assert_eq!(
            read(json!({
                "m[1m]": { "inputTokens": 100, "costUSD": 0.5 },
                "m": { "inputTokens": 20, "costUSD": 0.1, "costBasis": "unknown" },
            })),
            json!([{ "model": "m", "input": 120 }])
        );
    }

    #[test]
    fn a_broken_number_is_left_out() {
        assert_eq!(
            read(json!({ "m": {
                "inputTokens": -1, "outputTokens": "7", "cacheReadInputTokens": 1.5,
                "costUSD": -0.1, "cacheCreationInputTokens": 9,
            } })),
            json!([{ "model": "m", "cache_write": 9 }])
        );
    }

    #[test]
    fn an_unknown_or_zero_cost_is_no_cost() {
        for cost in [
            json!({ "inputTokens": 5, "costUSD": 0.5, "costBasis": "unknown" }),
            json!({ "inputTokens": 5, "costUSD": 0 }),
            // Below half a millionth of a dollar.
            json!({ "inputTokens": 5, "costUSD": 0.000_000_4 }),
        ] {
            assert_eq!(
                read(json!({ "m": cost })),
                json!([{ "model": "m", "input": 5 }]),
                "{cost}"
            );
        }
    }

    #[test]
    fn zeros_or_nothing_is_no_usage() {
        let zeros = json!({ "m": {
            "inputTokens": 0, "outputTokens": 0, "cacheReadInputTokens": 0,
            "cacheCreationInputTokens": 0, "costUSD": 0,
        } });
        for nothing in [zeros, json!({}), Value::Null] {
            assert_eq!(read(nothing.clone()), json!([]), "{nothing}");
        }
        assert_eq!(of_result(&json!({ "type": "result" })), []);
    }

    #[test]
    fn billing_follows_the_order_of_logins() {
        let with = |set: &[(&str, &str)]| {
            billing(|n| {
                set.iter()
                    .find(|(k, _)| *k == n)
                    .map(|(_, v)| v.to_string())
            })
        };
        assert_eq!(
            with(&[("CLAUDE_CODE_OAUTH_TOKEN", "t")]),
            Some(Billing::Plan)
        );
        assert_eq!(
            with(&[("CLAUDE_CODE_OAUTH_TOKEN", "t"), ("ANTHROPIC_API_KEY", "")]),
            Some(Billing::Plan)
        );
        for other in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "CLAUDE_CODE_USE_FOUNDRY",
            "CLAUDE_CODE_USE_ANTHROPIC_AWS",
            "CLAUDE_CODE_USE_MANTLE",
        ] {
            assert_eq!(
                with(&[("CLAUDE_CODE_OAUTH_TOKEN", "t"), (other, "1")]),
                Some(Billing::Api),
                "{other}"
            );
            assert_eq!(with(&[(other, "1")]), Some(Billing::Api), "{other}");
        }
        for off in ["0", "false"] {
            assert_eq!(
                with(&[
                    ("CLAUDE_CODE_OAUTH_TOKEN", "t"),
                    ("CLAUDE_CODE_USE_BEDROCK", off)
                ]),
                Some(Billing::Plan),
                "{off}"
            );
        }
        assert_eq!(with(&[]), None);
    }
}
