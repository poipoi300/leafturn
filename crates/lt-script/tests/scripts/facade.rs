//! The `nv` facade: what a script reads, what it may change, the sandbox
//! around it and the limits on one batch.

use std::sync::Arc;
use std::time::Duration;

use lt_command::{
    Argument, Background, CommandId, Direction, LineBreakStop, ScriptEvent, ScrollPage,
    ScrollPattern, ToggleMode, resolve_neeview,
};
use lt_core::{book_setting::ReadOrder, stretch::StretchCycle};
use lt_script::{
    Batch, Call, CancelToken, Coordinator, Grant, IntegerRule, Limits, NumberRule, Operation,
    Outcome, ReviewError, Scalar, Script, ScriptError, ScriptHost, Setting, Snapshot, Trigger,
    UndeclaredGrant,
};

use crate::common::{config, probe, probe_in, snapshot, snapshot_with};

const FAILS: &str = "local function fails(run, expected)\n\
    local ok, message = pcall(run)\n\
    assert(not ok, expected)\n\
    assert(string.find(tostring(message), expected, 1, true), tostring(message))\n\
end\n";

fn completed(operations: usize) -> Outcome {
    Outcome::Completed { operations }
}

/// Runs `body` after the header line `header`, with `fails` defined.
fn run(header: &str, body: &str) -> (Outcome, Vec<Operation>) {
    probe(
        &format!("{header}\n{FAILS}{body}"),
        Vec::new(),
        Limits::default(),
    )
}

#[test]
fn the_sandbox_keeps_safe_libraries_and_read_only_globals() {
    let (outcome, _) = run(
        "",
        "for _, name in {'require', 'loadstring', 'getfenv', 'setfenv', 'print', 'collectgarbage',\n\
             'gcinfo', 'newproxy', 'os', 'io', 'debug', 'coroutine', 'buffer', 'dofile', 'loadfile'} do\n\
             assert(_G[name] == nil, name)\n\
         end\n\
         assert(string.rep and table.concat and math.floor and utf8.char and bit32.band and typeof)\n\
         fails(function() string.upper = nil end, 'readonly')\n\
         fails(function() nv.Book = nil end, 'readonly')\n\
         fails(function() nv.Args[1] = 'x' end, 'readonly')\n\
         fails(function() nv.Environment.NeeViewCompat = '0' end, 'readonly')\n\
         assert(nv.Environment.NeeViewCompat == '46.3')\n\
         assert(getmetatable(nv.Book) == false and getmetatable(nv.Config) == false)\n\
         assert(getmetatable(nv) == nil and getmetatable(nv.Args) == nil)\n\
         fails(function() return vector.create(1, 2, 3) end, 'attempt to index nil')\n\
         fails(function() return buffer.create(4) end, 'attempt to index nil')\n\
         shadow = 1\n\
         assert(shadow == 1)\n\
         local ok, first, second = pcall(function(x) return x, 2 end, 1)\n\
         assert(ok and first == 1 and second == 2)\n\
         local reason = {}\n\
         local failed, value = pcall(error, reason)\n\
         assert(not failed and value == reason)\n\
         local caught, message = xpcall(function() error('boom', 0) end, function(e) return 'handled ' .. e end)\n\
         assert(not caught and message == 'handled boom')\n\
         assert(select(2, xpcall(function(x) return x end, error, 7)) == 7)\n\
         local recovered, why = xpcall(error, function() error('again') end)\n\
         assert(not recovered and why == 'error in error handling')\n\
         local _, located = pcall(function() xpcall(function() end, 42) end)\n\
         local argument = [[^Probe:%d+: invalid argument #2 to 'xpcall' %(function expected, got number%)$]]\n\
         assert(string.find(located, argument), located)\n",
    );
    assert_eq!(outcome, completed(0));
    assert_eq!(lt_script::NEEVIEW_COMPAT, "46.3");
}

#[test]
fn the_book_and_its_pages_read_the_snapshot() {
    let (outcome, _) = run(
        "",
        "assert(nv.Book.Path == '/books/Volume 1.cbz')\n\
         assert(nv.Book.IsNew and not nv.Book.IsMedia and not nv.Book.IsBookmarked)\n\
         assert(#nv.Book.Pages == 10 and #nv.Book.ViewPages == 2)\n\
         local page = nv.Book.Pages[10]\n\
         assert(page.Index == 9 and page.Path == '/books/Volume 1.cbz/009.jpg')\n\
         assert(page.RawPath == '009.jpg' and page.Size == 1009 and page.IsBook == false)\n\
         assert(page.Width == nil and page.Height == nil)\n\
         local view = nv.Book.ViewPages[2]\n\
         assert(view.Index == 3 and view.Width == 1200 and view.Height == 1600)\n\
         assert(nv.Book.Pages[0] == nil and nv.Book.Pages[11] == nil)\n\
         assert(nv.Book.Pages[-1] == nil and nv.Book.Pages[1.5] == nil)\n\
         local count = 0\n\
         for position, item in nv.Book.Pages do\n\
             count += 1\n\
             assert(item.Index == position - 1)\n\
         end\n\
         assert(count == 10)\n\
         fails(function() return nv.Book.Pages.length end, 'take a position from 1 to their length (#), not \"length\"')\n\
         fails(function() return nv.Book.ViewPages[true] end, 'not boolean')\n\
         fails(function() nv.Book.Page(0) end, 'Page() is obsolete. Use Pages[] instead.')\n\
         fails(function() nv.Book:ViewPage(0) end, 'ViewPage() is obsolete. Use ViewPages[] instead.')\n",
    );
    assert_eq!(outcome, completed(0));
}

