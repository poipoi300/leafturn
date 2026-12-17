//! Offline validation, coverage checks, and repeatable fingerprinting for oracle cases.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use crate::ledger::generate::{LEDGER_PATH, SCHEMA_PATH};
use crate::ledger::model::Ledger;

use super::fixtures::{self, BookSpec};
use super::trace::{DecodedShots, Trace};
use super::{Error, at, sha256};

/// All 25 trace IDs required by Issue #19.
pub const ISSUE_19_REQUIRED_TRACES: &[&str] = &[
    "spread-two-page-even-rtl",
    "spread-two-page-even-ltr",
    "spread-two-page-odd-rtl",
    "spread-two-page-odd-prev-from-end",
    "spread-single-first",
    "spread-single-last",
    "spread-wide-as-two",
    "spread-wide-off",
    "spread-one-page-step",
    "divide-forward-rtl",
    "divide-forward-ltr",
    "divide-reverse-mid-page-rtl",
    "divide-jump-into-wide",
    "divide-resume-right-half",
    "rotate-manual",
    "rotate-auto-left-right",
    "rotate-auto-forced",
    "policy-autorotate-restore-or-continue",
    "policy-page-mode-restore-or-default",
    "policy-page-reset-last",
    "policy-page-default",
    "history-wide-flag-roundtrip",
    "history-order-on-disk",
    "sort-natural-corpus",
    "sort-jp-names",
];

const SMOKE_CASES: &[&str] = &["smoke-open-even"];

/// Summary of the oracle case catalog and real captured trace coverage.
#[derive(Debug, Eq, PartialEq)]
pub struct CatalogReport {
    /// Total required traces tracked by Issue #19.
    pub required_total: usize,
    /// Required traces with valid authored case files under `oracle/cases/`.
    pub authored_required: usize,
    /// Required traces backed by real, decoded Windows captures under `oracle/traces/`.
    pub captured_required: usize,
    /// Paired seed cases referenced via `initial_profile_from`.
    pub seed_cases: usize,
    /// Smoke cases outside the Issue #19 acceptance list.
    pub smoke_cases: usize,
    /// Deterministic LF-normalized SHA-256 over all regular files under `oracle/capture/` and `oracle/cases/`.
    pub catalog_sha256: String,
}

#[derive(Deserialize)]
struct SchemaDoc {
    enums: BTreeMap<String, Vec<EnumMember>>,
    config: Vec<SchemaProperty>,
    commands: Vec<SchemaCommand>,
    parameters: BTreeMap<String, SchemaParameter>,
}

#[derive(Deserialize)]
struct EnumMember {
    name: String,
}

#[derive(Deserialize)]
struct SchemaProperty {
    #[serde(alias = "path")]
    name: String,
    kind: String,
    #[serde(rename = "enum")]
    enum_name: Option<String>,
    obsolete: Option<Value>,
}

#[derive(Deserialize)]
struct SchemaCommand {
    name: String,
    parameter: Option<String>,
    share: Option<String>,
    obsolete: bool,
}

#[derive(Deserialize)]
struct SchemaParameter {
    properties: Vec<SchemaProperty>,
}

struct SchemaIndex {
    enums: BTreeMap<String, BTreeSet<String>>,
    config: BTreeMap<String, PropSpec>,
    commands: BTreeMap<String, CommandSpec>,
    parameters: BTreeMap<String, BTreeMap<String, PropSpec>>,
}

struct PropSpec {
    kind: String,
    enum_name: Option<String>,
    obsolete: bool,
}

