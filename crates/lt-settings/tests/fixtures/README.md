# NeeView import fixtures

No file here was written by NeeView. There is no Windows machine in the loop, so each profile
was typed by hand from the serializer code of the pinned source (`ref/NeeView`, tag 46.3, commit
`686a433`, fetched by `scripts/fetch-neeview-ref.sh`). Replace or extend them with a consented,
redacted real backup once one exists; the oracle procedure in `docs/oracle/` produces such files.

Writer facts used for every file (`NeeView/SaveData/UserSettingTools.cs`,
`CreateCommonSerializerOptions`): indented JSON, enumerations as member names, non-ASCII text
unescaped, `DateTime` in ISO 8601 with seven fractional digits and the local UTC offset, and a
leading `Format` stamp `Name/major.minor.build`. The build number 46.3 writes is not known
without a real file; the fixtures use `0`. Nothing the importer does depends on a build number
above 46.0.4209.

## `neeview-46.3/`: what 46.3 writes

| File | Derived from |
| --- | --- |
| `UserSetting.json` | `UserSetting` (`SaveData/UserSetting.cs`) with trimming on: `Config` holds only non-default properties (`Config/DiffJsonConverter.cs`), `Commands` only commands that differ from the preset defaults plus every clone (`CommandTable.CreateCommandCollectionMemento`), each as a `CommandElementMemento` with null members omitted. Clone names are `Name:N` (`Command/CommandNameSource.cs`), script commands `Script_<file>` (`Command/Commands/ScriptCommand.cs`), parameters are `{"$type": <class minus "CommandParameter">, …}` (`Command/CommandParameters.cs`). `DragActions` entries are `DragActionMemento` (`MouseInput/DragAction.cs`). |
| `History.json` | `BookHistoryCollectionMemento` and `BookHistoryMemento` (`BookHistory/`): items newest first, each `Path`, `LastAccessTime`, `Page`, `Props`. `Props` is `BookMemento.ToPropertiesString` (`Book/BookMemento.cs`): space-separated, default members omitted. |
| `Bookmark.json` | `BookmarkCollectionMemento` and `BookmarkNode` (`Bookamrk/BookmarkCollection.cs`): the root is a nameless folder; a node is a folder exactly when it has `Children`; a leaf has `Path`, optional `Name`, `Page`, `Props`, `Invalid`. |
| `Foldres.json` | `FolderConfigCollectionMemento` and `FolderConfigUnit` (`FolderConfig/FolderConfigCollection.cs`), ordered by `Place`; `Parameter` is `FolderParameterMemento` (`SidePanels/Bookshelf/FolderParameter.cs`). |
| `QuicAccess.json` | `QuickAccessCollectionMemento` and `QuickAccessTreeNode` (`SidePanels/Bookshelf/QuickAccessCollection.cs`); a path may end in `?search=<words>` (`QueryPath.cs`). |
| `Playlists/Default.nvpls` | `PlaylistSource` and `PlaylistSourceItem` (`Playlist/`), format `NeeView.Playlist/2.0.1`. |
| `Scripts/*.nvjs` | Our own scripts. Their header tags are the ones `Script/ScriptCommandSource.cs` reads. |
| `Themes/Paper.json` | Our own theme stub; the importer only lists theme files. |

The backup ZIP is not checked in. Tests build it from this directory with the entry names
`SaveData/Exporter.cs` produces: root files by name, folder files as `Playlists\<file>`,
`Themes\<file>`, `Scripts\<file>` with a backslash.

## `neeview-legacy/`: what 46.3 still reads from older versions

These files hold the retired members the 46.3 readers accept. They show the importer's version
steps; they are not a byte-level claim about what a particular old release wrote.

| File | Derived from |
| --- | --- |
| `UserSetting.json` | Stamp `NeeView/38.3.0`, so every step of `SaveData/UserSettingValidator.cs` applies: untrimmed command mementos, retired command names, `{"Type": …, "Value": …}` parameters (`JsonCommandParameterConverter.ReadLegacy`), language names, the `WindowTittle` alias and the ignored `Pagemark` property (`Config/Config.cs`), `Panels.IsVisibleItemsCount` (`Config/PanelsConfig.cs`), `$Name` title placeholders (`MainWindow/TitleStringValidator.cs`). |
| `History.json` | `Books`, `Folders` and `SearchHistory`, the obsolete members of `BookHistoryCollectionMemento`, with `BookMemento` objects as 46.3 deserialises them. |
| `Bookmark.json` | `Books` and `QuickAccess`, the obsolete members of `BookmarkCollectionMemento`; leaves carry the `EntryTime` they had before 46. |
| `Pagemark.json` | `PagemarkCollection.Memento` and `PagemarkNode` of NeeView 39.5 (tag `39.5`, commit `bb4cb2a`, `NeeView/SidePanels/Pagemark/PagemarkCollection.cs`). 46.3 has no reader for this file. |
| `Playlists/Old.nvpls` | `PlaylistSourceV1` (`Playlist/PlaylistSourceV1.cs`): format `NeeViewPlaylist.1`, items are plain strings. |

## `mini-schema.json`

A hand-sized stand-in for `crates/lt-settings/data/neeview-46.3-schema.json`, in the same shape,
for unit tests that need a few properties and commands and must not change when the generated
schema does.
