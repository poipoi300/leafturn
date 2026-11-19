//! Proof that nothing reached a real audio device: every playback stream of
//! the processes under test must sit on the named null sink.

use serde_json::Value;

/// One playback stream as the audio server lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SinkInput {
    /// The stream's index.
    pub index: u64,
    /// The index of the sink it plays to.
    pub sink: u64,
    /// The process that owns it, when the server says.
    pub pid: Option<u32>,
    /// Its application name.
    pub application: String,
}

/// A stream of the tested processes that is not on the expected sink.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("stream {} of pid {:?} ({}) plays to sink {} instead of {expected}", .input.index, .input.pid, .input.application, .input.sink)]
pub struct Leak {
    /// The offending stream.
    pub input: SinkInput,
    /// The sink index it should have been on.
    pub expected: u64,
}

/// Parses `pactl --format=json list sink-inputs`.
///
/// # Errors
///
/// A message when the text is not that JSON.
pub fn parse_sink_inputs(json: &str) -> Result<Vec<SinkInput>, String> {
    let value: Value = serde_json::from_str(json).map_err(|error| error.to_string())?;
    let items = value.as_array().ok_or("sink-inputs is not an array")?;
    items
        .iter()
        .map(|item| {
            let properties = &item["properties"];
            Ok(SinkInput {
                index: item["index"].as_u64().ok_or("input without an index")?,
                sink: item["sink"].as_u64().ok_or("input without a sink")?,
                pid: properties["application.process.id"]
                    .as_str()
                    .and_then(|pid| pid.parse().ok()),
                application: properties["application.name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            })
        })
        .collect()
}

/// The index of the sink named `name` in `pactl --format=json list sinks`.
///
/// # Errors
///
/// A message when the text is not that JSON or has no such sink.
pub fn sink_index(json: &str, name: &str) -> Result<u64, String> {
    let value: Value = serde_json::from_str(json).map_err(|error| error.to_string())?;
    value
        .as_array()
        .ok_or("sinks is not an array")?
        .iter()
        .find(|sink| sink["name"] == name)
        .and_then(|sink| sink["index"].as_u64())
        .ok_or_else(|| format!("no sink named {name}"))
}

/// Checks that every stream owned by one of `pids` plays to sink `expected`.
///
/// # Errors
///
/// The first [`Leak`].
pub fn check(inputs: &[SinkInput], pids: &[u32], expected: u64) -> Result<usize, Leak> {
    let mut seen = 0;
    for input in inputs {
        if input.pid.is_some_and(|pid| pids.contains(&pid)) {
            if input.sink != expected {
                return Err(Leak {
                    input: input.clone(),
                    expected,
                });
            }
            seen += 1;
        }
    }
    Ok(seen)
}

/// Runs `pactl` and returns its JSON output.
///
/// # Errors
///
/// A message when `pactl` cannot run or fails.
pub fn pactl(what: &str) -> Result<String, String> {
    let output = std::process::Command::new("pactl")
        .args(["--format=json", "list", what])
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    String::from_utf8(output.stdout).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const INPUTS: &str = r#"[
      {"index": 7, "sink": 15630, "properties": {"application.process.id": "4242", "application.name": "leafturn"}},
      {"index": 8, "sink": 14984, "properties": {"application.process.id": "999", "application.name": "browser"}},
      {"index": 9, "sink": 14984, "properties": {"application.name": "no pid"}}
    ]"#;

    #[test]
    fn streams_of_other_programs_are_not_ours_to_judge() {
        let inputs = parse_sink_inputs(INPUTS).unwrap();
        assert_eq!(inputs.len(), 3);
        assert_eq!(inputs[2].pid, None);
        assert_eq!(check(&inputs, &[4242], 15630), Ok(1));
        assert_eq!(check(&inputs, &[1], 15630), Ok(0));
    }

    #[test]
    fn a_stream_of_ours_on_another_sink_is_a_leak() {
        let inputs = parse_sink_inputs(INPUTS).unwrap();
        let leak = check(&inputs, &[4242, 999], 15630).unwrap_err();
        assert_eq!(leak.input.index, 8);
        assert!(leak.to_string().contains("browser"));
    }

    #[test]
    fn sinks_are_found_by_name_and_bad_json_is_reported() {
        let sinks = r#"[{"index": 1, "name": "real"}, {"index": 15630, "name": "agent-test"}]"#;
        assert_eq!(sink_index(sinks, "agent-test"), Ok(15630));
        assert!(
            sink_index(sinks, "missing")
                .unwrap_err()
                .contains("missing")
        );
        assert!(sink_index("{}", "x").is_err());
        assert!(sink_index("nope", "x").is_err());
        assert!(parse_sink_inputs("nope").is_err());
        assert!(parse_sink_inputs("{}").is_err());
        assert!(parse_sink_inputs(r#"[{"sink": 1}]"#).is_err());
        assert!(parse_sink_inputs(r#"[{"index": 1}]"#).is_err());
    }
}
