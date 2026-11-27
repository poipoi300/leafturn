//! Upstream surfaces besides commands and settings: panels, drag actions, the
//! script API, save files, command-line options and the Susie contract.

use std::ops::Range;

use crate::csharp::decl::{self, EnumMember, Member, MemberKind};
use crate::csharp::lexer::{Source, TokenKind};
use crate::csharp::{ScanError, SourceTree, TypeRef};

use super::commands::{Parameter, extract_polymorphic_parameters};
use super::props::{self, Enums, Obsolete};

/// File that registers the drag actions.
pub const DRAG_ACTION_TABLE: &str = "NeeView/MouseInput/DragActionTable.cs";
/// File that lists the polymorphic drag-action parameter types.
pub const DRAG_ACTION_PARAMETERS: &str = "NeeView/MouseInput/DragActionParameter.cs";
/// Directory of drag action classes.
pub const DRAG_ACTIONS: &str = "NeeView/MouseInput/DragActions/";
/// Directory of side panel classes.
pub const SIDE_PANELS: &str = "NeeView/SidePanels/";
/// Directory of the script host and its accessors.
pub const SCRIPT: &str = "NeeView/Script/";
/// File that names the save files.
pub const SAVE_DATA_PROFILE: &str = "NeeView/SaveData/SaveDataProfile.cs";
/// File that declares the command-line options.
pub const APP_OPTION: &str = "NeeView/App.Option.cs";
/// File that declares the Susie host contract.
pub const SUSIE_CONTRACT: &str = "NeeView.Susie/NeeView/Susie/IRemoteSusiePlugin.cs";

fn missing(construct: &str, scope: &str) -> ScanError {
    ScanError::Missing {
        construct: construct.to_owned(),
        scope: scope.to_owned(),
    }
}

/// The first string or character literal in the initialiser, getter or body of
/// `class.member` as declared in the file at `path`.
pub fn literal_constant(
    tree: &SourceTree,
    path: &str,
    class: &str,
    member: &str,
) -> Result<String, ScanError> {
    let part = tree.require_in(path, class)?;
    let found = part
        .members()?
        .into_iter()
        .find(|candidate| candidate.name == member);
    let tokens = found.and_then(|found| found.init.or(found.getter).or(found.body));
    let literal = tokens.and_then(|tokens| first_literal(part.source, tokens));
    literal.ok_or_else(|| missing(&format!("literal constant `{class}.{member}`"), path))
}

fn first_literal(source: &Source, mut tokens: Range<usize>) -> Option<String> {
    tokens.find_map(|index| match source.tokens[index].kind {
        TokenKind::Str => source.string_value(index),
        TokenKind::Char => Some(source.text_of(index).trim_matches('\'').to_owned()),
        _ => None,
    })
}

/// A drag action class.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DragAction {
    /// Name used as the `DragActions` key in `UserSetting.json`.
    pub name: String,
    /// Declaring file.
    pub source: String,
    /// Default mouse button chord; empty when unbound.
    pub default_key: String,
    /// Parameter class, when the action has one.
    pub parameter: Option<String>,
    /// `DragActionCategory` member, when set.
    pub category: Option<String>,
    /// Whether `DragActionTable` registers the action, making it bindable.
    pub in_table: bool,
}

/// Drag actions: the table's entries in order, then unregistered classes by path.
pub fn drag_actions(tree: &SourceTree) -> Result<Vec<DragAction>, ScanError> {
    let table = tree.require_in(DRAG_ACTION_TABLE, "DragActionTable")?;
    let source = table.source;
    let members = table.members()?;
    let constructor = members
        .iter()
        .find(|member| member.kind == MemberKind::Constructor && !member.has("static"));
    let body = constructor.and_then(|constructor| constructor.body.clone());
    let body = body.ok_or_else(|| missing("instance constructor", DRAG_ACTION_TABLE))?;
    let open = body.clone().find(|index| {
        source.is(*index, "List") && source.is(index + 2, "DragAction") && source.is(index + 6, "{")
    });
    let open = open.ok_or_else(|| source.error(body.start, "no `new List<DragAction>() {`"))? + 6;
    let close = source.matching(open, body.end)?;
    let mut actions = Vec::new();
    for index in (open..close).filter(|index| source.is(*index, "new") && source.is(index + 2, "("))
    {
        let class = source.text_of(index + 1);
        let argument = index + 3;
        let explicit = if source.is(argument, ")") {
            None
        } else if let Some(name) = source.string_value(argument) {
            Some(name)
        } else {
            let constant = members
                .iter()
                .find(|member| member.name == source.text_of(argument));
            let value = constant
                .and_then(|constant| constant.init.clone())
                .and_then(|init| first_literal(source, init));
            Some(value.ok_or_else(|| {
                source.error(
                    argument,
                    &format!("name argument of `{class}` is not a string constant"),
                )
            })?)
        };
        actions.push(drag_action(tree, class, explicit, true)?);
    }
    for path in tree.paths(DRAG_ACTIONS) {
        for part in tree.types_in(path)? {
            let derived = part.decl.bases.iter().any(|base| base == "DragAction");
            let class = &part.decl.name;
            let registered = actions
                .iter()
                .any(|action: &DragAction| action.source == path);
            if derived && !registered {
                actions.push(drag_action(tree, class, None, false)?);
            }
        }
    }
    Ok(actions)
}