#[test]
fn without_a_book_the_book_reads_empty() {
    let empty = Snapshot {
        book: None,
        config: Arc::new(config()),
    };
    let source = "assert(nv.Book.Path == nil and not nv.Book.IsNew and not nv.Book.IsMedia)\n\
                  assert(not nv.Book.IsBookmarked and #nv.Book.Pages == 0)\n\
                  assert(#nv.Book.ViewPages == 0 and nv.Book.ViewPages[1] == nil)\n\
                  for _ in nv.Book.ViewPages do error('a page without a book') end\n";
    assert_eq!(
        probe_in(empty, source, Vec::new(), Limits::default()),
        (completed(0), Vec::new())
    );
}

#[test]
fn config_paths_require_values_in_the_snapshot() {
    let source = format!(
        "{FAILS}\n\
         fails(function() return nv.Config.Archive.Media.Volume end, 'nv.Config.Archive is not a setting')"
    );
    assert_eq!(
        probe_in(Snapshot::default(), &source, Vec::new(), Limits::default()),
        (completed(0), Vec::new())
    );
    assert_eq!(
        run(
            "",
            "fails(function() return nv.Config.View.BaseScale end, 'nv.Config.View.BaseScale is not a setting')"
        ),
        (completed(0), Vec::new())
    );
}

#[test]
fn runtime_keeps_alias_presets_distinct_from_explicit_parameters() {
    let (outcome, operations) = run(
        "-- @grant command",
        r#"
        assert(nv.Command.CloseApplication:Execute(nil) == nil)
        nv.Command.ToggleVisibleThumbnailList:Execute("Off")
        nv.Command.SetBackgroundCheck:Execute(nil)
        nv.Command.SetBackgroundCheckDark:Execute("White")
        nv.Command.ViewScrollRight:Execute()
        nv.Command.SetPageOrientationVertical:Execute()
        nv.Command.SetEffectProfile:Execute()
        fails(function() nv.Command["view.background.set"]:Execute("Check") end, 'does not take "Check"')
        fails(function() nv.Command["view.pan"]:Execute() end, "Missing(Pan)")
        fails(function() nv.Command["view.strip.orientation.set"]:Execute("Vertical") end, 'does not take "Vertical"')
        fails(function() nv.Command.SetEffectProfile:Execute(1) end, "does not take 1")
        fails(function() nv.Command["NextPage:2"]:Execute() end, "is a clone")
        fails(function() nv.Command.Script_Startup:Execute() end, "runs another script")
        "#,
    );
    let alias_default = |name| {
        Operation::Execute(
            resolve_neeview(name)
                .unwrap()
                .invocation(None)
                .unwrap()
                .unwrap(),
        )
    };
    let explicit =
        |id: CommandId, argument| Operation::Execute(id.spec().invocation(Some(argument)).unwrap());
    assert_eq!(outcome, completed(7));
    assert_eq!(
        operations,
        [
            alias_default("CloseApplication"),
            explicit(
                CommandId::ToggleFilmstrip,
                Argument::Toggle(ToggleMode::Off)
            ),
            alias_default("SetBackgroundCheck"),
            explicit(
                CommandId::SetBackground,
                Argument::Background(Background::White)
            ),
            alias_default("ViewScrollRight"),
            alias_default("SetPageOrientationVertical"),
            alias_default("SetEffectProfile"),
        ]
    );
}

