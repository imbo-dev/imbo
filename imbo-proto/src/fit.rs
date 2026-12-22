//! Whether a job's result fits the JSON Schema its program asked for.

use jsonschema::Validator;
use serde_json::Value;

/// `Err` says what is wrong with the schema itself. References to other
/// addresses aren't fetched and make it unusable.
pub fn schema(schema: &Value) -> Result<Validator, String> {
    jsonschema::validator_for(schema).map_err(|e| e.to_string())
}

/// What in `result` doesn't fit, at most five things, each cut short.
pub fn misfits(schema: &Validator, result: &Value) -> Vec<String> {
    schema
        .iter_errors(result)
        .take(5)
        .map(|e| {
            let at = e.instance_path().to_string();
            let at = if at.is_empty() { "(top level)" } else { &at };
            format!("{at}: {e}").chars().take(500).collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn says_what_does_not_fit() {
        let s = schema(&json!({
            "type": "object",
            "properties": { "level": { "enum": ["low", "high"] }, "n": { "type": "integer" } },
            "required": ["level", "n"],
            "additionalProperties": false
        }))
        .unwrap();
        assert!(misfits(&s, &json!({ "level": "low", "n": 1 })).is_empty());
        let wrong = misfits(&s, &json!({ "level": "urgent", "n": "1" }));
        assert_eq!(wrong.len(), 2, "{wrong:?}");
        assert!(wrong.iter().any(|w| w.starts_with("/level: ")), "{wrong:?}");
        assert!(misfits(&s, &Value::Null)[0].starts_with("(top level): "));
    }

    #[test]
    fn a_schema_is_not_fetched_and_must_be_one() {
        assert!(schema(&json!({ "type": "nonsense" })).is_err());
        assert!(schema(&json!({ "$ref": "http://127.0.0.1:1/s.json" })).is_err());
        assert!(schema(&json!({ "$ref": "file:///etc/passwd" })).is_err());
    }
}