fn drag_action(
    tree: &SourceTree,
    class: &str,
    name: Option<String>,
    in_table: bool,
) -> Result<DragAction, ScanError> {
    tree.require(class)?;
    let parts = props::class_parts(tree, class)?;
    let part = *parts
        .first()
        .ok_or_else(|| missing(&format!("class `{class}`"), DRAG_ACTIONS))?;
    let source = part.source;
    let derived = class
        .strip_suffix("DragAction")
        .ok_or_else(|| missing("`DragAction` suffix", class))?;
    let mut action = DragAction {
        name: name.unwrap_or_else(|| derived.to_owned()),
        source: source.path.clone(),
        default_key: String::new(),
        parameter: None,
        category: None,
        in_table,
    };
    let constructor = part
        .members()?
        .into_iter()
        .find(|member| member.kind == MemberKind::Constructor && !member.has("static"));
    let body = constructor
        .and_then(|constructor| constructor.body)
        .unwrap_or_default();
    let mut start = body.start;
    while start < body.end {
        let end = source
            .find_at_depth_zero(start..body.end, &[";"])
            .unwrap_or(body.end);
        let value = start + 2..end;
        if source.is(start + 1, "=") {
            match source.text_of(start) {
                "DragKey" => action.default_key = first_literal(source, value).unwrap_or_default(),
                "DragActionCategory" => action.category = Some(source.text_of(end - 1).to_owned()),
                "ParameterSource" => {
                    let class = value
                        .clone()
                        .find(|index| source.is(*index, "typeof"))
                        .map(|index| source.text_of(index + 2));
                    action.parameter = Some(
                        class
                            .ok_or_else(|| source.error(start, "ParameterSource without typeof"))?
                            .to_owned(),
                    );
                }
                _ => {}
            }
        }
        start = end + 1;
    }
    Ok(action)
}

/// Extracts the polymorphic drag-action parameter types from
/// `JsonDragActionParameterConverter` in converter order.
pub fn drag_parameters(
    tree: &SourceTree,
    enums: &mut Enums,
) -> Result<Vec<(String, Parameter)>, ScanError> {
    extract_polymorphic_parameters(
        tree,
        enums,
        DRAG_ACTION_PARAMETERS,
        "JsonDragActionParameterConverter",
    )
}

/// A class that implements `IPanel`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Panel {
    /// Class name, which is also the panel's key in the saved layout.
    pub class: String,
    /// Declaring file.
    pub source: String,
}

/// Side panels in path order.
pub fn panels(tree: &SourceTree) -> Result<Vec<Panel>, ScanError> {
    let mut panels = Vec::new();
    for path in tree.paths(SIDE_PANELS) {
        for part in tree.types_in(path)? {
            if part.decl.keyword == "class" && part.decl.bases.iter().any(|base| base == "IPanel") {
                panels.push(Panel {
                    class: part.decl.name.clone(),
                    source: path.to_owned(),
                });
            }
        }
    }
    if panels.is_empty() {
        return Err(missing("classes implementing `IPanel`", SIDE_PANELS));
    }
    Ok(panels)
}

/// A script-visible or contract member, with overloads merged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiMember {
    /// Declaring class or interface.
    pub class: String,
    /// Member name.
    pub name: String,
    /// `property` or `method`.
    pub kind: &'static str,
    /// Declared or return type.
    pub ty: String,
    /// Parameter lists, one per overload; empty for properties.
    pub signatures: Vec<String>,
    /// Whether scripts can assign the property.
    pub writable: bool,
    /// Deprecation, if any.
    pub obsolete: Option<Obsolete>,
    /// Declaring file.
    pub source: String,
}

fn api_members(
    part: TypeRef<'_>,
    keep: impl Fn(&Member) -> bool,
) -> Result<Vec<ApiMember>, ScanError> {
    let mut found: Vec<ApiMember> = Vec::new();
    for member in part.members()? {
        let kind = match member.kind {
            MemberKind::Property => "property",
            MemberKind::Method => "method",
            _ => continue,
        };
        if !keep(&member) {
            continue;
        }
        let signature = member
            .params
            .clone()
            .map(|params| format!("({})", part.source.slice(params)));
        if let Some(existing) = found
            .iter_mut()
            .find(|existing| existing.name == member.name)
        {
            existing.signatures.extend(signature);
            continue;
        }
        found.push(ApiMember {
            class: part.decl.name.clone(),
            obsolete: props::obsolete(part.source, &member.attrs),
            name: member.name,
            kind,
            ty: member.ty,
            signatures: signature.into_iter().collect(),
            writable: member.public_setter,
            source: part.source.path.clone(),
        });
    }
    Ok(found)
}

/// `[WordNodeMember]` members of every class below `Script/`, in path order.
pub fn script_api(tree: &SourceTree) -> Result<Vec<ApiMember>, ScanError> {
    let mut found = Vec::new();
    for path in tree.paths(SCRIPT) {
        for part in tree.types_in(path)? {
            if part.decl.keyword == "class" {
                found.extend(api_members(part, |member| {
                    member.has("public") && member.attr("WordNodeMember").is_some()
                })?);
            }
        }
    }
    if !found.iter().any(|member| member.class == "CommandHost") {
        return Err(missing(
            "`[WordNodeMember]` members of `CommandHost`",
            SCRIPT,
        ));
    }
    Ok(found)
}