#[test]
fn settings_take_their_own_type_and_read_back_what_the_run_wrote() {
    let (outcome, operations) = run(
        "-- @grant config",
        "         nv.Config.View.IsBaseScaleEnabled = false\n\
         nv.Config.Archive.Media.Volume = 1\n\
         nv.Config.SlideShow.SlideShowInterval = 2.5\n\
         nv.Config.System.SearchHistorySize = 12\n\
         nv.Config.ImageCustomSize.Size = '640,480'\n\
         nv.Config.Book.PageEndAction = 'Loop'\n\
         fails(function() nv.Config.View.IsBaseScaleEnabled = 1 end,\n\
             'nv.Config.View.IsBaseScaleEnabled takes a boolean, not 1')\n\
         fails(function() nv.Config.Archive.Media.Volume = 'loud' end, 'takes a finite number, not \"loud\"')\n\
         fails(function() nv.Config.Archive.Media.Volume = 0 / 0 end, 'takes a finite number, not NaN')\n\
         fails(function() nv.Config.System.SearchHistorySize = 1.5 end, 'takes a whole number, not 1.5')\n\
         fails(function() nv.Config.ImageCustomSize.Size = true end, 'takes UTF-8 text, not boolean')\n\
         fails(function() nv.Config.ImageCustomSize.Size = '\\255' end, 'takes UTF-8 text, not')\n\
         fails(function() nv.Config.Book.PageEndAction = 'Sideways' end,\n\
             'takes one of None, NextBook, Loop, SeamlessLoop, Dialog, not \"Sideways\"')\n\
         fails(function() nv.Config.Book.PageEndAction = 3 end, 'Dialog, not 3')\n\
         fails(function() nv.Config.Book.PageEndAction = '\\255' end, 'Dialog, not')\n\
         fails(function() nv.Config.View = 1 end, 'nv.Config.View is a section, not a setting')\n\
         fails(function() nv.Config.View.Nothing = 1 end, 'nv.Config.View.Nothing is not a setting')\n\
         fails(function() return nv.Config.Nothing end, 'nv.Config.Nothing is not a setting')\n\
         assert(nv.Config.View.IsBaseScaleEnabled == false and nv.Config.Archive.Media.Volume == 1)\n\
         assert(nv.Config.SlideShow.SlideShowInterval == 2.5 and nv.Config.System.SearchHistorySize == 12)\n\
         assert(nv.Config.ImageCustomSize.Size == '640,480' and nv.Config.Book.PageEndAction == 'Loop')\n\
         local section = nv.Config.ImageCustomSize\n\
         assert(section.IsEnabled == false)\n",
    );
    let set = |path: &str, value| Operation::SetConfig {
        path: path.to_owned(),
        value,
    };
    assert_eq!(outcome, completed(6));
    assert_eq!(
        operations,
        [
            set("View.IsBaseScaleEnabled", Scalar::Bool(false)),
            set("Archive.Media.Volume", Scalar::Number(1.0)),
            set("SlideShow.SlideShowInterval", Scalar::Number(2.5)),
            set("System.SearchHistorySize", Scalar::Integer(12)),
            set("ImageCustomSize.Size", Scalar::Text("640,480".to_owned())),
            set("Book.PageEndAction", Scalar::Text("Loop".to_owned())),
        ]
    );
}

