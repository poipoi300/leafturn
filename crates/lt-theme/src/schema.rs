use serde_json::{Map, Value, json};

use crate::{ColorToken, DurationToken, LengthToken};

/// A token's documentation, as the schema describes it.
fn help(text: &str) -> String {
    text.trim().to_owned()
}

/// JSON Schema for a Kit theme set with Leafturn's reader extension.
/// Reference types, cycles and contrast are checked after structural validation.
///
/// Every token property, and its description, is generated from the token
/// enums, so the published schema cannot name a token the reader lacks.
pub fn theme_schema() -> Value {
    let mut tokens = Map::new();
    let reference = json!({"type": "string", "pattern": "^\\$"});
    for (&key, &doc) in ColorToken::KEYS.iter().zip(ColorToken::HELP) {
        tokens.insert(
            key.into(),
            json!({"description": help(doc), "type": "string"}),
        );
    }
    for (&key, &doc) in LengthToken::KEYS.iter().zip(LengthToken::HELP) {
        tokens.insert(
            key.into(),
            json!({"description": help(doc), "anyOf": [
                {"type": "number", "minimum": 0, "maximum": f32::MAX}, reference
            ]}),
        );
    }
    for (index, (&key, &doc)) in DurationToken::KEYS
        .iter()
        .zip(DurationToken::HELP)
        .enumerate()
    {
        let max = if index == DurationToken::Reduced as usize {
            0
        } else {
            u32::MAX
        };
        tokens.insert(
            key.into(),
            json!({"description": help(doc), "anyOf": [
                {"type": "integer", "minimum": 0, "maximum": max}, reference
            ]}),
        );
    }
    let string = json!({"type":"string"});
    let optional_string = json!({"type":["string","null"]});
    let palette = json!({
        "description": "Primitive colours the tokens refer to as $palette.<name>. \
            An entry is a colour, or $palette.<name> with an optional / alpha.",
        "type": "object",
        "propertyNames": {"pattern": "^[A-Za-z0-9_-]+(\\.[A-Za-z0-9_-]+)*$"},
        "additionalProperties": {"type": "string"}
    });
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Leafturn reader theme set",
        "type": "object", "required": ["themes"],
        "properties": {
            "name": string, "author": optional_string, "url": optional_string,
            "themes": {"type": "array", "minItems": 1, "items": {
                "type":"object", "properties": {
                    "name":string, "mode":{"enum":["light","dark"]},
                    "font.family":string,
                    "colors":{"type":"object","properties":{
                        "background":optional_string,"foreground":optional_string
                    }},
                    "palette":palette,
                    "leafturn":{"type":"object","properties":tokens}
                }
            }}
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_token_is_described_from_its_documentation() {
        let schema = theme_schema();
        let tokens =
            &schema["properties"]["themes"]["items"]["properties"]["leafturn"]["properties"];
        let count = ColorToken::ALL.len() + LengthToken::ALL.len() + DurationToken::ALL.len();
        assert_eq!(tokens.as_object().unwrap().len(), count);
        for token in ColorToken::ALL {
            let description = tokens[token.key()]["description"].as_str().unwrap();
            assert!(!description.is_empty() && !description.starts_with(' '));
        }
        assert_eq!(
            tokens["viewer.gutter"]["description"],
            "Margin on each side of the fitted page."
        );
    }
}
