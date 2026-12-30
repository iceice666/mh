//! What a model call costs. The prices come from the model list of a gateway or from
//! the settings, in US dollars for a million tokens.

use std::time::{SystemTime, UNIX_EPOCH};

use contract_llm::{Cost, Usage};
use serde::Deserialize;
use serde_json::Value;

const MILLION: f64 = 1_000_000.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Price {
    base: Rates,
    /// Other rates for a call with more input tokens than `above`. The last one that
    /// fits is used.
    steps: Vec<(u64, Rates)>,
    /// Times of the week in which the whole call costs more.
    multipliers: Vec<Multiplier>,
}

/// The price of each kind of token. Tokens of a cache cost like input when the list
/// names no price for them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rates {
    pub input: f64,
    pub output: f64,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
struct Multiplier {
    when: Value,
    factor: f64,
}

impl From<Rates> for Price {
    fn from(base: Rates) -> Self {
        Self {
            base,
            steps: Vec::new(),
            multipliers: Vec::new(),
        }
    }
}

/// The price of writing to a cache is a number, or one number for each lifetime. A call
/// of mh asks for no lifetime, so it gets the shortest one, which is the cheapest.
fn cache_write(write: &Value) -> Option<f64> {
    match write {
        Value::Object(lifetimes) => {
            let prices = lifetimes.values().filter_map(Value::as_f64);
            prices.min_by(f64::total_cmp)
        }
        other => other.as_f64(),
    }
}

impl Price {
    /// Reads the `cost` of an entry of a model list. `None` when it names no price for
    /// text.
    pub fn parse(cost: &Value) -> Option<Self> {
        let (input, output) = (&cost["text"]["input"], &cost["text"]["output"]);
        let rates = |input: &Value, output: &Value| {
            Some(Rates {
                input: input["price"].as_f64()?,
                output: output["price"].as_f64()?,
                cache_read: input["cache"]["read"].as_f64(),
                cache_write: cache_write(&input["cache"]["write"]),
            })
        };
        let base = rates(input, output)?;

        // Input and output have a list each. The entries with the same limit belong
        // together, and a side without an entry keeps its rate from before.
        let limit = |entry: &Value| entry["when"]["context"]["gt"].as_u64();
        let of = |side: &Value| -> Vec<Value> {
            side["overrides"].as_array().cloned().unwrap_or_default()
        };
        let (inputs, outputs) = (of(input), of(output));
        let mut limits: Vec<u64> = inputs.iter().chain(&outputs).filter_map(limit).collect();
        limits.sort_unstable();
        limits.dedup();
        let mut steps: Vec<(u64, Rates)> = Vec::new();
        for above in limits {
            let mut step = steps.last().map_or(base, |(_, rates)| *rates);
            if let Some(entry) = inputs.iter().find(|e| limit(e) == Some(above)) {
                step.input = entry["price"].as_f64().unwrap_or(step.input);
                step.cache_read = entry["cache"]["read"].as_f64().or(step.cache_read);
                step.cache_write = cache_write(&entry["cache"]["write"]).or(step.cache_write);
            }
            if let Some(entry) = outputs.iter().find(|e| limit(e) == Some(above)) {
                step.output = entry["price"].as_f64().unwrap_or(step.output);
            }
            steps.push((above, step));
        }
        let multipliers = cost["multipliers"].as_array().into_iter().flatten();
        let multipliers = multipliers.map(|entry| Multiplier {
            when: entry["when"].clone(),
            // A factor that cannot be read makes the cost unknown, see `cost`.
            factor: entry["factor"].as_f64().unwrap_or(f64::NAN),
        });
        Some(Self {
            base,
            steps,
            multipliers: multipliers.collect(),
        })
    }

    /// The cost of a call at this time. `None` when the list has a condition that this
    /// version does not understand: no number is better than a wrong one.
    pub fn cost(&self, usage: &Usage, at: SystemTime) -> Option<Cost> {
        let fits = |(above, _): &&(u64, Rates)| usage.input > *above;
        let rates = self.steps.iter().rfind(fits).map_or(self.base, |s| s.1);
        // `input` counts the tokens of the cache too.
        let fresh = usage
            .input
            .saturating_sub(usage.cache_read + usage.cache_write);
        let mut usd = fresh as f64 * rates.input
            + usage.cache_read as f64 * rates.cache_read.unwrap_or(rates.input)
            + usage.cache_write as f64 * rates.cache_write.unwrap_or(rates.input)
            + usage.output as f64 * rates.output;
        let since = at.duration_since(UNIX_EPOCH).ok()?.as_secs();
        for multiplier in &self.multipliers {
            if holds(&multiplier.when, since)? {
                usd *= multiplier.factor;
            }
        }
        let usd = usd / MILLION;
        usd.is_finite().then_some(Cost { usd })
    }
}

const DAYS: [&str; 7] = ["thu", "fri", "sat", "sun", "mon", "tue", "wed"];