#[test]
fn numeric_setting_writes_apply_setter_rounding_bounds_and_aggregation() {
    let custom = snapshot_with(&[
        (
            "BookSetting.BaseScale",
            Setting::number_with(
                20.0,
                NumberRule::NEEVIEW_ROUND.with_bounds(15.0, 50.0).unwrap(),
            ),
        ),
        (
            "System.SearchHistorySize",
            Setting::integer_with(8, IntegerRule::NONE.with_bounds(5, 100).unwrap()),
        ),
    ]);
    let source = format!(
        "-- @grant config\n{FAILS}\n\
         -- Midpoint round-half-to-even and negative-zero canonicalisation\n\
         nv.Config.Archive.Media.Volume = 0.000005\n\
         assert(nv.Config.Archive.Media.Volume == 0)\n\
         nv.Config.Archive.Media.Volume = 0.000015\n\
         assert(nv.Config.Archive.Media.Volume == 0.00002)\n\
         nv.Config.Archive.Media.Volume = 0.000025\n\
         assert(nv.Config.Archive.Media.Volume == 0.00002)\n\
         nv.Config.Archive.Media.Volume = -0.000001\n\
         assert(nv.Config.Archive.Media.Volume == 0 and tostring(nv.Config.Archive.Media.Volume) == '0')\n\
         -- Large finite values stay exact without overflow\n\
         nv.Config.Archive.Media.Volume = 100000000000003\n\
         assert(nv.Config.Archive.Media.Volume == 100000000000003)\n\
         nv.Config.Archive.Media.Volume = 1e305\n\
         assert(nv.Config.Archive.Media.Volume == 1e305)\n\
         -- Aggregation across repeated increments without floating-point drift\n\
         nv.Config.Archive.Media.Volume = 0.1\n\
         nv.Config.Archive.Media.Volume += 0.1\n\
         nv.Config.Archive.Media.Volume += 0.1\n\
         assert(nv.Config.Archive.Media.Volume == 0.3)\n\
         -- Lower-bound saturation followed by aggregation\n\
         nv.Config.SlideShow.SlideShowInterval = -5\n\
         assert(nv.Config.SlideShow.SlideShowInterval == 0.1)\n\
         nv.Config.SlideShow.SlideShowInterval += 1.0\n\
         assert(nv.Config.SlideShow.SlideShowInterval == 1.1)\n\
         -- Two-sided number clamping + rounding\n\
         nv.Config.BookSetting.BaseScale = 10.0\n\
         assert(nv.Config.BookSetting.BaseScale == 15.0)\n\
         nv.Config.BookSetting.BaseScale = 60.0\n\
         assert(nv.Config.BookSetting.BaseScale == 50.0)\n\
         nv.Config.BookSetting.BaseScale = 25.123456\n\
         assert(nv.Config.BookSetting.BaseScale == 25.12346)\n\
         -- Two-sided integer clamping, -0.0 acceptance, i64::MIN saturation, and out-of-range rejection\n\
         nv.Config.System.SearchHistorySize = -0.0\n\
         assert(nv.Config.System.SearchHistorySize == 5)\n\
         nv.Config.System.SearchHistorySize = -2^63\n\
         assert(nv.Config.System.SearchHistorySize == 5)\n\
         nv.Config.System.SearchHistorySize = 200\n\
         assert(nv.Config.System.SearchHistorySize == 100)\n\
         fails(function() nv.Config.System.SearchHistorySize = 2^63 end, 'takes a whole number')\n\
         fails(function() nv.Config.Archive.Media.Volume = math.huge end, 'takes a finite number')\n\
         fails(function() nv.Config.Archive.Media.Volume = -math.huge end, 'takes a finite number')\n\
         assert(nv.Config.Archive.Media.Volume == 0.3)\n"
    );
    let set = |path: &str, value| Operation::SetConfig {
        path: path.to_owned(),
        value,
    };
    let (outcome, operations) = probe_in(custom, &source, Vec::new(), Limits::default());
    assert_eq!(outcome, completed(17));
    assert_eq!(
        operations,
        [
            set("Archive.Media.Volume", Scalar::Number(0.0)),
            set("Archive.Media.Volume", Scalar::Number(0.000_02)),
            set("Archive.Media.Volume", Scalar::Number(0.000_02)),
            set("Archive.Media.Volume", Scalar::Number(0.0)),
            set(
                "Archive.Media.Volume",
                Scalar::Number(100_000_000_000_003.0)
            ),
            set("Archive.Media.Volume", Scalar::Number(1e305)),
            set("Archive.Media.Volume", Scalar::Number(0.1)),
            set("Archive.Media.Volume", Scalar::Number(0.2)),
            set("Archive.Media.Volume", Scalar::Number(0.3)),
            set("SlideShow.SlideShowInterval", Scalar::Number(0.1)),
            set("SlideShow.SlideShowInterval", Scalar::Number(1.1)),
            set("BookSetting.BaseScale", Scalar::Number(15.0)),
            set("BookSetting.BaseScale", Scalar::Number(50.0)),
            set("BookSetting.BaseScale", Scalar::Number(25.123_46)),
            set("System.SearchHistorySize", Scalar::Integer(5)),
            set("System.SearchHistorySize", Scalar::Integer(5)),
            set("System.SearchHistorySize", Scalar::Integer(100)),
        ]
    );
    // Check -0.0 on an unbounded integer setting yields 0 without clamping negative values.
    let unbounded_int = snapshot_with(&[("System.SearchHistorySize", Setting::integer(8))]);
    let (outcome, operations) = probe_in(
        unbounded_int,
        "-- @grant config\n\
         nv.Config.System.SearchHistorySize = 0 * -1\n\
         assert(nv.Config.System.SearchHistorySize == 0)\n\
         nv.Config.System.SearchHistorySize = -5\n\
         assert(nv.Config.System.SearchHistorySize == -5)\n",
        Vec::new(),
        Limits::default(),
    );
    assert_eq!(
        (outcome, operations),
        (
            completed(2),
            vec![
                set("System.SearchHistorySize", Scalar::Integer(0)),
                set("System.SearchHistorySize", Scalar::Integer(-5)),
            ]
        )
    );
    // And on the default NeeView-bounded SearchHistorySize (min = 0), -5 clamps to 0.
    let (outcome, operations) = probe(
        "-- @grant config\n\
         nv.Config.System.SearchHistorySize = 0 * -1\n\
         assert(nv.Config.System.SearchHistorySize == 0)\n\
         nv.Config.System.SearchHistorySize = -5\n\
         assert(nv.Config.System.SearchHistorySize == 0)\n",
        Vec::new(),
        Limits::default(),
    );
    assert_eq!(
        (outcome, operations),
        (
            completed(2),
            vec![
                set("System.SearchHistorySize", Scalar::Integer(0)),
                set("System.SearchHistorySize", Scalar::Integer(0)),
            ]
        )
    );
}

#[test]
fn reading_needs_no_grant_and_each_effect_needs_its_own() {
    let (outcome, operations) = run(
        "",
        "assert(nv.Config.View.IsBaseScaleEnabled == true and nv.Book.Path ~= nil)\n\
         assert(nv.Config.System.SearchHistorySize == 8)\n\
         fails(function() nv.Config.View.IsBaseScaleEnabled = false end,\n\
             'Changing nv.Config.View.IsBaseScaleEnabled needs the `config` grant')\n\
         fails(function() nv.Command.NextPage:Execute() end, 'nv.Command.NextPage:Execute needs the `command` grant')\n\
         fails(function() nv.ShowToast('hi') end, 'nv.ShowToast needs the `message` grant')\n",
    );
    assert_eq!((outcome, operations), (completed(0), Vec::new()));
}

