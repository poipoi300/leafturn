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

/// A sink as the server lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SinkInfo {
    /// The sink's index.
    pub index: u64,
    /// Whether it is a null sink: PipeWire's `support.null-audio-sink` or
    /// PulseAudio's `module-null-sink`, never a hardware device.
    pub null: bool,
}

/// One named sink reported by `pactl --format=json list sinks`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sink {
    /// The sink's index.
    pub index: u64,
    /// The sink's name.
    pub name: String,
    /// Whether it is a virtual null sink rather than a hardware device.
    pub null: bool,
}

/// Parses `pactl --format=json list sinks`.
///
/// # Errors
///
/// A message when the text is not that JSON.
pub fn parse_sinks(json: &str) -> Result<Vec<Sink>, String> {
    let value: Value = serde_json::from_str(json).map_err(|error| error.to_string())?;
    let items = value.as_array().ok_or("sinks is not an array")?;
    items
        .iter()
        .map(|sink| {
            let factory = sink["properties"]["factory.name"].as_str();
            let driver = sink["driver"].as_str().unwrap_or_default();
            Ok(Sink {
                index: sink["index"].as_u64().ok_or("sink without an index")?,
                name: sink["name"]
                    .as_str()
                    .ok_or("sink without a name")?
                    .to_owned(),
                null: factory == Some("support.null-audio-sink")
                    || driver.contains("module-null-sink"),
            })
        })
        .collect()
}

/// Finds the sink named `name` in `pactl --format=json list sinks`.
///
/// # Errors
///
/// A message when the text is not that JSON or has no such sink.
pub fn find_sink(json: &str, name: &str) -> Result<SinkInfo, String> {
    let sink = parse_sinks(json)?
        .into_iter()
        .find(|sink| sink.name == name)
        .ok_or_else(|| format!("no sink named {name}"))?;
    Ok(SinkInfo {
        index: sink.index,
        null: sink.null,
    })
}

/// The index of the null sink named `name`.
///
/// # Errors
///
/// A message when there is no such sink, or it is not a null sink.
pub fn null_sink_index(json: &str, name: &str) -> Result<u64, String> {
    let sink = find_sink(json, name)?;
    if sink.null {
        Ok(sink.index)
    } else {
        Err(format!("sink {name} is not a null sink"))
    }
}

/// Verifies the server exposes only virtual null sinks and returns the index
/// of `name` together with the total sink count.
///
/// # Errors
///
/// A message when any sink is not a null sink, or `name` is absent.
pub fn isolated_null_sink_index(json: &str, name: &str) -> Result<(u64, usize), String> {
    let sinks = parse_sinks(json)?;
    if let Some(real) = sinks.iter().find(|sink| !sink.null) {
        return Err(format!(
            "audio server exposes non-null sink {}; expected a private server with only null sinks",
            real.name
        ));
    }
    let sink = sinks
        .iter()
        .find(|sink| sink.name == name)
        .ok_or_else(|| format!("no sink named {name}"))?;
    Ok((sink.index, sinks.len()))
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

/// Runs `pactl` against the default server and returns its JSON output.
///
/// # Errors
///
/// A message when `pactl` cannot run or fails.
pub fn pactl(what: &str) -> Result<String, String> {
    pactl_on(None, what)
}

/// Runs `pactl` against `server` (or the default server when `None`) and
/// returns its JSON output.
///
/// # Errors
///
/// A message when `pactl` cannot run or fails.
pub fn pactl_on(server: Option<&str>, what: &str) -> Result<String, String> {
    let mut command = std::process::Command::new("pactl");
    if let Some(server) = server {
        command
            .env("PULSE_SERVER", server)
            .env_remove("XDG_RUNTIME_DIR")
            .args(["-s", server]);
    }
    let output = command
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
    fn only_a_null_sink_is_accepted_and_bad_json_is_reported() {
        let sinks = r#"[
          {"index": 1, "name": "real", "driver": "PipeWire", "properties": {"factory.name": "api.alsa.pcm.sink"}},
          {"index": 15630, "name": "agent-test", "driver": "PipeWire", "properties": {"factory.name": "support.null-audio-sink"}},
          {"index": 7, "name": "pulse-null", "driver": "module-null-sink.c", "properties": {}}
        ]"#;
        assert_eq!(null_sink_index(sinks, "agent-test"), Ok(15630));
        assert_eq!(null_sink_index(sinks, "pulse-null"), Ok(7));
        assert_eq!(
            find_sink(sinks, "real"),
            Ok(SinkInfo {
                index: 1,
                null: false
            })
        );
        assert!(
            null_sink_index(sinks, "real")
                .unwrap_err()
                .contains("not a null sink")
        );
        assert!(
            null_sink_index(sinks, "missing")
                .unwrap_err()
                .contains("missing")
        );
        assert!(find_sink(r#"[{"name": "x"}]"#, "x").is_err());
        assert!(find_sink(r#"[{"index": 1}]"#, "x").is_err());
        assert!(find_sink("{}", "x").is_err());
        assert!(find_sink("nope", "x").is_err());
        assert!(parse_sink_inputs("nope").is_err());
        assert!(parse_sink_inputs("{}").is_err());
        assert!(parse_sink_inputs(r#"[{"sink": 1}]"#).is_err());
        assert!(parse_sink_inputs(r#"[{"index": 1}]"#).is_err());
    }

    #[test]
    fn isolated_sink_check_rejects_any_server_exposing_a_hardware_sink() {
        let mixed = r#"[
          {"index": 1, "name": "alsa_output.pci", "driver": "PipeWire", "properties": {"factory.name": "api.alsa.pcm.sink"}},
          {"index": 15630, "name": "agent-test", "driver": "PipeWire", "properties": {"factory.name": "support.null-audio-sink"}}
        ]"#;
        assert!(
            isolated_null_sink_index(mixed, "agent-test")
                .unwrap_err()
                .contains("non-null sink alsa_output.pci")
        );

        let isolated = r#"[
          {"index": 17, "name": "agent-test", "driver": "PipeWire", "properties": {"factory.name": "support.null-audio-sink"}}
        ]"#;
        assert_eq!(
            isolated_null_sink_index(isolated, "agent-test"),
            Ok((17, 1))
        );
        assert!(
            isolated_null_sink_index(isolated, "missing")
                .unwrap_err()
                .contains("no sink named missing")
        );
        assert!(isolated_null_sink_index("[]", "agent-test").is_err());
    }

    #[test]
    fn pactl_on_unreachable_private_socket_returns_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let addr = format!("unix:{}", dir.path().join("unavailable").display());
        assert!(pactl_on(Some(&addr), "sinks").is_err());
    }
}
