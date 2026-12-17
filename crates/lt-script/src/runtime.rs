//! One sandboxed Luau VM per run, and the `nv` facade its script sees.
//!
//! Every run gets a fresh VM, as NeeView gives every run a fresh engine
//! (`Script/ScriptUnit.cs`, MIT, commit 686a433). Reads come from the
//! snapshot and the run's own setting writes; every effect is queued and
//! leaves the VM only when the chunk ends cleanly.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use lt_command::{Argument, ParameterSchema};
use mlua::chunk::{ChunkMode, Compiler};
use mlua::{
    Error, Function, IntoLua, Lua, LuaOptions, LuaString, MetaMethod, StdLib, UserData,
    UserDataFields, UserDataMethods, Value, VmState,
};

use crate::Grant;
use crate::command::{ParameterBinding, Target, parameter_binding, parameter_kind, target};
use crate::host::{CancelToken, Limits};
use crate::script::Script;
use crate::snapshot::{
    Book, Config, IntegerRule, NumberRule, Operation, Page, Scalar, Setting, Snapshot,
};

/// The NeeView release whose script surface `nv` follows.
pub const NEEVIEW_COMPAT: &str = "46.3";

/// Globals a script keeps besides `nv`. The rest of what Luau's base library
/// and mlua install goes: `require` (mlua's reads files), `loadstring`,
/// `getfenv`, `setfenv`, `print`, `collectgarbage`, `gcinfo` and `newproxy`.
const KEPT_GLOBALS: [&str; 26] = [
    "_G",
    "_VERSION",
    "assert",
    "bit32",
    "error",
    "getmetatable",
    "ipairs",
    "math",
    "next",
    "pairs",
    "pcall",
    "rawequal",
    "rawget",
    "rawlen",
    "rawset",
    "select",
    "setmetatable",
    "string",
    "table",
    "tonumber",
    "tostring",
    "type",
    "typeof",
    "unpack",
    "utf8",
    "xpcall",
];

/// Longest setting name or command name a lookup considers. A longer key
/// names nothing, and is refused before any copy of it is made: a copy on
/// the host's heap would escape the run's heap limit.
const MAX_KEY: usize = 128;

/// Most bytes of script text an error quotes.
const PREVIEW: usize = 64;

/// The compiler for every script. Luau compiles `vector.*` and `buffer.*`
/// calls to builtins that run without the library, which the sandbox does
/// not load; declaring both globals mutable makes them ordinary lookups.
pub(crate) fn compiler() -> Compiler {
    Compiler::new().set_mutable_globals(["vector", "buffer"])
}

/// Luau's `LUA_MEMERRMSG`: the error value an allocation past the heap limit
/// raises in script code.
const HEAP_EXHAUSTED: &[u8] = b"not enough memory";

/// Wraps `pcall` and `xpcall` so a script cannot catch the end of its run:
/// after a protected call fails, the host re-raises a timeout, cancellation,
/// heap exhaustion or full batch. Other errors reach the script unchanged.
///
/// `xpcall` calls its handler after a `pcall`, never inside Luau's error
/// handling: there the handler's result would replace the error, and the
/// handler's own failure, heap exhaustion included, would become "error in
/// error handling". A handler that is not a function raises an argument
/// error at the script's call.
const PROTECTED_CALLS: &str = r#"
local rawpcall, check = ...
local function finish(ok, ...)
    if not ok then
        check((...))
    end
    return ok, ...
end
local function handled(ok, result)
    if not ok then
        check(result)
        return "error in error handling"
    end
    return result
end
local function recover(handler, ok, ...)
    if ok then
        return true, ...
    end
    check((...))
    return false, handled(rawpcall(handler, (...)))
end
return function(...)
    return finish(rawpcall(...))
end, function(f, handler, ...)
    if type(handler) ~= "function" then
        error("invalid argument #2 to 'xpcall' (function expected, got " .. type(handler) .. ")", 2)
    end
    return recover(handler, rawpcall(f, ...))
end
"#;

