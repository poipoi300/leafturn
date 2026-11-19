// UNTESTED: written from NeeView 46.3 source, never executed.
//
// Shared helpers for driver.nvjs and OnPageChanged.nvjs. Load with include("observe.js").
// include() resolves relative to the including script's directory and evaluates in the
// same engine, so these functions become globals (NeeView/Script/JavascriptEngine.cs:70-93,191-199).

// Appends one line to a UTF-8 file.
// Assumption: Jint resolves System.IO through the core library. Upstream's own
// SampleScripts/OnPageChanged.nvjs calls System.IO.File.Exists, so reads work; writes are unproven.
function ltWriteLine(file, text) {
    System.IO.File.AppendAllText(file, text + "\r\n");
}

// Everything the script API exposes about the current view. The page half is NOT here:
// ViewPageAccessor has Index, Path, RawPath, Width, Height and no part
// (NeeView/Script/ViewPageAccessor.cs:10-28). Halves come from ltExportView and the window title.
function ltObserve() {
    var book = nv.Book;
    var view = [];
    var pages = book.ViewPages;
    for (var i = 0; i < pages.length; i++) {
        var p = pages[i];
        view.push({
            index: p.Index,
            path: String(p.Path),
            raw_path: String(p.RawPath),
            width: p.Width,
            height: p.Height
        });
    }
    var c = book.Config;
    return {
        book: book.Path == null ? null : String(book.Path),
        page_count: book.Pages.length,
        view: view,
        setting: {
            ViewPageSize: c.ViewPageSize,
            BookReadOrder: String(c.BookReadOrder),
            IsSupportedDividePage: c.IsSupportedDividePage,
            IsSupportedSingleFirstPage: c.IsSupportedSingleFirstPage,
            IsSupportedSingleLastPage: c.IsSupportedSingleLastPage,
            IsSupportedWidePage: c.IsSupportedWidePage,
            IsRecursiveFolder: c.IsRecursiveFolder,
            SortMode: String(c.SortMode),
            AutoRotate: String(c.AutoRotate),
            BaseScale: c.BaseScale,
            EffectProfileId: c.EffectProfileId
        }
    };
}

// Exports what the main view shows as a PNG whose NAME carries page number and half:
//   <prefix>_1_p003R.png            one content; half suffix is L, R or empty for a whole page
//   <prefix>_2_p004-p003.png        two contents, physical left then physical right
// The name placeholders are NeeView's own (NeeView/ExportImage/ExportFileNameFormat.cs:58-114);
// a set ExportFolder suppresses the save dialog (NeeView/ExportImage/ExportImageProcedure.cs:50).
// Returns Execute()'s result: false when the command cannot run (no book).
function ltExportView(dir, prefix) {
    return nv.Command.ExportImage.Patch({
        "Mode": "View",
        "HasBackground": false,
        "IsOriginalSize": false,
        "IsDotKeep": false,
        "ExportFolder": dir,
        "FileNameFormat1": prefix + "_1_p{Page:000}{Part}",
        "FileNameFormat2": prefix + "_2_p{PageL:000}{PartL}-p{PageR:000}{PartR}",
        "FileFormat": "Png",
        "IsShowToast": false,
        "OverwriteMode": "AddNumber"
    }).Execute();
}

// The export runs asynchronously after Execute() returns; wait for the file.
function ltWaitForFile(dir, prefix, timeoutMs) {
    var waited = 0;
    while (waited < timeoutMs) {
        var files = System.IO.Directory.GetFiles(dir, prefix + "_*");
        if (files.Length > 0) {
            return String(System.IO.Path.GetFileName(files[0]));
        }
        sleep(50);
        waited += 50;
    }
    return null;
}

function ltPad(n) {
    var s = String(n);
    while (s.length < 4) {
        s = "0" + s;
    }
    return s;
}