struct CommandSpec {
    parameter: Option<String>,
    obsolete: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommonSetup {
    #[serde(default)]
    comment: Option<String>,
    setup: Vec<Step>,
    finish: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseFile {
    id: String,
    title: String,
    layer: String,
    books: Vec<String>,
    #[serde(default)]
    initial_profile: Option<String>,
    #[serde(default)]
    initial_profile_from: Option<String>,
    setup: Vec<Step>,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
enum Step {
    Command {
        name: String,
        #[serde(default)]
        args: Vec<Value>,
        #[serde(default)]
        patch: Option<BTreeMap<String, Value>>,
        #[serde(default)]
        settle_ms: Option<u64>,
    },
    Config {
        path: String,
        value: Value,
        #[serde(default)]
        settle_ms: Option<u64>,
    },
    BookConfig {
        key: String,
        value: Value,
        #[serde(default)]
        settle_ms: Option<u64>,
    },
    Window {
        width: u32,
        height: u32,
        #[serde(default)]
        settle_ms: Option<u64>,
    },
    Sleep {
        ms: u64,
        #[serde(default)]
        settle_ms: Option<u64>,
    },
}

/// Validate the oracle case catalog, capture scripts, trace coverage, and ledger claims.
///
/// # Errors
///
/// Returns an error if any case file, capture setup, paired seed reference, captured
/// trace directory, or ledger `replay:` claim violates the oracle contract.
pub fn check_workspace(root: &Path) -> Result<CatalogReport, Error> {
    let schema = load_schema(&root.join(SCHEMA_PATH))?;
    let common_path = root.join("oracle/capture/common-setup.json");
    let common: CommonSetup =
        serde_json::from_slice(&fs::read(&common_path).map_err(at(&common_path))?)?;
    let _ = &common.comment;
    let empty_books = BTreeSet::new();
    for (idx, step) in common.setup.iter().enumerate() {
        validate_step(
            &schema,
            &empty_books,
            step,
            &format!("common-setup.setup[{}]", idx + 1),
        )?;
    }
    for (idx, step) in common.finish.iter().enumerate() {
        validate_step(
            &schema,
            &empty_books,
            step,
            &format!("common-setup.finish[{}]", idx + 1),
        )?;
    }

    let cases_dir = root.join("oracle/cases");
    let cases = load_cases(&cases_dir)?;
    let mut seed_targets = BTreeSet::new();
    for (id, case) in &cases {
        validate_case(&schema, &cases_dir, &cases, id, case)?;
        if let Some(seed) = &case.initial_profile_from {
            seed_targets.insert(seed.clone());
        }
    }

    let required_set: BTreeSet<&str> = ISSUE_19_REQUIRED_TRACES.iter().copied().collect();
    let smoke_set: BTreeSet<&str> = SMOKE_CASES.iter().copied().collect();
    for required in ISSUE_19_REQUIRED_TRACES {
        if !cases.contains_key(*required) {
            return Err(Error::Trace(format!(
                "missing required Issue #19 oracle case: oracle/cases/{required}.json"
            )));
        }
    }
    for id in cases.keys() {
        if !required_set.contains(id.as_str())
            && !smoke_set.contains(id.as_str())
            && !seed_targets.contains(id)
        {
            return Err(Error::Trace(format!(
                "unclassified oracle case {id:?}: must be a required trace, a smoke case, or referenced by initial_profile_from"
            )));
        }
    }

    let captured = scan_captured_traces(&root.join("oracle/traces"))?;
    check_ledger_replay_claims(&root.join(LEDGER_PATH), &captured)?;
    let captured_required = ISSUE_19_REQUIRED_TRACES
        .iter()
        .filter(|id| captured.contains(**id))
        .count();
    let catalog_sha256 = fingerprint_catalog(root)?;

    Ok(CatalogReport {
        required_total: ISSUE_19_REQUIRED_TRACES.len(),
        authored_required: ISSUE_19_REQUIRED_TRACES.len(),
        captured_required,
        seed_cases: seed_targets.len(),
        smoke_cases: smoke_set
            .iter()
            .filter(|id| cases.contains_key(**id))
            .count(),
        catalog_sha256,
    })
}

fn load_schema(path: &Path) -> Result<SchemaIndex, Error> {
    let doc: SchemaDoc = serde_json::from_slice(&fs::read(path).map_err(at(path))?)?;
    let enums = doc
        .enums
        .into_iter()
        .map(|(name, members)| (name, members.into_iter().map(|m| m.name).collect()))
        .collect();
    let config = doc
        .config
        .into_iter()
        .map(|prop| {
            (
                prop.name,
                PropSpec {
                    kind: prop.kind,
                    enum_name: prop.enum_name,
                    obsolete: prop.obsolete.is_some(),
                },
            )
        })
        .collect();
    let mut commands = BTreeMap::new();
    let mut shares = Vec::new();
    for cmd in doc.commands {
        if let Some(share) = cmd.share {
            shares.push((cmd.name.clone(), share));
        }
        commands.insert(
            cmd.name,
            CommandSpec {
                parameter: cmd.parameter,
                obsolete: cmd.obsolete,
            },
        );
    }
    for (name, share) in shares {
        let shared_param = commands.get(&share).and_then(|c| c.parameter.clone());
        if let Some(entry) = commands.get_mut(&name)
            && entry.parameter.is_none()
        {
            entry.parameter = shared_param;
        }
    }
    let parameters = doc
        .parameters
        .into_iter()
        .map(|(key, param)| {
            let props = param
                .properties
                .into_iter()
                .map(|prop| {
                    (
                        prop.name,
                        PropSpec {
                            kind: prop.kind,
                            enum_name: prop.enum_name,
                            obsolete: prop.obsolete.is_some(),
                        },
                    )
                })
                .collect();
            (key, props)
        })
        .collect();
    Ok(SchemaIndex {
        enums,
        config,
        commands,
        parameters,
    })
}

fn load_cases(dir: &Path) -> Result<BTreeMap<String, CaseFile>, Error> {
    let mut cases = BTreeMap::new();
    for entry in fs::read_dir(dir).map_err(at(dir))? {
        let entry = entry.map_err(at(dir))?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| Error::Trace(format!("non-UTF-8 case filename: {}", path.display())))?
            .to_owned();
        let case: CaseFile = serde_json::from_slice(&fs::read(&path).map_err(at(&path))?)?;
        if case.id != stem {
            return Err(Error::Trace(format!(
                "{}: case id {:?} does not match filename stem {:?}",
                path.display(),
                case.id,
                stem
            )));
        }
        if !is_valid_trace_id(&case.id) {
            return Err(Error::Trace(format!("invalid trace id {:?}", case.id)));
        }
        cases.insert(stem, case);
    }
    Ok(cases)
}

fn validate_case(
    schema: &SchemaIndex,
    cases_dir: &Path,
    all_cases: &BTreeMap<String, CaseFile>,
    id: &str,
    case: &CaseFile,
) -> Result<(), Error> {
    if case.title.trim().is_empty() {
        return Err(Error::Trace(format!("{id}: title must not be empty")));
    }
    if !matches!(case.layer.as_str(), "command" | "raw") {
        return Err(Error::Trace(format!(
            "{id}: unsupported layer {:?}",
            case.layer
        )));
    }
    if case.books.is_empty() {
        return Err(Error::Trace(format!("{id}: books must not be empty")));
    }
    let mut declared_books = BTreeSet::new();
    for book_ref in &case.books {
        validate_book_ref(id, book_ref)?;
        if !declared_books.insert(book_ref.clone()) {
            return Err(Error::Trace(format!("{id}: duplicate book {book_ref:?}")));
        }
    }
    if case.initial_profile.is_some() && case.initial_profile_from.is_some() {
        return Err(Error::Trace(format!(
            "{id}: cannot specify both initial_profile and initial_profile_from"
        )));
    }
    if let Some(profile_rel) = &case.initial_profile {
        fixtures::check_safe_relative(profile_rel, &format!("{id}.initial_profile"))?;
        let profile_dir = cases_dir.join(profile_rel);
        if !profile_dir.is_dir() {
            return Err(Error::Trace(format!(
                "{id}: initial_profile directory missing: {}",
                profile_dir.display()
            )));
        }
    }
    if let Some(seed_id) = &case.initial_profile_from {
        validate_seed_chain(all_cases, id, seed_id)?;
    }
    if case.layer == "command" && case.steps.is_empty() {
        return Err(Error::Trace(format!("{id}: command case must have steps")));
    }
    for (idx, step) in case.setup.iter().enumerate() {
        validate_step(
            schema,
            &declared_books,
            step,
            &format!("{id}.setup[{}]", idx + 1),
        )?;
    }
    for (idx, step) in case.steps.iter().enumerate() {
        validate_step(
            schema,
            &declared_books,
            step,
            &format!("{id}.steps[{}]", idx + 1),
        )?;
    }
    if id.starts_with("spread-") {
        let has_forward = case.steps.iter().any(|s| {
            matches!(s, Step::Command { name, .. } if matches!(name.as_str(), "NextPage" | "NextOnePage"))
        });
        let has_reverse = case.steps.iter().any(|s| {
            matches!(s, Step::Command { name, .. } if matches!(name.as_str(), "PrevPage" | "PrevOnePage"))
        });
        if !has_forward || !has_reverse {
            return Err(Error::Trace(format!(
                "{id}: spread case must observe both forward and reverse navigation"
            )));
        }
    }
    Ok(())
}

fn validate_seed_chain(
    all_cases: &BTreeMap<String, CaseFile>,
    id: &str,
    seed_id: &str,
) -> Result<(), Error> {
    let mut visited = BTreeSet::from([id]);
    let mut current = seed_id;
    loop {
        if !visited.insert(current) {
            return Err(Error::Trace(format!(
                "{id}: cycle detected in initial_profile_from involving {current:?}"
            )));
        }
        let target = all_cases.get(current).ok_or_else(|| {
            Error::Trace(format!(
                "{id}: initial_profile_from references unknown case {current:?}"
            ))
        })?;
        if target.layer != "command" {
            return Err(Error::Trace(format!(
                "{id}: initial_profile_from target {current:?} must be command layer"
            )));
        }
        match target.initial_profile_from.as_deref() {
            Some(next) => current = next,
            None => return Ok(()),
        }
    }
}

fn validate_book_ref(case_id: &str, book_ref: &str) -> Result<(), Error> {
    if let Some(name) = book_ref.strip_prefix("folder/") {
        let spec = find_book(name).ok_or_else(|| {
            Error::Trace(format!(
                "{case_id}: unknown fixture book {name:?} in {book_ref:?}"
            ))
        })?;
        if spec.zip_only {
            return Err(Error::Trace(format!(
                "{case_id}: book {name:?} is ZIP-only and has no folder form"
            )));
        }
        return Ok(());
    }
    if let Some(name) = book_ref.strip_suffix(".zip") {
        if find_book(name).is_none() {
            return Err(Error::Trace(format!(
                "{case_id}: unknown fixture book {name:?} in {book_ref:?}"
            )));
        }
        return Ok(());
    }
    Err(Error::Trace(format!(
        "{case_id}: invalid book reference {book_ref:?}; expected `<name>.zip` or `folder/<name>`"
    )))
}

fn find_book(name: &str) -> Option<BookSpec> {
    fixtures::BOOKS
        .iter()
        .copied()
        .find(|book| book.name == name)
}

fn validate_step(
    schema: &SchemaIndex,
    declared_books: &BTreeSet<String>,
    step: &Step,
    where_at: &str,
) -> Result<(), Error> {
    match step {
        Step::Command {
            name,
            args,
            patch,
            settle_ms,
        } => {
            check_settle(*settle_ms, where_at)?;
            let cmd = schema.commands.get(name).ok_or_else(|| {
                Error::Trace(format!("{where_at}: unknown NeeView 46.3 command {name:?}"))
            })?;
            if cmd.obsolete {
                return Err(Error::Trace(format!(
                    "{where_at}: obsolete NeeView 46.3 command {name:?}"
                )));
            }
            if let Some(patch_map) = patch {
                let param_key = cmd.parameter.as_deref().ok_or_else(|| {
                    Error::Trace(format!(
                        "{where_at}: command {name:?} takes no patch parameters"
                    ))
                })?;
                let params = schema.parameters.get(param_key).ok_or_else(|| {
                    Error::Trace(format!(
                        "{where_at}: schema missing parameter {param_key:?}"
                    ))
                })?;
                for (key, value) in patch_map {
                    let prop = params.get(key).ok_or_else(|| {
                        Error::Trace(format!(
                            "{where_at}: unknown patch key {key:?} for command {name:?}"
                        ))
                    })?;
                    if prop.obsolete {
                        return Err(Error::Trace(format!(
                            "{where_at}: obsolete patch key {key:?} for command {name:?}"
                        )));
                    }
                    check_value_kind(schema, prop, value, &format!("{where_at}.patch.{key}"))?;
                }
            }
            validate_command_args(name, cmd, args, declared_books, where_at)?;
        }
        Step::Config {
            path,
            value,
            settle_ms,
        } => {
            check_settle(*settle_ms, where_at)?;
            let prop = schema.config.get(path).ok_or_else(|| {
                Error::Trace(format!(
                    "{where_at}: unknown NeeView 46.3 config path {path:?}"
                ))
            })?;
            if prop.obsolete {
                return Err(Error::Trace(format!(
                    "{where_at}: obsolete NeeView 46.3 config path {path:?}"
                )));
            }
            check_value_kind(schema, prop, value, where_at)?;
        }
        Step::BookConfig {
            key,
            value,
            settle_ms,
        } => {
            check_settle(*settle_ms, where_at)?;
            let (kind, enum_name) = book_config_spec(key).ok_or_else(|| {
                Error::Trace(format!(
                    "{where_at}: unknown BookConfigAccessor property {key:?}"
                ))
            })?;
            let spec = PropSpec {
                kind: kind.to_owned(),
                enum_name: enum_name.map(str::to_owned),
                obsolete: false,
            };
            check_value_kind(schema, &spec, value, where_at)?;
        }
        Step::Window {
            width,
            height,
            settle_ms,
        } => {
            check_settle(*settle_ms, where_at)?;
            if *width == 0 || *height == 0 {
                return Err(Error::Trace(format!(
                    "{where_at}: window dimensions must be positive"
                )));
            }
        }
        Step::Sleep { ms, settle_ms } => {
            check_settle(*settle_ms, where_at)?;
            if *ms == 0 {
                return Err(Error::Trace(format!(
                    "{where_at}: sleep ms must be positive"
                )));
            }
        }
    }
    Ok(())
}

fn validate_command_args(
    name: &str,
    cmd: &CommandSpec,
    args: &[Value],
    declared_books: &BTreeSet<String>,
    where_at: &str,
) -> Result<(), Error> {
    if name == "LoadAs" {
        if args.len() != 1 {
            return Err(Error::Trace(format!(
                "{where_at}: LoadAs expects 1 path argument, got {}",
                args.len()
            )));
        }
        let raw = args[0]
            .as_str()
            .ok_or_else(|| Error::Trace(format!("{where_at}: LoadAs argument must be a string")))?;
        let book_ref = if let Some(zip_name) = raw.strip_prefix("{fixtures}\\zip\\") {
            zip_name.to_owned()
        } else if let Some(folder_name) = raw.strip_prefix("{fixtures}\\folder\\") {
            format!("folder/{folder_name}")
        } else {
            return Err(Error::Trace(format!(
                "{where_at}: LoadAs path {raw:?} must start with `{{fixtures}}\\zip\\` or `{{fixtures}}\\folder\\`"
            )));
        };
        if !declared_books.contains(&book_ref) {
            return Err(Error::Trace(format!(
                "{where_at}: LoadAs target {book_ref:?} is not declared in `books`"
            )));
        }
        return Ok(());
    }
    if name == "JumpPage" {
        let ok = args.len() == 1 && args[0].as_i64().is_some_and(|n| n >= 1);
        if !ok {
            return Err(Error::Trace(format!(
                "{where_at}: JumpPage expects one 1-based positive integer argument"
            )));
        }
        return Ok(());
    }
    if cmd.parameter.as_deref() == Some("Toggle") {
        if args.len() > 1 || (args.len() == 1 && !args[0].is_boolean()) {
            return Err(Error::Trace(format!(
                "{where_at}: toggle command {name:?} accepts at most one boolean argument"
            )));
        }
        return Ok(());
    }
    if !args.is_empty() {
        return Err(Error::Trace(format!(
            "{where_at}: command {name:?} does not expect positional args"
        )));
    }
    Ok(())
}

fn check_settle(settle_ms: Option<u64>, where_at: &str) -> Result<(), Error> {
    if settle_ms == Some(0) {
        return Err(Error::Trace(format!(
            "{where_at}: settle_ms must be positive when specified"
        )));
    }
    Ok(())
}

fn check_value_kind(
    schema: &SchemaIndex,
    prop: &PropSpec,
    value: &Value,
    where_at: &str,
) -> Result<(), Error> {
    match prop.kind.as_str() {
        "bool" if value.is_boolean() => Ok(()),
        "int" if value.as_i64().is_some() => Ok(()),
        "double" if value.as_f64().is_some() => Ok(()),
        "string" if value.is_string() => Ok(()),
        "enum" => {
            let member = value.as_str().ok_or_else(|| {
                Error::Trace(format!(
                    "{where_at}: enum value must be a string, got {value}"
                ))
            })?;
            let enum_name = prop.enum_name.as_deref().unwrap_or("");
            let allowed = schema.enums.get(enum_name).ok_or_else(|| {
                Error::Trace(format!("{where_at}: unknown enum {enum_name:?} in schema"))
            })?;
            if allowed.contains(member) {
                Ok(())
            } else {
                Err(Error::Trace(format!(
                    "{where_at}: invalid {enum_name} member {member:?}"
                )))
            }
        }
        kind => Err(Error::Trace(format!(
            "{where_at}: expected {kind}, got {value}"
        ))),
    }
}

fn book_config_spec(key: &str) -> Option<(&'static str, Option<&'static str>)> {
    match key {
        "ViewPageSize" | "EffectProfileId" => Some(("int", None)),
        "BookReadOrder" => Some(("enum", Some("PageReadOrder"))),
        "IsSupportedDividePage"
        | "IsSupportedSingleFirstPage"
        | "IsSupportedSingleLastPage"
        | "IsSupportedWidePage"
        | "IsRecursiveFolder" => Some(("bool", None)),
        "SortMode" => Some(("enum", Some("PageSortMode"))),
        "AutoRotate" => Some(("enum", Some("AutoRotateType"))),
        "BaseScale" => Some(("double", None)),
        _ => None,
    }
}

fn is_valid_trace_id(id: &str) -> bool {
    let mut parts = id.split('-');
    let first = parts.next().unwrap_or("");
    let second = parts.next();
    second.is_some()
        && std::iter::once(first)
            .chain(second)
            .chain(parts)
            .all(|segment| {
                !segment.is_empty()
                    && segment
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })
}

fn scan_captured_traces(traces_dir: &Path) -> Result<BTreeSet<String>, Error> {
    let mut captured = BTreeSet::new();
    if !traces_dir.exists() {
        return Ok(captured);
    }
    for entry in fs::read_dir(traces_dir).map_err(at(traces_dir))? {
        let entry = entry.map_err(at(traces_dir))?;
        let path = entry.path();
        if !entry.file_type().map_err(at(&path))?.is_dir() {
            continue;
        }
        let dir_name = entry
            .file_name()
            .into_string()
            .map_err(|_| Error::Trace(format!("non-UTF-8 trace directory: {}", path.display())))?;
        let trace_path = path.join("trace.json");
        let decoded_path = path.join("decoded.json");
        let manifest_path = path.join("manifest.json");
        if !trace_path.is_file() || !decoded_path.is_file() || !manifest_path.is_file() {
            return Err(Error::Trace(format!(
                "oracle/traces/{dir_name} is incomplete: requires trace.json, decoded.json, and manifest.json"
            )));
        }
        let trace = Trace::parse(
            &fs::read(&trace_path).map_err(at(&trace_path))?,
            &fs::read(&manifest_path).map_err(at(&manifest_path))?,
        )?;
        if trace.id() != dir_name {
            return Err(Error::Trace(format!(
                "oracle/traces/{dir_name}: trace id {:?} does not match directory name",
                trace.id()
            )));
        }
        if !trace.is_real_capture() {
            return Err(Error::Trace(format!(
                "oracle/traces/{dir_name} carries synthetic or zeroed fingerprints; do not place synthetic captures in oracle/traces/"
            )));
        }
        let decoded: DecodedShots =
            serde_json::from_slice(&fs::read(&decoded_path).map_err(at(&decoded_path))?)?;
        for shot in trace.step_shots() {
            if !decoded.contains_key(shot) {
                return Err(Error::Trace(format!(
                    "oracle/traces/{dir_name}/decoded.json is missing shot {shot:?}"
                )));
            }
        }
        captured.insert(dir_name);
    }
    Ok(captured)
}

fn check_ledger_replay_claims(
    ledger_path: &Path,
    captured: &BTreeSet<String>,
) -> Result<(), Error> {
    let text = fs::read_to_string(ledger_path).map_err(at(ledger_path))?;
    let ledger: Ledger = toml::from_str(&text)
        .map_err(|err| Error::Trace(format!("failed to parse {}: {err}", ledger_path.display())))?;
    for row in &ledger.rows {
        for test in &row.tests {
            if let Some(trace_id) = test.strip_prefix("replay:")
                && !captured.contains(trace_id)
            {
                return Err(Error::Trace(format!(
                    "ledger row {} cites `replay:{trace_id}`, which has no real captured trace under oracle/traces/",
                    row.id
                )));
            }
        }
    }
    Ok(())
}

fn fingerprint_catalog(root: &Path) -> Result<String, Error> {
    let oracle_root = root.join("oracle");
    let mut lines = Vec::new();
    collect_catalog_files(&oracle_root, &oracle_root.join("capture"), &mut lines)?;
    collect_catalog_files(&oracle_root, &oracle_root.join("cases"), &mut lines)?;
    lines.sort_unstable();
    Ok(sha256(lines.concat().as_bytes()))
}

fn collect_catalog_files(base: &Path, current: &Path, out: &mut Vec<String>) -> Result<(), Error> {
    for entry in fs::read_dir(current).map_err(at(current))? {
        let entry = entry.map_err(at(current))?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(at(&path))?;
        if file_type.is_dir() {
            collect_catalog_files(base, &path, out)?;
        } else if file_type.is_file() {
            let rel = path
                .strip_prefix(base)
                .map_err(|_| Error::Trace(format!("outside oracle root: {}", path.display())))?
                .to_str()
                .ok_or_else(|| Error::Trace(format!("non-UTF-8 path: {}", path.display())))?
                .replace('\\', "/");
            let raw = fs::read(&path).map_err(at(&path))?;
            let normalized = normalize_lf(&raw);
            out.push(format!("{rel}\0{}\n", sha256(&normalized)));
        }
    }
    Ok(())
}

fn normalize_lf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            i += 1;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}