/// Why a run failed. A failed run publishes nothing.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "worker", derive(serde::Serialize, serde::Deserialize))]
pub enum ScriptError {
    /// Luau raised an error the script did not handle.
    #[error("{0}")]
    Runtime(String),
    /// The run reached its wall-time limit.
    #[error("the script ran past its time limit")]
    TimedOut,
    /// The host cancelled the run.
    #[error("the script was cancelled")]
    Cancelled,
    /// The run reached its heap limit.
    #[error("the script ran out of memory")]
    OutOfMemory,
    /// The run proposed more operations or text than one batch holds.
    #[error("the script proposed more than one batch holds")]
    BatchLimit,
    /// The local worker could not return a valid result.
    #[cfg(all(unix, feature = "worker"))]
    #[cfg_attr(feature = "worker", serde(skip))]
    #[error("script worker: {0}")]
    Worker(String),
}

pub(crate) enum RunConfig {
    Local(Arc<Config>),
    #[cfg(feature = "worker")]
    Worker(BTreeMap<String, crate::snapshot::OwnedSetting>),
}

impl RunConfig {
    fn read(&self, path: &str) -> Option<Scalar> {
        match self {
            Self::Local(config) => config.get(path).map(Setting::value),
            #[cfg(feature = "worker")]
            Self::Worker(config) => config.get(path).map(crate::snapshot::OwnedSetting::value),
        }
    }

    fn setting_type(&self, path: &str) -> Option<SettingType<'_>> {
        match self {
            Self::Local(config) => config.get(path).map(SettingType::from),
            #[cfg(feature = "worker")]
            Self::Worker(config) => config.get(path).map(SettingType::from),
        }
    }

    fn is_section(&self, path: &str) -> bool {
        match self {
            Self::Local(config) => config.is_section(path),
            #[cfg(feature = "worker")]
            Self::Worker(config) => crate::snapshot::is_section(config, path),
        }
    }
}

/// Everything the facade reads and writes during one run.
struct RunState {
    config: RunConfig,
    grants: BTreeSet<Grant>,
    limits: Limits,
    overlay: BTreeMap<String, Scalar>,
    operations: Vec<Operation>,
    text: usize,
    /// The end of the run, once a limit or the host has ended it. Only
    /// `TimedOut`, `Cancelled`, `OutOfMemory` and `BatchLimit` land here.
    abort: Option<ScriptError>,
}

type Shared = Rc<RefCell<RunState>>;

impl RunState {
    /// Ends the run for good. The first reason stands.
    fn trip(&mut self, abort: ScriptError) -> Error {
        Error::external(self.abort.get_or_insert(abort).clone())
    }

    fn require(&self, grant: Grant, action: &str) -> mlua::Result<()> {
        if self.grants.contains(&grant) {
            Ok(())
        } else {
            Err(Error::runtime(format!(
                "{action} needs the `{grant}` grant, which this script's review does not allow"
            )))
        }
    }

    /// Queues one effect, or ends the run when the batch is full.
    fn record(&mut self, operation: Operation) -> mlua::Result<()> {
        let text = operation.text_bytes();
        if self.operations.len() >= self.limits.operations || text > self.limits.text - self.text {
            return Err(self.trip(ScriptError::BatchLimit));
        }
        self.text += text;
        self.operations.push(operation);
        Ok(())
    }

    /// The value a read sees: the run's own last write, or the snapshot's.
    fn read(&self, path: &str) -> Option<Scalar> {
        self.overlay
            .get(path)
            .cloned()
            .or_else(|| self.config.read(path))
    }

    fn write(&mut self, path: String, value: &Value) -> mlua::Result<()> {
        self.require(Grant::Config, &format!("Changing nv.Config.{path}"))?;
        let Some(setting) = self.config.setting_type(&path) else {
            let what = if self.config.is_section(&path) {
                "a section, not a setting"
            } else {
                "not a setting"
            };
            return Err(Error::runtime(format!("nv.Config.{path} is {what}")));
        };
        let scalar = setting.accept(value).ok_or_else(|| {
            Error::runtime(format!(
                "nv.Config.{path} takes {}, not {}",
                setting.expected(),
                describe(value)
            ))
        })?;
        self.record(Operation::SetConfig {
            path: path.clone(),
            value: scalar.clone(),
        })?;
        self.overlay.insert(path, scalar);
        Ok(())
    }