/// Methods of the Susie host contract.
pub fn susie_contract(tree: &SourceTree) -> Result<Vec<ApiMember>, ScanError> {
    api_members(
        tree.require_in(SUSIE_CONTRACT, "IRemoteSusiePlugin")?,
        |_| true,
    )
}

/// A file or file pattern in the profile directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveFile {
    /// Name relative to the profile directory; `*` stands for any stem.
    pub name: String,
    /// File that defines the name.
    pub source: String,
    /// `Format` value the file carries, without a version unless it is fixed.
    pub format: Option<String>,
    /// Whether 46.3 still has a reader for the file.
    pub read: bool,
}

/// Where a save file's `Format` name is declared.
const FORMATS: [(&str, &str, &str); 4] = [
    (
        "HistoryFileName",
        "NeeView/BookHistory/BookHistoryCollection.cs",
        "BookHistoryCollectionMemento",
    ),
    (
        "BookmarkFileName",
        "NeeView/Bookamrk/BookmarkCollection.cs",
        "BookmarkCollectionMemento",
    ),
    (
        "FolderConfigFileName",
        "NeeView/FolderConfig/FolderConfigCollection.cs",
        "FolderConfigCollectionMemento",
    ),
    (
        "QuickAccessFileName",
        "NeeView/SidePanels/Bookshelf/QuickAccessCollection.cs",
        "QuickAccessCollectionMemento",
    ),
];

/// Save files named by `SaveDataProfile`, then the per-folder patterns and the thumbnail cache.
pub fn save_files(tree: &SourceTree) -> Result<Vec<SaveFile>, ScanError> {
    let solution = literal_constant(
        tree,
        "NeeView/System/Environment.cs",
        "Environment",
        "SolutionName",
    )?;
    let profile = tree.require_in(SAVE_DATA_PROFILE, "SaveDataProfile")?;
    let mut files = Vec::new();
    let mut folders = Vec::new();
    for member in profile.members()? {
        let constant = member.init.as_ref().filter(|_| member.has("const"));
        let Some(value) = constant.and_then(|init| profile.source.string_value(init.start)) else {
            continue;
        };
        if member.name.ends_with("Folder") {
            folders.push((member.name, value));
            continue;
        }
        let declared = FORMATS
            .iter()
            .find(|(constant, _, _)| *constant == member.name);
        let format = match declared {
            Some((_, path, class)) => Some(format!(
                "{solution}{}",
                literal_constant(tree, path, class, "FormatName")?
            )),
            None if member.name == "UserSettingFileName" => Some(solution.clone()),
            None => None,
        };
        files.push(SaveFile {
            name: value,
            source: SAVE_DATA_PROFILE.to_owned(),
            read: format.is_some(),
            format,
        });
    }
    if files.is_empty() {
        return Err(missing("`*FileName` string constants", SAVE_DATA_PROFILE));
    }
    let folder = |constant: &str| {
        let found = folders
            .iter()
            .find(|(name, _)| name == constant)
            .map(|(_, value)| value.clone());
        found.ok_or_else(|| missing(&format!("string constant `{constant}`"), SAVE_DATA_PROFILE))
    };

    let playlist_path = "NeeView/Playlist/PlaylistSource.cs";
    let playlist = tree.require_in(playlist_path, "PlaylistSource")?;
    let version = playlist
        .members()?
        .into_iter()
        .find(|member| member.name == "FormatVersion")
        .and_then(|member| member.init);
    let version = version.and_then(|init| version_numbers(playlist.source, init));
    let version = version.ok_or_else(|| {
        missing(
            "`FormatVersion = new(FormatName, major, minor, build)`",
            playlist_path,
        )
    })?;
    let playlist_format = format!(
        "{solution}{}/{version}",
        literal_constant(tree, playlist_path, "PlaylistSource", "FormatName")?
    );
    let playlist_extension = literal_constant(
        tree,
        "NeeView/Archiver/PlaylistArchive.cs",
        "PlaylistArchive",
        "Extension",
    )?;
    let playlists = folder("PlaylistsFolder")?;
    let mut playlist_names = vec!["*".to_owned()];
    let config_path = "NeeView/Config/PlaylistConfig.cs";
    for member in ["DefaultPlaylist", "PagemarkPlaylist"] {
        let file = literal_constant_ending(
            tree,
            config_path,
            "PlaylistConfig",
            member,
            &playlist_extension,
        )?;
        playlist_names.push(
            file.trim_end_matches(playlist_extension.as_str())
                .to_owned(),
        );
    }
    for stem in playlist_names {
        files.push(SaveFile {
            name: format!("{playlists}/{stem}{playlist_extension}"),
            source: playlist_path.to_owned(),
            format: Some(playlist_format.clone()),
            read: true,
        });
    }

    let theme_path = "NeeView/Styles/ThemeManager.cs";
    let theme_pattern = literal_constant_ending(
        tree,
        theme_path,
        "ThemeManager",
        "CollectCustomThemes",
        ".json",
    )?;
    let profile_path = "NeeView/Styles/ThemeProfile.cs";
    let profile = tree.require_in(profile_path, "ThemeProfile")?;
    let constructor = profile
        .members()?
        .into_iter()
        .find(|member| member.kind == MemberKind::Constructor && !member.has("static"));
    let theme_format = constructor
        .and_then(|constructor| constructor.body)
        .and_then(|body| {
            let at = body
                .clone()
                .find(|index| profile.source.is(*index, "FormatVersion"))?;
            let statement = at..profile.source.find_at_depth_zero(at..body.end, &[";"])?;
            Some(format!(
                "{solution}{}/{}",
                first_literal(profile.source, statement.clone())?,
                version_numbers(profile.source, statement)?
            ))
        });
    files.push(SaveFile {
        name: format!("{}/{theme_pattern}", folder("CustomThemeFolder")?),
        source: theme_path.to_owned(),
        format: Some(theme_format.ok_or_else(|| {
            missing(
                "`new FormatVersion(name, major, minor, build)` in the constructor",
                profile_path,
            )
        })?),
        read: true,
    });
    let script_path = "NeeView/Script/ScriptCommandSource.cs";
    let script_extension = literal_constant(tree, script_path, "ScriptCommandSource", "Extension")?;
    files.push(SaveFile {
        name: format!("{}/*{script_extension}", folder("ScriptsFolder")?),
        source: script_path.to_owned(),
        format: None,
        read: true,
    });
    let database_path = "NeeView/Database/Database.cs";
    files.push(SaveFile {
        name: literal_constant(tree, database_path, "Database", "ThumbnailCacheFileName")?,
        source: database_path.to_owned(),
        format: None,
        read: true,
    });
    Ok(files)
}

