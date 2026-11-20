# RFC 0001 · Stable command IDs

Issue #24 · Applies to the command ID API in PLAN §11.

## Identity and compatibility

Leafturn serializes built-in command IDs as case-sensitive dotted names such as
`page.next`. Each registered ID has a Rust enum variant. Bindings, the palette
and replay share that ID. A published spelling keeps its meaning across
releases. A rename keeps the old spelling readable and writes the canonical
one. New IDs and changes in meaning require an RFC.

A saved command reference can also carry a clone number or a script reference.
These fields stay separate from the dotted ID. The NeeView replay resolver
reads the original PascalCase names, the actual colon clone spelling
(`Name:N`), and the `Script_<file stem>` family, including script clones.
Retired names keep their upstream successor when one exists. The empty string
used by NeeView binding editors is an unbound slot. It has no command ID.

The Phase 1 registry defines the actions their owning features can dispatch,
with parameters, pair links, default binding metadata, availability, checked
state and on-screen display policy. The resolver also identifies names slated
for a later phase and names with no supported action. Clone and script
references are recorded as metadata in Phase 1. An invocation needs a
registered action and an enabled result from the current reader state.

## Binding defaults

Leafturn's default arrows turn toward the indicated screen edge. Logical IDs
such as `page.next` and `page.previous` continue to follow reading order.
The NeeView preset retains upstream's logical page IDs, three input schemes and
two read-order variants. Its source is NeeView 46.3 at
`686a43362dc4b3c9f2ea014240dbba2d0e9fbcaa`, especially
`NeeView/Command/CommandTable.cs`, `CommandNameSource.cs` and the constructors
under `NeeView/Command/Commands/`. Retired-name evidence also comes from
`NeeView/SaveData/UserSettingValidator.cs`. Script names and event stems come
from `NeeView/Script/ScriptCommandSource.cs`.