    /// Runs after a protected call fails: re-raises an ended run.
    fn check(&mut self, error: &Value) -> mlua::Result<()> {
        if exhausted_value(error) {
            self.trip(ScriptError::OutOfMemory);
        }
        self.abort
            .clone()
            .map_or(Ok(()), |abort| Err(Error::external(abort)))
    }
}

/// Runs `script` once against `snapshot` with the grants its review allows.
/// Returns the queued effects, in order, if the chunk ends cleanly.
pub(crate) fn run(
    script: &Script,
    grants: &BTreeSet<Grant>,
    snapshot: Snapshot,
    args: &[Scalar],
    limits: &Limits,
    cancel: &CancelToken,
) -> Result<Vec<Operation>, ScriptError> {
    run_with_config(
        script,
        grants,
        snapshot.book,
        RunConfig::Local(snapshot.config),
        args,
        limits,
        cancel,
    )
}

pub(crate) fn run_with_config(
    script: &Script,
    grants: &BTreeSet<Grant>,
    book: Option<Book>,
    config: RunConfig,
    args: &[Scalar],
    limits: &Limits,
    cancel: &CancelToken,
) -> Result<Vec<Operation>, ScriptError> {
    // mlua reads a zero heap limit as no limit.
    if limits.memory == 0 {
        return Err(ScriptError::OutOfMemory);
    }
    let deadline = Instant::now().checked_add(limits.time);
    let state = Rc::new(RefCell::new(RunState {
        config,
        grants: grants.clone(),
        limits: *limits,
        overlay: BTreeMap::new(),
        operations: Vec::new(),
        text: 0,
        abort: None,
    }));
    let lua = sandbox(&state, book, args, limits.memory).map_err(|error| {
        if exhausted(&error) {
            ScriptError::OutOfMemory
        } else {
            ScriptError::Runtime(error.to_string())
        }
    })?;
    let (watch, cancel) = (Rc::clone(&state), cancel.clone());
    lua.set_interrupt(move |_| {
        let abort = if cancel.is_cancelled() {
            ScriptError::Cancelled
        } else if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            ScriptError::TimedOut
        } else {
            return Ok(VmState::Continue);
        };
        Err(watch.borrow_mut().trip(abort))
    });
    let result = lua
        .load(script.source())
        .set_name(format!("={}", script.stem()))
        .set_mode(ChunkMode::Text)
        .set_compiler(compiler())
        .exec();
    let mut state = state.borrow_mut();
    if let Some(abort) = state.abort.take() {
        return Err(abort);
    }
    match result {
        Ok(()) => Ok(std::mem::take(&mut state.operations)),
        Err(error) if exhausted(&error) => Err(ScriptError::OutOfMemory),
        Err(error) => Err(ScriptError::Runtime(error.to_string())),
    }
}

