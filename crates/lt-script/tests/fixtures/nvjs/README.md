# `.nvjs` report fixtures

No file here comes from NeeView. Each is our own script, written to use the
members NeeView 46.3's `SampleScripts/` use (`ref/NeeView`, tag 46.3, commit
`686a433`, fetched by `scripts/fetch-neeview-ref.sh`), with header tags that
`Script/ScriptCommandSource.cs` reads.

| File | Pattern it exercises |
| --- | --- |
| `OnPageChanged.nvjs` | the visible page, a CLR file check and a setting write in the page-change event |
| `OnBookLoaded.nvjs` | a regular expression on the book path, command parameter and shortcut writes, and a book setting |
| `Startup.nvjs` | a patched command and setting writes in the command-line example, which is not the `OnStartup` event |
| `VolumeStep.nvjs` | arguments, a setting written and read back to clamp it, and a message |
| `Transfer.nvjs` | a file move, an external program, a dialog and the engine globals |
| `Elsewhere.nvjs` | a settings save, a patched external-program command, a toast and the bookshelf |