#[test]
fn commands_resolve_either_spelling_and_check_their_parameter() {
    let (outcome, operations) = run(
        "-- @grant command",
        "         nv.Command.NextPage:Execute()\n\
         nv.Command['page.next']:Execute(false)\n\
         nv.Command.JumpPage:Execute(5)\n\
         nv.Command.SetBookReadOrderLeft:Execute()\n\
         nv.Command['reading.order.set']:Execute('RightToLeft')\n\
         nv.Command.ToggleFullScreen:Execute('On')\n\
         nv.Command['view.background.set']:Execute('White')\n\
         nv.Command.TogglePageMode:Execute(false)\n\
         nv.Command.SetStretchModeUniform:Execute(true)\n\
         fails(function() nv.Command.CloseApplication:Execute(1) end,\n\
             'nv.Command.CloseApplication:Execute: the command takes no parameter')\n\
         fails(function() nv.Command.JumpPage:Execute(0) end, 'its PageNumber parameter does not take 0')\n\
         fails(function() nv.Command.JumpPage:Execute(-2) end, 'does not take -2')\n\
         fails(function() nv.Command.JumpPage:Execute() end, 'nv.Command.JumpPage:Execute: Missing(PageNumber)')\n\
         fails(function() nv.Command.ToggleFullScreen:Execute('Sideways') end,\n\
             'its Toggle parameter does not take \"Sideways\"')\n\
         fails(function() nv.Command.ToggleFullScreen:Execute(1) end, 'its Toggle parameter does not take 1')\n\
         fails(function() nv.Command.NextPage:Execute('yes') end, 'its Reversible parameter does not take \"yes\"')\n\
         fails(function() nv.Command.ToggleMediaPlay:Execute() end,\n\
             '`ToggleMediaPlay` has no Leafturn action until Phase 3 delivers it')\n\
         fails(function() return nv.Command.NoSuchThing end, 'nv.Command has no command \"NoSuchThing\"')\n",
    );
    let execute =
        |id: CommandId, argument| Operation::Execute(id.spec().invocation(argument).unwrap());
    let default = resolve_neeview("NextPage")
        .unwrap()
        .invocation(None)
        .unwrap()
        .unwrap();
    assert_eq!(outcome, completed(9));
    assert_eq!(
        operations,
        [
            Operation::Execute(default),
            execute(CommandId::NextPage, Some(Argument::Reversible(false))),
            execute(CommandId::JumpPage, Some(Argument::PageNumber(5))),
            execute(
                CommandId::SetReadOrder,
                Some(Argument::ReadOrder(ReadOrder::LeftToRight))
            ),
            execute(
                CommandId::SetReadOrder,
                Some(Argument::ReadOrder(ReadOrder::RightToLeft))
            ),
            execute(
                CommandId::Fullscreen,
                Some(Argument::Toggle(ToggleMode::On))
            ),
            execute(
                CommandId::SetBackground,
                Some(Argument::Background(Background::White))
            ),
            execute(
                CommandId::TogglePageMode,
                Some(Argument::PageModeLoop(false))
            ),
            execute(CommandId::FitToWindow, Some(Argument::StretchToggle(true))),
        ]
    );
}

#[test]
fn structured_command_parameters_queue_typed_arguments() {
    let (outcome, operations) = run(
        "-- @grant command",
        r#"
        nv.Command.NextScrollPage:Execute({
            reversible = false, pattern = "ZType", fraction = 0.25, end_margin = 12,
            stop_seconds = 0.5, stop_at = "Page", pages_as_one = true,
        })
        nv.Command["view.stretch.toggle"]:Execute({
            wrap = false, actual_size = true, fit = false, fill = true,
            match_area = false, fit_height = true, fit_width = false,
        })
        nv.Command["view.pan"]:Execute({ direction = "Left", fraction = 1, allow_cross_scroll = true })
        nv.Command.ViewScaleDown:Execute({ fraction = 0, snap_to_default = false })
        nv.Command.ViewRotateLeft:Execute({ degrees = 180.0, stretch = true })
        nv.Command["window.focus.reader"]:Execute({ close_panels = true, toggle = false })
        "#,
    );
    let execute =
        |id: CommandId, argument| Operation::Execute(id.spec().invocation(Some(argument)).unwrap());
    assert_eq!(outcome, completed(6));
    assert_eq!(
        operations,
        [
            execute(
                CommandId::NextScrollPage,
                Argument::ScrollPage(ScrollPage {
                    reversible: false,
                    pattern: ScrollPattern::ZType,
                    fraction: 0.25,
                    end_margin: 12.0,
                    stop_seconds: 0.5,
                    stop_at: LineBreakStop::Page,
                    pages_as_one: true,
                })
            ),
            execute(
                CommandId::CycleStretch,
                Argument::StretchCycle(StretchCycle {
                    wrap: false,
                    enabled: [true, false, true, false, true, false],
                })
            ),
            execute(
                CommandId::PanView,
                Argument::Pan {
                    direction: Direction::Left,
                    fraction: 1.0,
                    allow_cross_scroll: true,
                }
            ),
            execute(
                CommandId::ZoomOut,
                Argument::Zoom {
                    fraction: 0.0,
                    snap_to_default: false
                }
            ),
            execute(
                CommandId::RotateLeft,
                Argument::Rotate {
                    degrees: 180,
                    stretch: true
                }
            ),
            execute(
                CommandId::FocusReader,
                Argument::Focus {
                    close_panels: true,
                    toggle: false
                }
            ),
        ]
    );
}