/// A VM with only the kept globals and `nv`, its globals read-only.
fn sandbox(
    state: &Shared,
    book: Option<Book>,
    args: &[Scalar],
    memory: usize,
) -> mlua::Result<Lua> {
    let lua = Lua::new_with(
        StdLib::BIT | StdLib::MATH | StdLib::STRING | StdLib::TABLE | StdLib::UTF8,
        LuaOptions::new(),
    )?;
    if lua.used_memory() > memory {
        return Err(Error::MemoryError(
            "initial VM exceeds heap limit".to_owned(),
        ));
    }
    lua.set_memory_limit(memory)?;
    let globals = lua.globals();
    let mut removed = Vec::new();
    for pair in globals.pairs::<mlua::LuaString, Value>() {
        let (name, _) = pair?;
        if !KEPT_GLOBALS.contains(&&*name.to_str()?) {
            removed.push(name);
        }
    }
    for name in removed {
        globals.raw_set(name, Value::Nil)?;
    }

    let check = {
        let state = Rc::clone(state);
        lua.create_function(move |_, error: Value| state.borrow_mut().check(&error))?
    };
    let (pcall, xpcall): (Function, Function) = lua
        .load(PROTECTED_CALLS)
        .set_name("=protected calls")
        .call((globals.get::<Function>("pcall")?, check))?;
    globals.raw_set("pcall", pcall)?;
    globals.raw_set("xpcall", xpcall)?;

    let nv = lua.create_table()?;
    nv.raw_set("Book", BookAccessor(book.map(Rc::new)))?;
    nv.raw_set(
        "Config",
        ConfigSection {
            state: Rc::clone(state),
            path: String::new(),
        },
    )?;
    nv.raw_set("Command", CommandMap(Rc::clone(state)))?;
    let list = lua.create_sequence_from(
        args.iter()
            .map(|arg| scalar_value(&lua, arg))
            .collect::<mlua::Result<Vec<_>>>()?,
    )?;
    list.set_readonly(true);
    nv.raw_set("Args", list)?;
    let environment = lua.create_table()?;
    environment.raw_set("NeeViewCompat", NEEVIEW_COMPAT)?;
    environment.set_readonly(true);
    nv.raw_set("Environment", environment)?;
    for (name, notice) in [
        ("ShowMessage", Operation::Message as fn(String) -> Operation),
        ("ShowToast", Operation::Toast),
    ] {
        let state = Rc::clone(state);
        let show = lua.create_function(move |lua, value: Value| {
            let mut state = state.borrow_mut();
            state.require(Grant::Message, &format!("nv.{name}"))?;
            // A number becomes the text Luau's `tostring` gives it.
            let text = lua
                .coerce_string(value.clone())?
                .and_then(|text| text.to_str().ok().map(|text| text.to_owned()))
                .ok_or_else(|| {
                    Error::runtime(format!(
                        "nv.{name} takes UTF-8 text, not {}",
                        describe(&value)
                    ))
                })?;
            state.record(notice(text))
        })?;
        nv.raw_set(name, show)?;
    }
    globals.raw_set("nv", nv)?;
    lua.sandbox(true)?;
    Ok(lua)
}

fn scalar_value(lua: &Lua, scalar: &Scalar) -> mlua::Result<Value> {
    Ok(match scalar {
        Scalar::Bool(value) => Value::Boolean(*value),
        Scalar::Number(value) => Value::Number(*value),
        Scalar::Integer(value) => Value::Integer(*value),
        Scalar::Text(text) => Value::String(lua.create_string(text)?),
    })
}

pub(crate) enum SettingType<'a> {
    Bool,
    Number(NumberRule),
    Integer(IntegerRule),
    Text,
    Enum(&'a [&'static str]),
    #[cfg(feature = "worker")]
    WorkerEnum(&'a [String]),
}

impl<'a> From<&'a Setting> for SettingType<'a> {
    fn from(setting: &'a Setting) -> Self {
        match setting {
            Setting::Bool(_) => Self::Bool,
            Setting::Number { rule, .. } => Self::Number(*rule),
            Setting::Integer { rule, .. } => Self::Integer(*rule),
            Setting::Text(_) => Self::Text,
            Setting::Enum { members, .. } => Self::Enum(members),
        }
    }
}

#[cfg(feature = "worker")]
impl<'a> From<&'a crate::snapshot::OwnedSetting> for SettingType<'a> {
    fn from(setting: &'a crate::snapshot::OwnedSetting) -> Self {
        use crate::snapshot::OwnedSetting;
        match setting {
            OwnedSetting::Bool(_) => Self::Bool,
            OwnedSetting::Number { rule, .. } => Self::Number(*rule),
            OwnedSetting::Integer { rule, .. } => Self::Integer(*rule),
            OwnedSetting::Text(_) => Self::Text,
            OwnedSetting::Enum { members, .. } => Self::WorkerEnum(members),
        }
    }
}

