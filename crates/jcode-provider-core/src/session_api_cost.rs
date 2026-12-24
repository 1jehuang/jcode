//! Display-only API cost. Snapshots replace one another, they are not deltas.
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Known metered API charges for one session. Do not include OAuth equivalents.
/// Absence means no price is known, not a zero charge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionApiCost {
    /// Billionths of a USD, encoded losslessly for JavaScript consumers.
    #[serde(serialize_with = "write_nanos", deserialize_with = "read_nanos")]
    pub nanos: u64,
    /// Additional responses could not be priced or attributed.
    #[serde(default)]
    pub partial: bool,
}

fn write_nanos<S: Serializer>(nanos: &u64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(nanos)
}

fn read_nanos<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let value = String::deserialize(deserializer)?;
    match value.parse::<u64>() {
        Ok(nanos) if nanos.to_string() == value => Ok(nanos),
        _ => Err(serde::de::Error::custom("expected canonical decimal u64")),
    }
}

/// Invalid optional metadata must never prevent delivery of a turn or receipt.
pub fn deserialize_session_api_cost<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<SessionApiCost>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    if !value.is_object() {
        return Ok(None);
    }
    match serde_json::from_value(value) {
        Ok(cost) => Ok(Some(cost)),
        // A malformed display snapshot means unknown cost, not a free turn.
        Err(_) => Ok(None),
    }
}

/// Keep receipt arithmetic exact. Do not saturate out-of-range amounts or
/// round a positive price down to a free call.
pub fn usd_nanos(usd: f64) -> Option<u64> {
    let nanos = (usd * 1_000_000_000.0).round();
    (usd == 0.0 || (1.0..u64::MAX as f64).contains(&nanos)).then_some(nanos as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[derive(Deserialize)]
    struct Frame {
        #[serde(default, deserialize_with = "deserialize_session_api_cost")]
        session_api_cost: Option<SessionApiCost>,
        seq: u64,
    }

    fn read(cost: Value) -> Option<SessionApiCost> {
        let frame: Frame =
            serde_json::from_value(json!({"session_api_cost":cost,"seq":2})).unwrap();
        assert_eq!(frame.seq, 2);
        frame.session_api_cost
    }

    #[test]
    fn session_api_cost_round_trips_canonical_nanos_without_precision_loss() {
        for nanos in [0, 12345678, u64::MAX] {
            let cost = read(json!({"nanos":nanos.to_string()})).unwrap();
            assert_eq!(
                cost,
                SessionApiCost {
                    nanos,
                    partial: false
                }
            );
            assert_eq!(
                serde_json::to_value(cost).unwrap(),
                json!({"nanos":nanos.to_string(),"partial":false})
            );
        }
        assert!(read(json!({"nanos":"1","partial":true})).unwrap().partial);
    }

    #[test]
    fn session_api_cost_malformed_metadata_cannot_break_a_turn() {
        for invalid in [
            json!(null),
            json!(false),
            json!(["2", false]),
            json!({}),
            json!({"nanos":2}),
            json!({"nanos":"+1"}),
            json!({"nanos":"01"}),
            json!({"nanos":"-1"}),
            json!({"nanos":"18446744073709551616"}),
            json!({"nanos":"2","partial":1}),
        ] {
            assert!(read(invalid).is_none());
        }
    }
}