#[test]
fn structured_command_parameters_reject_invalid_fields_without_queuing() {
    let (outcome, operations) = run(
        "-- @grant command",
        r#"
        local scroll = {
            reversible = true, pattern = "NType", fraction = 1, end_margin = 0,
            stop_seconds = 0, stop_at = "Line", pages_as_one = false,
        }
        for _, case in {
            { "pattern", "ntype" }, { "fraction", 0.09 }, { "fraction", 1.01 },
            { "end_margin", -1 }, { "end_margin", math.huge }, { "stop_seconds", -1 },
            { "stop_seconds", 2^64 }, { "stop_at", "Other" }, { "reversible", 1 },
            { "pages_as_one", "false" },
        } do
            local field, value = unpack(case)
            local previous = scroll[field]
            scroll[field] = value
            fails(function() nv.Command.NextScrollPage:Execute(scroll) end, field)
            scroll[field] = previous
        end
        fails(function() nv.Command.ToggleStretchMode:Execute({
            wrap = false, actual_size = false, fit = false, fill = false, match_area = false,
            fit_height = false, fit_width = 1,
        }) end, "'fit_width'")
        fails(function() nv.Command["view.pan"]:Execute({ direction = "Diagonal", fraction = .5,
            allow_cross_scroll = false }) end, "'direction'")
        fails(function() nv.Command["view.pan"]:Execute({ direction = "Up", fraction = 0/0,
            allow_cross_scroll = false }) end, "'fraction'")
        fails(function() nv.Command.ViewScaleUp:Execute({ fraction = "0.2", snap_to_default = true }) end,
            "'fraction'")
        fails(function() nv.Command.ViewScaleUp:Execute({ fraction = -0.01, snap_to_default = true }) end,
            "'fraction'")
        for _, degrees in {-1, 1.5, 181, math.huge, "90"} do
            fails(function() nv.Command.ViewRotateLeft:Execute({degrees = degrees, stretch = false}) end,
                "'degrees'")
        end
        fails(function() nv.Command.FocusMainView:Execute(true) end, "expects a table")
        fails(function() nv.Command.FocusMainView:Execute({ toggle = true }) end, "'close_panels'")
        fails(function() nv.Command.FocusMainView:Execute({ toggle = true, close_panels = false,
            extra = false }) end, 'unknown field "extra"')
        fails(function() nv.Command.FocusMainView:Execute({ toggle = true, close_panels = false,
            [1] = false }) end, "unknown field 1")
        local meta = {
            __index = function() error("unexpected __index") end,
            __iter = function() error("unexpected __iter") end,
            __tostring = function() error("unexpected __tostring") end,
        }
        fails(function() nv.Command.FocusMainView:Execute(setmetatable({ toggle = true }, meta)) end,
            "'close_panels'")
        fails(function() nv.Command.FocusMainView:Execute({ toggle = setmetatable({}, meta),
            close_panels = false }) end, "'toggle'")
        fails(function() nv.Command.FocusMainView:Execute({ toggle = true, close_panels = false,
            [setmetatable({}, meta)] = false }) end, "unknown field table")
        nv.Command.FocusMainView:Execute(setmetatable({ toggle = true, close_panels = false }, meta))
        "#,
    );
    assert_eq!(outcome, completed(1));
    assert_eq!(
        operations,
        [Operation::Execute(
            CommandId::FocusReader.spec().invocation(None).unwrap()
        )]
    );
}

#[test]
fn structured_command_parameters_preserve_defaults_and_override_alias_presets() {
    let (outcome, operations) = run(
        "-- @grant command",
        r#"
        for _, name in { "PrevScrollPage", "ToggleStretchMode", "ViewScaleUp", "ViewRotateRight",
            "FocusMainView", "ViewScrollRight", "SetEffectProfile", "SetPageOrientationVertical" } do
            nv.Command[name]:Execute()
            nv.Command[name]:Execute(nil)
        end
        nv.Command.ViewScrollRight:Execute({ direction = "Down", fraction = 0.5, allow_cross_scroll = false })
        fails(function() nv.Command["view.pan"]:Execute() end, "Missing(Pan)")
        fails(function() nv.Command["view.pan"]:Execute(nil) end, "Missing(Pan)")
        fails(function() nv.Command.SetEffectProfile:Execute(1) end, "EffectProfile parameter does not take 1")
        fails(function() nv.Command.SetPageOrientationVertical:Execute("Horizontal") end,
            'StripOrientation parameter does not take "Horizontal"')
        "#,
    );
    let mut expected = Vec::new();
    for name in [
        "PrevScrollPage",
        "ToggleStretchMode",
        "ViewScaleUp",
        "ViewRotateRight",
        "FocusMainView",
        "ViewScrollRight",
        "SetEffectProfile",
        "SetPageOrientationVertical",
    ] {
        let invocation = resolve_neeview(name)
            .unwrap()
            .invocation(None)
            .unwrap()
            .unwrap();
        expected.extend([
            Operation::Execute(invocation),
            Operation::Execute(invocation),
        ]);
    }
    expected.push(Operation::Execute(
        CommandId::PanView
            .spec()
            .invocation(Some(Argument::Pan {
                direction: Direction::Down,
                fraction: 0.5,
                allow_cross_scroll: false,
            }))
            .unwrap(),
    ));
    assert_eq!(outcome, completed(expected.len()));
    assert_eq!(operations, expected);
}