impl SettingType<'_> {
    /// A Luau value as the setting stores it, if the setting takes it.
    fn accept(&self, value: &Value) -> Option<Scalar> {
        Some(match (self, value) {
            (Self::Bool, Value::Boolean(value)) => Scalar::Bool(*value),
            (Self::Number(rule), Value::Integer(value)) => {
                Scalar::Number(rule.apply(*value as f64)?)
            }
            (Self::Number(rule), Value::Number(value)) => Scalar::Number(rule.apply(*value)?),
            (Self::Integer(rule), Value::Integer(value)) => Scalar::Integer(rule.apply(*value)),
            // mlua delivers Luau `-0.0` as `Value::Number(-0.0)` because its bit pattern
            // differs from `+0.0`; treat it as integer `0` before applying bounds.
            (Self::Integer(rule), Value::Number(value)) if *value == 0.0 => {
                Scalar::Integer(rule.apply(0))
            }
            (_, Value::String(text)) => {
                let text = text.to_str().ok()?;
                if !self.accepts_text(&text) {
                    return None;
                }
                Scalar::Text(text.to_owned())
            }
            _ => return None,
        })
    }

    fn accepts_text(&self, text: &str) -> bool {
        match self {
            Self::Text => true,
            Self::Enum(members) => members.contains(&text),
            #[cfg(feature = "worker")]
            Self::WorkerEnum(members) => members.iter().any(|member| member == text),
            _ => false,
        }
    }

    #[cfg(all(unix, feature = "worker"))]
    pub(crate) fn accepts_scalar(&self, value: &Scalar) -> bool {
        match (self, value) {
            (Self::Bool, Scalar::Bool(_)) => true,
            (Self::Integer(rule), Scalar::Integer(value)) => rule.apply(*value) == *value,
            (Self::Number(rule), Scalar::Number(value)) => rule
                .apply(*value)
                .is_some_and(|normalized| normalized.to_bits() == value.to_bits()),
            (_, Scalar::Text(text)) => self.accepts_text(text),
            _ => false,
        }
    }

    fn expected(&self) -> String {
        match self {
            Self::Bool => "a boolean".into(),
            Self::Number(_) => "a finite number".into(),
            Self::Integer(_) => "a whole number".into(),
            Self::Text => "UTF-8 text".into(),
            Self::Enum(members) => format!("one of {}", members.join(", ")),
            #[cfg(feature = "worker")]
            Self::WorkerEnum(members) => format!("one of {}", members.join(", ")),
        }
    }
}

pub(crate) fn describe(value: &Value) -> String {
    match value {
        Value::String(text) => preview(&text.as_bytes()),
        Value::Number(number) => number.to_string(),
        Value::Integer(number) => number.to_string(),
        other => other.type_name().to_owned(),
    }
}

/// Script text as an error quotes it: escaped, and cut after `PREVIEW`
/// bytes on a character boundary, so an error never copies a large string.
fn preview(bytes: &[u8]) -> String {
    let mut cut = bytes.len().min(PREVIEW);
    for _ in 0..3 {
        if cut == bytes.len() || bytes[cut] & 0xC0 != 0x80 {
            break;
        }
        cut -= 1;
    }
    let mut shown = String::from("\"");
    let mut whole = cut == bytes.len();
    for c in String::from_utf8_lossy(&bytes[..cut]).chars() {
        let escaped = c.escape_debug().to_string();
        if shown.len() + escaped.len() > PREVIEW {
            whole = false;
            break;
        }
        shown.push_str(&escaped);
    }
    shown.push('"');
    if !whole {
        shown.push_str("...");
    }
    shown
}

/// `key` as a name, if it could name a setting or a command.
fn short_name(key: &LuaString) -> Option<String> {
    let bytes = key.as_bytes();
    let bytes: &[u8] = &bytes;
    (bytes.len() <= MAX_KEY)
        .then(|| std::str::from_utf8(bytes).ok().map(str::to_owned))
        .flatten()
}

fn exhausted(error: &Error) -> bool {
    match error {
        Error::MemoryError(_) => true,
        Error::CallbackError { cause, .. } => exhausted(cause),
        _ => false,
    }
}

fn exhausted_value(value: &Value) -> bool {
    match value {
        Value::String(text) => *text.as_bytes() == *HEAP_EXHAUSTED,
        Value::Error(error) => exhausted(error),
        _ => false,
    }
}

/// `nv.Book`: the snapshot's book, or the empty answers upstream gives
/// without one.
struct BookAccessor(Option<Rc<Book>>);