/// The three numeric literals of a format version, joined with dots.
fn version_numbers(source: &Source, tokens: Range<usize>) -> Option<String> {
    let numbers: Vec<&str> = tokens
        .filter(|index| source.tokens[*index].kind == TokenKind::Number)
        .map(|index| source.text_of(index))
        .collect();
    (numbers.len() == 3).then(|| numbers.join("."))
}

/// The first string literal with this suffix inside `class.member`.
fn literal_constant_ending(
    tree: &SourceTree,
    path: &str,
    class: &str,
    member: &str,
    suffix: &str,
) -> Result<String, ScanError> {
    let part = tree.require_in(path, class)?;
    let found = part
        .members()?
        .into_iter()
        .find(|candidate| candidate.name == member);
    let mut tokens = found
        .and_then(|found| found.init.or(found.getter).or(found.body))
        .unwrap_or_default();
    let literal = tokens.find_map(|index| {
        part.source
            .string_value(index)
            .filter(|value| value.ends_with(suffix))
    });
    literal.ok_or_else(|| {
        missing(
            &format!("string ending in `{suffix}` in `{class}.{member}`"),
            path,
        )
    })
}

/// A command-line option.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliOption {
    /// Long name without dashes; empty for the positional values.
    pub long: String,
    /// Short name without the dash.
    pub short: Option<String>,
    /// Backing property type.
    pub ty: String,
    /// Named attribute arguments such as `Default` and `HasParameter`, as written.
    pub settings: Vec<(String, String)>,
}

/// Options of `CommandLineOption` in declaration order and the protocol prefix
/// that `App.ParseArguments` strips from the first argument.
pub fn cli(tree: &SourceTree) -> Result<(Vec<CliOption>, String), ScanError> {
    let options_class = tree.require_in(APP_OPTION, "CommandLineOption")?;
    let source = options_class.source;
    let mut options = Vec::new();
    for member in options_class.members()? {
        if member.attr("OptionValues").is_some() {
            options.push(CliOption {
                long: String::new(),
                short: None,
                ty: member.ty,
                settings: Vec::new(),
            });
            continue;
        }
        let Some(attr) = member.attr("OptionMember") else {
            continue;
        };
        let args = decl::split_commas(source, attr.args.clone());
        let long = args.get(1).and_then(|arg| source.string_value(arg.start));
        let long =
            long.ok_or_else(|| source.error(attr.args.start, "OptionMember without a long name"))?;
        let named = args
            .iter()
            .skip(2)
            .filter(|arg| source.is(arg.start + 1, "="));
        let settings = named.map(|arg| {
            let value = source
                .string_value(arg.start + 2)
                .unwrap_or_else(|| source.slice(arg.start + 2..arg.end));
            (source.text_of(arg.start).to_owned(), value)
        });
        options.push(CliOption {
            short: source.string_value(args[0].start),
            ty: member.ty.clone(),
            settings: settings.collect(),
            long,
        });
    }
    if options.is_empty() {
        return Err(missing("`[OptionMember]` properties", APP_OPTION));
    }
    let app = tree.require_in(APP_OPTION, "App")?;
    let parse = app
        .members()?
        .into_iter()
        .find(|member| member.name == "ParseArguments")
        .and_then(|member| member.body);
    let scheme = parse.and_then(|body| {
        let at = body
            .clone()
            .find(|index| source.is(*index, "scheme") && source.is(index + 1, "="))?;
        source.string_value(at + 2)
    });
    Ok((
        options,
        scheme.ok_or_else(|| missing("`scheme = \"...\"` in `App.ParseArguments`", APP_OPTION))?,
    ))
}