#[test]
fn messages_take_text_and_queue_in_order() {
    let (outcome, operations) = run(
        "-- @grant message",
        "         nv.ShowMessage('first')\n\
         nv.ShowToast(5)\n\
         fails(function() nv.ShowMessage({}) end, 'nv.ShowMessage takes UTF-8 text, not table')\n\
         fails(function() nv.ShowMessage('\\255') end, 'nv.ShowMessage takes UTF-8 text, not \"')\n\
         fails(function() nv.ShowToast() end, 'nv.ShowToast takes UTF-8 text, not nil')\n",
    );
    assert_eq!(outcome, completed(2));
    assert_eq!(
        operations,
        [
            Operation::Message("first".to_owned()),
            Operation::Toast("5".to_owned()),
        ]
    );
}

#[test]
fn arguments_arrive_in_order_from_position_one() {
    let args = vec![
        Scalar::Bool(true),
        Scalar::Number(2.5),
        Scalar::Integer(7),
        Scalar::Text("up".to_owned()),
    ];
    let source = "assert(#nv.Args == 4 and nv.Args[1] == true and nv.Args[2] == 2.5)\n\
                  assert(nv.Args[3] == 7 and nv.Args[4] == 'up' and nv.Args[5] == nil)\n";
    assert_eq!(
        probe(source, args, Limits::default()),
        (completed(0), Vec::new())
    );
}

#[test]
fn a_full_batch_ends_the_run_and_a_script_cannot_catch_that() {
    let small = Limits {
        operations: 2,
        text: 8,
        ..Limits::default()
    };
    for source in [
        "-- @grant message\nnv.ShowMessage('a') nv.ShowMessage('b') nv.ShowMessage('c')",
        "-- @grant message\nnv.ShowMessage('123456789')",
        "-- @grant message\npcall(nv.ShowMessage, '123456789') nv.ShowMessage('late')",
        "-- @grant config\nnv.Config.ImageCustomSize.Size = '1234,5678'",
    ] {
        assert_eq!(
            probe(source, Vec::new(), small),
            (Outcome::Failed(ScriptError::BatchLimit), Vec::new()),
            "{source}"
        );
    }
    let flags = "-- @grant config\nnv.Config.View.IsBaseScaleEnabled = false\n\
                 nv.Config.View.IsBaseScaleEnabled = true";
    assert_eq!(probe(flags, Vec::new(), small).0, completed(2));
}

#[test]
fn heap_exhaustion_in_a_host_read_cannot_be_caught() {
    let mut state = snapshot();
    let book = state.book.as_mut().unwrap();
    book.path = "x".repeat(256 << 10);
    let small = Limits {
        memory: 2 << 20,
        ..Limits::default()
    };
    let source = "pcall(function() local t = {} while true do t[#t + 1] = nv.Book.Path end end)\n\
                  error('unreachable')\n";
    assert_eq!(
        probe_in(state, source, Vec::new(), small),
        (Outcome::Failed(ScriptError::OutOfMemory), Vec::new())
    );
}

#[test]
fn a_script_error_fails_the_run_with_its_message_and_line() {
    let (outcome, operations) = probe(
        "\n\nerror('broken on purpose')",
        Vec::new(),
        Limits::default(),
    );
    let Outcome::Failed(ScriptError::Runtime(message)) = outcome else {
        panic!("{outcome:?}");
    };
    assert!(message.contains("Probe:3: broken on purpose"), "{message}");
    assert!(operations.is_empty());
}

/// Cancels the run while handing out its snapshot, after the host checked
/// the token and before the script reaches a safepoint.
struct CancellingReader(CancelToken);

impl Coordinator for CancellingReader {
    fn snapshot(&self) -> Snapshot {
        self.0.cancel();
        snapshot()
    }

    fn commit(&mut self, batch: Batch) -> Vec<Call> {
        panic!("a cancelled run committed {batch:?}");
    }
}

#[test]
fn a_cancellation_after_the_last_safepoint_still_discards_the_batch() {
    let mut host = ScriptHost::default();
    host.insert(Script::new("OnBookLoaded", "local quiet = 1\n").unwrap());
    host.approve("OnBookLoaded", Default::default()).unwrap();
    let cancel = CancelToken::new();
    let runs = host.dispatch(
        Call::new(Trigger::Event(ScriptEvent::BookLoaded)),
        &mut CancellingReader(cancel.clone()),
        &cancel,
    );
    assert_eq!(runs[0].outcome, Outcome::Failed(ScriptError::Cancelled));
}