impl UserData for BookAccessor {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("Path", |_, this| {
            Ok(this.0.as_ref().map(|book| book.path.clone()))
        });
        fields.add_field_method_get("IsMedia", |_, this| {
            Ok(this.0.as_ref().is_some_and(|book| book.is_media))
        });
        fields.add_field_method_get("IsNew", |_, this| {
            Ok(this.0.as_ref().is_some_and(|book| book.is_new))
        });
        fields.add_field_method_get("IsBookmarked", |_, this| {
            Ok(this.0.as_ref().is_some_and(|book| book.is_bookmarked))
        });
        fields.add_field_method_get("Pages", |_, this| {
            Ok(PageList {
                book: this.0.clone(),
                view: false,
            })
        });
        fields.add_field_method_get("ViewPages", |_, this| {
            Ok(PageList {
                book: this.0.clone(),
                view: true,
            })
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        // NeeView 38 retired both for the arrays; 46.3 raises this message
        // (`BookAccessor.cs`, `RefrectionTools.CreateObsoleteMessage`).
        for (name, alternative) in [("Page", "Pages[]"), ("ViewPage", "ViewPages[]")] {
            methods.add_function(name, move |_, _: mlua::MultiValue| -> mlua::Result<()> {
                Err(Error::runtime(format!(
                    "{name}() is obsolete. Use {alternative} instead."
                )))
            });
        }
    }
}

/// `nv.Book.Pages` or `nv.Book.ViewPages`: positions from 1, `#` for the
/// count, and generalized iteration. Pages are made as they are read, so a
/// large book costs nothing until a script walks it.
#[derive(Clone)]
struct PageList {
    book: Option<Rc<Book>>,
    view: bool,
}

impl PageList {
    fn len(&self) -> usize {
        self.book.as_ref().map_or(0, |book| {
            if self.view {
                book.view_pages.len()
            } else {
                book.pages.len()
            }
        })
    }

    fn get(&self, lua: &Lua, position: usize) -> mlua::Result<Value> {
        match &self.book {
            Some(book) if (1..=self.len()).contains(&position) => {
                let item = PageItem {
                    book: Rc::clone(book),
                    index: position - 1,
                    view: self.view,
                };
                item.into_lua(lua)
            }
            _ => Ok(Value::Nil),
        }
    }
}

impl UserData for PageList {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::Len, |_, this, ()| Ok(this.len()));
        methods.add_meta_method(MetaMethod::Index, |lua, this, key: Value| match key {
            Value::Integer(position) => match usize::try_from(position) {
                Ok(position) => this.get(lua, position),
                Err(_) => Ok(Value::Nil),
            },
            Value::Number(_) => Ok(Value::Nil),
            other => Err(Error::runtime(format!(
                "page lists take a position from 1 to their length (#), not {}",
                describe(&other)
            ))),
        });
        methods.add_meta_method(MetaMethod::Iter, |lua, this, ()| {
            let list = this.clone();
            let next = lua.create_function(move |lua, (_, position): (Value, usize)| {
                let item = list.get(lua, position + 1)?;
                Ok(match item {
                    Value::Nil => (Value::Nil, Value::Nil),
                    item => ((position + 1).into_lua(lua)?, item),
                })
            })?;
            Ok((next, Value::Nil, 0))
        });
    }
}

/// One page of a list. A view page adds its content size.
struct PageItem {
    book: Rc<Book>,
    index: usize,
    view: bool,
}

impl PageItem {
    fn page(&self) -> &Page {
        if self.view {
            &self.book.view_pages[self.index].page
        } else {
            &self.book.pages[self.index]
        }
    }

    fn size(&self, width: bool) -> Option<f64> {
        let view = self.view.then(|| &self.book.view_pages[self.index])?;
        Some(if width { view.width } else { view.height })
    }
}

impl UserData for PageItem {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("Index", |_, this| Ok(this.page().index));
        fields.add_field_method_get("Path", |_, this| Ok(this.page().path.clone()));
        fields.add_field_method_get("RawPath", |_, this| Ok(this.page().raw_path.clone()));
        fields.add_field_method_get("Size", |_, this| Ok(this.page().size));
        fields.add_field_method_get("IsBook", |_, this| Ok(this.page().is_book));
        fields.add_field_method_get("Width", |_, this| Ok(this.size(true)));
        fields.add_field_method_get("Height", |_, this| Ok(this.size(false)));
    }
}