/// Whether a condition of a multiplier holds at a time, in seconds since 1970. All parts
/// of a condition have to hold. `None` for a part that is not known.
fn holds(when: &Value, since: u64) -> Option<bool> {
    let minutes_of_day = (since % 86_400) / 60;
    // The first day of 1970 was a Thursday.
    let day = DAYS[((since / 86_400) % 7) as usize];
    let minutes = |text: &Value| {
        let (hours, minutes) = text.as_str()?.split_once(':')?;
        Some(hours.parse::<u64>().ok()? * 60 + minutes.parse::<u64>().ok()?)
    };
    let mut all = true;
    for (key, value) in when.as_object()? {
        all &= match key.as_str() {
            "utc_days" => {
                let days = value.as_object().filter(|days| days.len() == 1)?;
                days.get("in")?.as_array()?.iter().any(|d| d == day)
            }
            "utc_hours" => {
                let mut within = true;
                for (bound, time) in value.as_object()? {
                    let time = minutes(time)?;
                    within &= match bound.as_str() {
                        "gte" => minutes_of_day >= time,
                        "gt" => minutes_of_day > time,
                        "lte" => minutes_of_day <= time,
                        "lt" => minutes_of_day < time,
                        _ => return None,
                    };
                }
                within
            }
            "all" => {
                let mut every = true;
                for part in value.as_array()? {
                    every &= holds(part, since)?;
                }
                every
            }
            "any" => {
                let mut some = false;
                for part in value.as_array()? {
                    some |= holds(part, since)?;
                }
                some
            }
            _ => return None,
        };
    }
    Some(all)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;

    use super::*;

    fn usage(input: u64, output: u64, cache_read: u64, cache_write: u64) -> Usage {
        Usage {
            input,
            output,
            cache_read,
            cache_write,
            cost: None,
        }
    }

    /// 2026-12-30 is a Wednesday.
    fn wednesday(hour: u64, minute: u64) -> SystemTime {
        let days = 20_817;
        UNIX_EPOCH + Duration::from_secs(days * 86_400 + hour * 3600 + minute * 60)
    }

    /// Without the last digits, which depend on the order of the sums.
    fn round(usd: f64) -> f64 {
        (usd * 1e9).round() / 1e9
    }

    fn usd(price: &Price, usage: Usage, at: SystemTime) -> f64 {
        round(price.cost(&usage, at).unwrap().usd)
    }

    #[test]
    fn the_price_of_a_list_is_per_million_tokens() {
        let price = Price::parse(&json!({"text": {
            "input": {"price": 0.2, "cache": {"read": 0.02, "write": {"30m": 0.25, "12h": 0.5}},
                "overrides": [{"when": {"context": {"gt": 272000}}, "price": 0.4,
                    "cache": {"read": 0.04, "write": {"30m": 0.5, "12h": 1}}}]},
            "output": {"price": 1.2, "overrides": [{"when": {"context": {"gt": 272000}}, "price": 1.8}]},
        }}))
        .unwrap();
        let noon = wednesday(12, 0);
        assert_eq!(usd(&price, usage(1_000_000, 0, 0, 0), noon), 0.4);
        assert_eq!(usd(&price, usage(100_000, 0, 0, 0), noon), 0.02);
        assert_eq!(usd(&price, usage(0, 100_000, 0, 0), noon), 0.12);
        // 50,000 fresh, 40,000 from the cache and 10,000 into it.
        let mixed = 0.05 * 0.2 + 0.04 * 0.02 + 0.01 * 0.25;
        assert_eq!(
            usd(&price, usage(100_000, 0, 40_000, 10_000), noon),
            round(mixed)
        );
        // Over the limit, also the output costs more.
        let long = 0.3 * 0.4 + 0.1 * 1.8;
        assert_eq!(
            usd(&price, usage(300_000, 100_000, 0, 0), noon),
            round(long)
        );
        assert_eq!(
            Price::parse(&json!({"audio": {"input": {"price": 1}}})),
            None
        );
    }

    #[test]
    fn a_price_without_a_cache_counts_those_tokens_as_input() {
        let price = Price::from(Rates {
            input: 3.0,
            output: 15.0,
            ..Rates::default()
        });
        assert_eq!(
            usd(
                &price,
                usage(1_000_000, 0, 600_000, 100_000),
                wednesday(0, 0)
            ),
            3.0
        );
    }

    #[test]
    fn some_hours_cost_more() {
        let cost = json!({
            "text": {"input": {"price": 1.0}, "output": {"price": 1.0}},
            "multipliers": [{"factor": 2, "when": {
                "utc_days": {"in": ["mon", "tue", "wed", "thu", "fri"]},
                "any": [
                    {"all": [{"utc_hours": {"gte": "01:00"}}, {"utc_hours": {"lt": "04:00"}}]},
                    {"all": [{"utc_hours": {"gte": "06:00"}}, {"utc_hours": {"lt": "10:00"}}]},
                ],
            }}],
        });
        let price = Price::parse(&cost).unwrap();
        let call = usage(1_000_000, 0, 0, 0);
        for (hour, minute, expected) in [
            (0, 59, 1.0),
            (1, 0, 2.0),
            (3, 59, 2.0),
            (4, 0, 1.0),
            (6, 0, 2.0),
            (10, 0, 1.0),
        ] {
            assert_eq!(
                usd(&price, call, wednesday(hour, minute)),
                expected,
                "{hour}:{minute}"
            );
        }
        // Three days later it is a Saturday.
        let saturday = wednesday(2, 0) + Duration::from_secs(3 * 86_400);
        assert_eq!(usd(&price, call, saturday), 1.0);

        // A condition that nobody here knows: no number.
        let mut odd = cost;
        odd["multipliers"][0]["when"]["moon"] = json!("full");
        let price = Price::parse(&odd).unwrap();
        assert_eq!(price.cost(&call, wednesday(2, 0)), None);
    }
}