#[test]
fn reviews_name_a_script_and_only_grants_it_declares() {
    let mut host = ScriptHost::new(Limits::default());
    assert_eq!(
        host.approve("Missing", Default::default()),
        Err(ReviewError::Unknown("Missing".to_owned()))
    );
    host.insert(Script::new("Quiet", "-- @grant config\n").unwrap());
    let error = host.approve("Quiet", [Grant::Message].into()).unwrap_err();
    assert_eq!(
        error,
        ReviewError::Undeclared(UndeclaredGrant(Grant::Message))
    );
    assert_eq!(
        error.to_string(),
        "the script does not declare the `message` grant"
    );
    assert_eq!(
        ReviewError::Unknown("Missing".to_owned()).to_string(),
        "there is no script `Missing`"
    );
    assert!(!host.revoke("Quiet"));
    assert!(!host.revoke("Missing"));
    assert_eq!(host.gate("Missing"), None);
    let runs = host.dispatch(
        Call::new(Trigger::Command("Missing".to_owned())),
        &mut crate::common::Reader::new(snapshot()),
        &CancelToken::new(),
    );
    assert!(runs.is_empty());
}

#[test]
fn errors_describe_themselves() {
    for (error, text) in [
        (ScriptError::Runtime("Probe:1: x".to_owned()), "Probe:1: x"),
        (ScriptError::TimedOut, "the script ran past its time limit"),
        (ScriptError::Cancelled, "the script was cancelled"),
        (ScriptError::OutOfMemory, "the script ran out of memory"),
        (
            ScriptError::BatchLimit,
            "the script proposed more than one batch holds",
        ),
    ] {
        assert_eq!(error.to_string(), text);
    }
    assert_eq!(
        Limits::default(),
        Limits {
            memory: 16 << 20,
            time: Duration::from_millis(100),
            operations: 256,
            text: 64 << 10,
            runs: 64,
        }
    );
}

#[test]
fn an_error_quotes_only_the_start_of_a_large_string() {
    // Each refused lookup or value is quoted in its error; quoting a whole
    // 2 MiB string would copy it to the host's heap, past the heap limit.
    let source = "-- @grant config, command\n\
        local big = string.rep('\\1', 2 * 1024 * 1024)\n\
        local attempts = {\n\
            function() return nv.Book.Pages[big] end,\n\
            function() return nv.Config[big] end,\n\
            function() return nv.Config.View[big] end,\n\
            function() nv.Config[big] = 1 end,\n\
            function() return nv.Command[big] end,\n\
            function() nv.Config.ImageCustomSize.IsEnabled = big end,\n\
            function() nv.Command.ToggleFullScreen:Execute(big) end,\n\
        }\n\
        for _ = 1, 100 do\n\
            for _, attempt in attempts do\n\
                local ok, message = pcall(attempt)\n\
                local cause = string.match(tostring(message), 'runtime error: ([^\\n]*)')\n\
                assert(not ok and cause and #cause <= 256, tostring(message):sub(1, 300))\n\
            end\n\
        end\n";
    let patient = Limits {
        time: Duration::from_secs(20),
        ..Limits::default()
    };
    assert_eq!(
        probe(source, Vec::new(), patient),
        (completed(0), Vec::new())
    );
}

#[test]
fn a_zero_budget_is_no_budget() {
    let limits = |memory, text| Limits {
        memory,
        text,
        ..Limits::default()
    };
    let message = "-- @grant message\nnv.ShowMessage('a')\n";
    assert_eq!(
        probe(message, Vec::new(), limits(0, 64)),
        (Outcome::Failed(ScriptError::OutOfMemory), Vec::new())
    );
    assert_eq!(
        probe(message, Vec::new(), limits(16 << 20, 0)),
        (Outcome::Failed(ScriptError::BatchLimit), Vec::new())
    );
    assert_eq!(
        probe(message, Vec::new(), limits(16 << 20, usize::MAX)).0,
        completed(1)
    );
}

/// Raises 256 runs of the next script, `A` to `B` to `C` to `D`, for each
/// batch it commits: a cascade in which no script re-enters itself.
struct Cascade {
    commits: usize,
}

impl Coordinator for Cascade {
    fn snapshot(&self) -> Snapshot {
        snapshot()
    }

    fn commit(&mut self, batch: Batch) -> Vec<Call> {
        self.commits += 1;
        let next = match batch.trigger.stem() {
            "A" => "B",
            "B" => "C",
            "C" => "D",
            _ => return Vec::new(),
        };
        vec![Call::new(Trigger::Command(next.to_owned())); 256]
    }
}

#[test]
fn a_cascade_of_scripts_stops_at_the_run_budget() {
    let mut host = ScriptHost::default();
    for stem in ["A", "B", "C", "D"] {
        host.insert(Script::new(stem, "-- @grant message\nnv.ShowToast('x')\n").unwrap());
        host.approve(stem, [Grant::Message].into()).unwrap();
    }
    let mut cascade = Cascade { commits: 0 };
    let call = Call::new(Trigger::Command("A".to_owned()));
    let runs = host.dispatch(call, &mut cascade, &CancelToken::new());
    // A runs once and 63 of its 256 B calls run; every later call is
    // reported as skipped and raises nothing.
    assert_eq!(cascade.commits, 64);
    let ran = runs
        .iter()
        .filter(|run| run.outcome == completed(1))
        .count();
    let skipped = runs
        .iter()
        .filter(|run| run.outcome == Outcome::Skipped)
        .count();
    assert_eq!((ran, skipped), (64, 256 - 63 + 63 * 256));
    assert_eq!(runs.len(), ran + skipped);
}
