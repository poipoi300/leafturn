use serde_json::{Map, Value, json};

use crate::{ColorToken, DurationToken, LengthToken};

/// JSON Schema for a Kit theme set with Leafturn's reader extension.
/// Reference types, cycles and contrast are checked after structural validation.
pub fn theme_schema() -> Value {
    let mut tokens = Map::new();
    for &key in ColorToken::KEYS {
        tokens.insert(key.into(), json!({"type": "string"}));
    }
    let reference = json!({"type": "string", "pattern": "^\\$"});
    for &key in LengthToken::KEYS {
        tokens.insert(
            key.into(),
            json!({"anyOf": [
                {"type": "number", "minimum": 0, "maximum": f32::MAX}, reference
            ]}),
        );
    }
    for (index, &key) in DurationToken::KEYS.iter().enumerate() {
        let max = if index == DurationToken::Reduced as usize {
            0
        } else {
            u32::MAX
        };
        tokens.insert(
            key.into(),
            json!({"anyOf": [
                {"type": "integer", "minimum": 0, "maximum": max}, reference
            ]}),
        );
    }
    let string = json!({"type":"string"});
    let optional_string = json!({"type":["string","null"]});
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Leafturn reader theme set",
        "type": "object", "required": ["themes"],
        "properties": {
            "name": string, "author": optional_string, "url": optional_string,
            "themes": {"type": "array", "minItems": 1, "items": {
                "type":"object", "properties": {
                    "name":string, "mode":{"enum":["light","dark"]},
                    "colors":{"type":"object","properties":{
                        "background":optional_string,"foreground":optional_string
                    }},
                    "leafturn":{"type":"object","properties":tokens}
                }
            }}
        }
    })
}