/// Members of the enum named `name`, with the file that declares it.
pub fn enum_rows(tree: &SourceTree, name: &str) -> Result<(String, Vec<EnumMember>), ScanError> {
    let parts: Vec<_> = tree
        .require(name)?
        .into_iter()
        .filter(|part| part.decl.keyword == "enum")
        .collect();
    match parts.as_slice() {
        [part] => Ok((
            part.source.path.clone(),
            decl::enum_members(part.source, part.decl.body.clone())?,
        )),
        _ => Err(missing(
            &format!("exactly one enum `{name}` ({} found)", parts.len()),
            "the reference tree",
        )),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn files() -> Vec<(&'static str, &'static str)> {
        vec![
            (
                DRAG_ACTION_TABLE,
                r#"public class DragActionTable {
                    static DragActionTable() => Current = new DragActionTable();
                    public const string GestureDragActionName = "Gesture";
                    private DragActionTable() {
                        var list = new List<DragAction>() { new MoveDragAction(), new GestureDragAction(GestureDragActionName), new NamedDragAction("Other") };
                    }
                }"#,
            ),
            (
                DRAG_ACTION_PARAMETERS,
                r#"public partial class DragActionParameter { }
                public partial class SensitiveDragActionParameter : DragActionParameter {
                    private double _sensitivity = 1.0;
                    public double Sensitivity { get { return _sensitivity; } set { SetProperty(ref _sensitivity, value); } }
                }
                public partial class MoveDragActionParameter : DragActionParameter {
                    private bool _isInertiaEnabled = true;
                    public bool IsInertiaEnabled { get { return _isInertiaEnabled; } set { SetProperty(ref _isInertiaEnabled, value); } }
                }
                public partial class MoveScaleDragActionParameter : SensitiveDragActionParameter {
                    private bool _isInertiaEnabled = true;
                    public bool IsInertiaEnabled { get { return _isInertiaEnabled; } set { SetProperty(ref _isInertiaEnabled, value); } }
                }
                public sealed class JsonDragActionParameterConverter {
                    private const string _typeNamePostfix = "DragActionParameter";
                    private readonly static JsonDerivedTypeData[] _knownTypes = [
                        new(typeof(MoveScaleDragActionParameter)),
                        new(typeof(MoveDragActionParameter)),
                        new(typeof(SensitiveDragActionParameter)),
                    ];
                }"#,
            ),
            (
                "NeeView/MouseInput/DragActions/MoveDragAction.cs",
                r#"public class MoveDragAction : DragAction {
                    public MoveDragAction() {
                        Note = TextResources.GetString("DragActionType.Move");
                        DragKey = new DragKey("LeftButton");
                        DragActionCategory = DragActionCategory.Point;
                        ParameterSource = new DragActionParameterSource(typeof(MoveDragActionParameter));
                    }
                    private class ActionControl : NormalDragActionControl { }
                }"#,
            ),
            (
                "NeeView/MouseInput/DragActions/GestureDragAction.cs",
                "public class GestureDragAction : DragAction { public GestureDragAction(string name) : base(name) { IsLocked = true; DragKey = new DragKey(\"RightButton\"); } }",
            ),
            (
                "NeeView/MouseInput/DragActions/NamedDragAction.cs",
                "public class NamedDragAction : DragAction { }",
            ),
            (
                "NeeView/MouseInput/DragActions/LoupeDragAction.cs",
                "public class LoupeDragAction : DragAction { public LoupeDragAction() { DragKey = new DragKey(); } }",
            ),
            (
                "NeeView/SidePanels/History/HistoryPanel.cs",
                "public class HistoryPanel : ObservableObject, IPanel { }",
            ),
            (
                "NeeView/SidePanels/IPanel.cs",
                "public interface IPanel { } public class Helper { }",
            ),
            (
                "NeeView/Script/CommandHost.cs",
                r#"public class CommandHost {
                    [WordNodeMember] public BookAccessor Book { get; }
                    [WordNodeMember] public IDictionary<string, object> Values => _values;
                    public DebugAccessor Debug { get; }
                    [WordNodeMember] [Obsolete("no used"), Alternative(nameof(Book), 39)] public object? Pagemark { get { return null; } }
                    [WordNodeMember] public void ShowMessage(string message) { }
                    [WordNodeMember] public bool ShowDialog(string title, string message = "", int commands = 0) { return true; }
                    [WordNodeMember] public bool ShowDialog(string title) => true;
                    [WordNodeMember] internal void Hidden() { }
                    internal void SetArgs(List<object> args) { }
                }"#,
            ),
            (
                "NeeView/Script/BookAccessor.cs",
                "[WordNodeMember] public class BookAccessor { [WordNodeMember] public string? Path => _path; [WordNodeMember] public double Scale { get; set; } }",
            ),
            (
                SUSIE_CONTRACT,
                "public interface IRemoteSusiePlugin { void Initialize(string pluginFolder, List<SusiePluginInfo> plugins); SusiePluginInfo? GetImagePlugin(string fileName, byte[] buff); }",
            ),
            (
                "NeeView/System/Environment.cs",
                "public static partial class Environment { public static string SolutionName => \"NeeView\"; }",
            ),
            (
                SAVE_DATA_PROFILE,
                r#"public static class SaveDataProfile {
                    public const string UserSettingFileName = "UserSetting.json";
                    public const string HistoryFileName = "History.json";
                    public const string BookmarkFileName = "Bookmark.json";
                    public const string PagemarkFileName = "Pagemark.json";
                    public const string FolderConfigFileName = "Foldres.json";
                    public const string QuickAccessFileName = "QuicAccess.json";
                    public const string CustomThemeFolder = "Themes";
                    public const string PlaylistsFolder = "Playlists";
                    public const string ScriptsFolder = "Scripts";
                    public static string DefaultHistoryFilePath => Path.Combine(Environment.LocalApplicationDataPath, HistoryFileName);
                }"#,
            ),
            (
                "NeeView/BookHistory/BookHistoryCollection.cs",
                "public partial class BookHistoryCollectionMemento { public static string FormatName => Environment.SolutionName + \".History\"; }",
            ),
            (
                "NeeView/Bookamrk/BookmarkCollection.cs",
                "public class BookmarkCollectionMemento { public static string FormatName => Environment.SolutionName + \".Bookmark\"; }",
            ),
            (
                "NeeView/FolderConfig/FolderConfigCollection.cs",
                "public class FolderConfigCollectionMemento { public static string FormatName { get; } = Environment.SolutionName + \".Folders\"; }",
            ),
            (
                "NeeView/SidePanels/Bookshelf/QuickAccessCollection.cs",
                "public class QuickAccessCollectionMemento { public static string FormatName { get; } = Environment.SolutionName + \".QuickAccess\"; }",
            ),
            (
                "NeeView/Playlist/PlaylistSource.cs",
                "public partial class PlaylistSource { public static string FormatName => Environment.SolutionName + \".Playlist\"; public static readonly FormatVersion FormatVersion = new(FormatName, 2, 0, 1); }",
            ),
            (
                "NeeView/Archiver/PlaylistArchive.cs",
                "public class PlaylistArchive { public const string Extension = \".nvpls\"; }",
            ),
            (
                "NeeView/Config/PlaylistConfig.cs",
                r#"public class PlaylistConfig {
                    public string DefaultPlaylist => string.IsNullOrEmpty(PlaylistFolder) ? "" : System.IO.Path.Combine(PlaylistFolder, "Default.nvpls");
                    public string PagemarkPlaylist => string.IsNullOrEmpty(PlaylistFolder) ? "" : System.IO.Path.Combine(PlaylistFolder, "Pagemark.nvpls");
                }"#,
            ),
            (
                "NeeView/Styles/ThemeManager.cs",
                "public class ThemeManager { public static List<ThemeSource> CollectCustomThemes() { return directory.GetFiles(\"*.json\").ToList(); } }",
            ),
            (
                "NeeView/Styles/ThemeProfile.cs",
                "public class ThemeProfile { static ThemeProfile() { Default = Create(); } public ThemeProfile() { Format = new FormatVersion(Environment.SolutionName + \".Theme\", 1, 0, 0); Colors = new(); } }",
            ),
            (
                "NeeView/Script/ScriptCommandSource.cs",
                crate::ledger::commands::tests::SCRIPT_SOURCE,
            ),
            (
                "NeeView/Database/Database.cs",
                "public partial class Database { public static string ThumbnailCacheFileName => \"Cache.db\"; }",
            ),
            (
                APP_OPTION,
                r#"public class CommandLineOption {
                    [OptionMember("h", "help", Default = "true", HelpText = "AppOption.IsHelp")]
                    public bool IsHelp { get; set; }
                    [OptionMember(null, "window", HasParameter = true, RequireParameter = true)]
                    public WindowStateOption? WindowState { get; set; }
                    [OptionValues]
                    public List<string> Values { get; set; } = new List<string>();
                    public QueryPath? FolderListQuery { get; private set; }
                }
                public partial class App {
                    public static CommandLineOption ParseArguments(string[] args) {
                        const string scheme = "neeview-open:";
                        return option;
                    }
                }"#,
            ),
        ]
    }

    fn tree() -> SourceTree {
        SourceTree::from_texts(files())
    }

    fn error_with(
        path: &str,
        from: &str,
        to: &str,
        run: impl Fn(&SourceTree) -> Option<ScanError>,
    ) -> String {
        let patched: Vec<(&str, String)> = files()
            .into_iter()
            .map(|(name, text)| {
                (
                    name,
                    if name == path {
                        text.replace(from, to)
                    } else {
                        text.to_owned()
                    },
                )
            })
            .collect();
        assert!(
            patched.iter().zip(files()).any(|(new, old)| new.1 != old.1),
            "{from}"
        );
        let tree =
            SourceTree::from_texts(patched.iter().map(|(name, text)| (*name, text.as_str())));
        run(&tree)
            .map(|error| error.to_string())
            .unwrap_or_default()
    }

    #[test]
    fn drag_actions_list_the_table_first_then_unregistered_classes() {
        let found = drag_actions(&tree()).unwrap();
        let summary: Vec<_> = found
            .iter()
            .map(|a| (a.name.as_str(), a.default_key.as_str(), a.in_table))
            .collect();
        assert_eq!(
            summary,
            [
                ("Move", "LeftButton", true),
                ("Gesture", "RightButton", true),
                ("Other", "", true),
                ("Loupe", "", false)
            ]
        );
        assert_eq!(
            (found[0].parameter.as_deref(), found[0].category.as_deref()),
            (Some("MoveDragActionParameter"), Some("Point"))
        );
        assert_eq!(
            found[3].source,
            "NeeView/MouseInput/DragActions/LoupeDragAction.cs"
        );
    }

    #[test]
    fn drag_action_anchors_are_required() {
        let run = |tree: &SourceTree| drag_actions(tree).err();
        let move_action = "NeeView/MouseInput/DragActions/MoveDragAction.cs";
        for (path, from, to, expected) in [
            (
                DRAG_ACTION_TABLE,
                "private DragActionTable() {",
                "private void Fill() {",
                "instance constructor",
            ),
            (
                DRAG_ACTION_TABLE,
                "new List<DragAction>()",
                "new Bag()",
                "no `new List<DragAction>() {`",
            ),
            (
                DRAG_ACTION_TABLE,
                "(GestureDragActionName)",
                "(Compute())",
                "is not a string constant",
            ),
            (
                DRAG_ACTION_TABLE,
                "new MoveDragAction()",
                "new MoveAction()",
                "type `MoveAction`",
            ),
            (
                move_action,
                "typeof(MoveDragActionParameter)",
                "factory",
                "ParameterSource without typeof",
            ),
        ] {
            let message = error_with(path, from, to, run);
            assert!(message.contains(expected), "{from}: {message}");
        }
        let renamed = error_with(
            DRAG_ACTION_TABLE,
            "new MoveDragAction()",
            "new Helper()",
            |tree| drag_actions(tree).err(),
        );
        assert!(renamed.contains("`DragAction` suffix"), "{renamed}");
    }

    #[test]
    fn panels_are_the_classes_that_implement_the_panel_interface() {
        let found = panels(&tree()).unwrap();
        assert_eq!(
            found,
            [Panel {
                class: "HistoryPanel".to_owned(),
                source: "NeeView/SidePanels/History/HistoryPanel.cs".to_owned()
            }]
        );
        let none = error_with(
            "NeeView/SidePanels/History/HistoryPanel.cs",
            ", IPanel",
            "",
            |tree| panels(tree).err(),
        );
        assert!(none.contains("classes implementing `IPanel`"), "{none}");
    }

    #[test]
    fn script_api_keeps_public_annotated_members_and_merges_overloads() {
        let found = script_api(&tree()).unwrap();
        let summary: Vec<_> = found
            .iter()
            .map(|m| (m.class.as_str(), m.name.as_str(), m.kind, m.writable))
            .collect();
        assert_eq!(
            summary,
            [
                ("BookAccessor", "Path", "property", false),
                ("BookAccessor", "Scale", "property", true),
                ("CommandHost", "Book", "property", false),
                ("CommandHost", "Values", "property", false),
                ("CommandHost", "Pagemark", "property", false),
                ("CommandHost", "ShowMessage", "method", false),
                ("CommandHost", "ShowDialog", "method", false),
            ]
        );
        assert_eq!(found[3].ty, "IDictionary<string, object>");
        assert_eq!(
            found[4].obsolete,
            Some(Obsolete {
                alternative: Some("Book".to_owned()),
                since: Some(39),
                forwards_to: None,
                forwards_null: None
            })
        );
        assert_eq!(
            found[6].signatures,
            [
                "(string title, string message = \"\", int commands = 0)",
                "(string title)"
            ]
        );
        let none = error_with(
            "NeeView/Script/CommandHost.cs",
            "class CommandHost",
            "class Host",
            |tree| script_api(tree).err(),
        );
        assert!(none.contains("members of `CommandHost`"), "{none}");
    }

    #[test]
    fn susie_contract_lists_interface_methods() {
        let found = susie_contract(&tree()).unwrap();
        let summary: Vec<_> = found
            .iter()
            .map(|m| (m.name.as_str(), m.ty.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                ("Initialize", "void"),
                ("GetImagePlugin", "SusiePluginInfo?")
            ]
        );
        assert_eq!(
            found[0].signatures,
            ["(string pluginFolder, List<SusiePluginInfo> plugins)"]
        );
    }

    #[test]
    fn save_files_carry_their_format_names_and_legacy_status() {
        let found = save_files(&tree()).unwrap();
        let summary: Vec<_> = found
            .iter()
            .map(|f| (f.name.as_str(), f.format.as_deref(), f.read))
            .collect();
        assert_eq!(
            summary,
            [
                ("UserSetting.json", Some("NeeView"), true),
                ("History.json", Some("NeeView.History"), true),
                ("Bookmark.json", Some("NeeView.Bookmark"), true),
                ("Pagemark.json", None, false),
                ("Foldres.json", Some("NeeView.Folders"), true),
                ("QuicAccess.json", Some("NeeView.QuickAccess"), true),
                ("Playlists/*.nvpls", Some("NeeView.Playlist/2.0.1"), true),
                (
                    "Playlists/Default.nvpls",
                    Some("NeeView.Playlist/2.0.1"),
                    true
                ),
                (
                    "Playlists/Pagemark.nvpls",
                    Some("NeeView.Playlist/2.0.1"),
                    true
                ),
                ("Themes/*.json", Some("NeeView.Theme/1.0.0"), true),
                ("Scripts/*.nvjs", None, true),
                ("Cache.db", None, true),
            ]
        );
    }

    #[test]
    fn save_file_anchors_are_required() {
        let run = |tree: &SourceTree| save_files(tree).err();
        for (path, from, to, expected) in [
            (
                "NeeView/System/Environment.cs",
                "\"NeeView\"",
                "Name",
                "literal constant `Environment.SolutionName`",
            ),
            (
                SAVE_DATA_PROFILE,
                "const string",
                "static string",
                "`*FileName` string constants",
            ),
            (
                SAVE_DATA_PROFILE,
                "PlaylistsFolder",
                "ListsFolder",
                "string constant `PlaylistsFolder`",
            ),
            (
                "NeeView/Bookamrk/BookmarkCollection.cs",
                "FormatName",
                "Name",
                "literal constant `BookmarkCollectionMemento.FormatName`",
            ),
            (
                "NeeView/Playlist/PlaylistSource.cs",
                "2, 0, 1",
                "Version",
                "FormatVersion = new(FormatName, major, minor, build)",
            ),
            (
                "NeeView/Config/PlaylistConfig.cs",
                "Default.nvpls",
                "Default.txt",
                "string ending in `.nvpls` in `PlaylistConfig.DefaultPlaylist`",
            ),
            (
                "NeeView/Styles/ThemeManager.cs",
                "*.json",
                "*.xml",
                "string ending in `.json`",
            ),
            (
                "NeeView/Styles/ThemeProfile.cs",
                "1, 0, 0",
                "Current",
                "`new FormatVersion(name, major, minor, build)`",
            ),
        ] {
            let message = error_with(path, from, to, run);
            assert!(message.contains(expected), "{from}: {message}");
        }
    }

    #[test]
    fn cli_options_keep_attribute_settings_and_the_protocol_prefix() {
        let (options, scheme) = cli(&tree()).unwrap();
        assert_eq!(scheme, "neeview-open:");
        let help = &options[0];
        assert_eq!(
            (help.long.as_str(), help.short.as_deref(), help.ty.as_str()),
            ("help", Some("h"), "bool")
        );
        assert_eq!(
            help.settings,
            [
                ("Default".to_owned(), "true".to_owned()),
                ("HelpText".to_owned(), "AppOption.IsHelp".to_owned())
            ]
        );
        let window = &options[1];
        assert_eq!(
            (window.long.as_str(), window.short.as_deref()),
            ("window", None)
        );
        assert_eq!(
            window.settings[1],
            ("RequireParameter".to_owned(), "true".to_owned())
        );
        assert_eq!(
            (options[2].long.as_str(), options[2].ty.as_str()),
            ("", "List<string>")
        );
        assert_eq!(options.len(), 3);

        let run = |tree: &SourceTree| cli(tree).err();
        for (from, to, expected) in [
            (
                "OptionMember(\"h\", \"help\"",
                "OptionMember(\"h\", Long",
                "OptionMember without a long name",
            ),
            ("Option", "Choice", "type `CommandLineOption`"),
            ("scheme =", "prefix =", "`scheme = \"...\"`"),
        ] {
            let message = error_with(APP_OPTION, from, to, run);
            assert!(message.contains(expected), "{from}: {message}");
        }
        let empty = error_with(APP_OPTION, "[OptionMember", "[Other", run)
            + &error_with(APP_OPTION, "[OptionValues]", "", run);
        assert!(
            empty.is_empty() || empty.contains("OptionMember"),
            "{empty}"
        );
    }

    #[test]
    fn enum_rows_require_exactly_one_declaration() {
        let tree = SourceTree::from_texts([
            ("a.cs", "enum One { A, B } enum Two { A } class Two { }"),
            ("b.cs", "enum Dup { A }"),
            ("c.cs", "enum Dup { B }"),
        ]);
        let (source, members) = enum_rows(&tree, "One").unwrap();
        assert_eq!((source.as_str(), members.len()), ("a.cs", 2));
        assert_eq!(enum_rows(&tree, "Two").unwrap().1.len(), 1);
        assert!(
            enum_rows(&tree, "Dup")
                .unwrap_err()
                .to_string()
                .contains("exactly one enum `Dup` (2 found)")
        );
        assert!(
            enum_rows(&tree, "None")
                .unwrap_err()
                .to_string()
                .contains("type `None`")
        );
    }

    #[test]
    fn drag_parameters_extracts_all_three_types_with_inherited_properties() {
        let mut enums = Enums::new();
        let params = drag_parameters(&tree(), &mut enums).unwrap();
        let keys: Vec<&str> = params.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(keys, ["MoveScale", "Move", "Sensitive"]);
        let move_scale = &params[0].1;
        assert_eq!(move_scale.class, "MoveScaleDragActionParameter");
        let props: Vec<(&str, &str)> = move_scale
            .properties
            .iter()
            .map(|p| (p.name.as_str(), p.ty.as_str()))
            .collect();
        assert_eq!(
            props,
            [("Sensitivity", "double"), ("IsInertiaEnabled", "bool")]
        );
        assert_eq!(params[1].1.class, "MoveDragActionParameter");
        assert_eq!(params[1].1.properties.len(), 1);
        assert_eq!(params[2].1.class, "SensitiveDragActionParameter");
        assert_eq!(params[2].1.properties.len(), 1);

        let message = error_with(DRAG_ACTION_PARAMETERS, "_knownTypes", "_missing", |tree| {
            drag_parameters(tree, &mut Enums::new()).err()
        });
        assert!(message.contains("_knownTypes"), "{message}");
    }
}