/// `nv.Config` and its sections. Reads see the run's own writes first.
struct ConfigSection {
    state: Shared,
    path: String,
}

impl ConfigSection {
    /// The dotted path of `key` in this section.
    fn child(&self, key: &LuaString) -> mlua::Result<String> {
        let Some(name) = short_name(key) else {
            let section = if self.path.is_empty() {
                "nv.Config".to_owned()
            } else {
                format!("nv.Config.{}", self.path)
            };
            return Err(Error::runtime(format!(
                "{section} has no setting {}",
                preview(&key.as_bytes())
            )));
        };
        Ok(if self.path.is_empty() {
            name
        } else {
            format!("{}.{name}", self.path)
        })
    }
}

impl UserData for ConfigSection {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::Index, |lua, this, key: LuaString| {
            let path = this.child(&key)?;
            let (value, section) = {
                let state = this.state.borrow();
                (state.read(&path), state.config.is_section(&path))
            };
            match value {
                Some(value) => scalar_value(lua, &value),
                None if section => ConfigSection {
                    state: Rc::clone(&this.state),
                    path,
                }
                .into_lua(lua),
                None => Err(Error::runtime(format!("nv.Config.{path} is not a setting"))),
            }
        });
        methods.add_meta_method(
            MetaMethod::NewIndex,
            |_, this, (key, value): (LuaString, Value)| {
                let path = this.child(&key)?;
                this.state.borrow_mut().write(path, &value)
            },
        );
    }
}

/// `nv.Command`, indexed by Leafturn ID or NeeView name.
struct CommandMap(Shared);

impl UserData for CommandMap {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::Index, |_, this, key: LuaString| {
            let found = short_name(&key).and_then(|name| Some((target(&name)?, name)));
            let Some((target, name)) = found else {
                return Err(Error::runtime(format!(
                    "nv.Command has no command {}",
                    preview(&key.as_bytes())
                )));
            };
            Ok(CommandAccessor {
                state: Rc::clone(&this.0),
                name,
                target,
            })
        });
    }
}

/// One command. `Execute` queues it; it runs after the script ends.
struct CommandAccessor {
    state: Shared,
    name: String,
    target: Target,
}

impl UserData for CommandAccessor {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("Execute", |_, this, argument: Option<Value>| {
            let mut state = this.state.borrow_mut();
            let action = format!("nv.Command.{}:Execute", this.name);
            state.require(Grant::Command, &action)?;
            let (id, preset) = match &this.target {
                Target::Action { id, preset } => (*id, *preset),
                Target::Unavailable(reason) => {
                    return Err(Error::runtime(format!("`{}` {reason}", this.name)));
                }
            };
            let spec = id.spec();
            let argument = match argument {
                None => preset,
                Some(value) => Some(argument_from(&action, spec.parameters, &value)?),
            };
            let invocation = spec
                .invocation(argument)
                .map_err(|error| Error::runtime(format!("{action}: {error:?}")))?;
            state.record(Operation::Execute(invocation))
        });
    }
}

/// Decode an explicit Luau argument using the command's schema.
fn argument_from(action: &str, schema: ParameterSchema, value: &Value) -> mlua::Result<Argument> {
    let Some(kind) = parameter_kind(schema) else {
        return Err(Error::runtime(format!(
            "{action}: the command takes no parameter"
        )));
    };
    let argument = match (parameter_binding(kind), value) {
        (ParameterBinding::Boolean(make), Value::Boolean(value)) => Some(make(*value)),
        (ParameterBinding::PageNumber, Value::Integer(number)) => usize::try_from(*number)
            .ok()
            .filter(|number| *number >= 1)
            .map(Argument::PageNumber),
        (ParameterBinding::Choice { members, .. }, Value::String(text)) => {
            text.to_str().ok().and_then(|text| {
                members
                    .iter()
                    .find_map(|&(name, argument)| (name == &*text).then_some(argument))
            })
        }
        (ParameterBinding::Structured(binding), _) => return binding.decode(action, value),
        _ => None,
    };
    argument.ok_or_else(|| {
        Error::runtime(format!(
            "{action}: its {kind:?} parameter does not take {}",
            describe(value)
        ))
    })
}
