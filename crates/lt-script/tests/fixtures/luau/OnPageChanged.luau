-- @name Page start processing
-- @description Picks the canvas from the first page on screen and shows a
-- @description landscape page on its own.
-- @grant config, command, message

local first = nv.Book.ViewPages[1]
local background = "Black"
if first ~= nil then
    local extension = string.lower(string.match(first.Path, "%.(%w+)$") or "")
    if extension == "png" or extension == "svg" then
        background = "Check"
    end
end
nv.Config.Background.BackgroundType = background

-- NeeView 38 retired Book.Page(i) and Book.ViewPage(i) for the arrays, and
-- 46.3 raises for them.
local ok, message = pcall(nv.Book.ViewPage, 0)
assert(not ok and string.find(tostring(message), "ViewPage() is obsolete. Use ViewPages[] instead.", 1, true))
ok, message = pcall(nv.Book.Page, 0)
assert(not ok and string.find(tostring(message), "Page() is obsolete. Use Pages[] instead.", 1, true))

if first ~= nil and first.Width > first.Height then
    nv.Command.SetPageModeOne:Execute()
end

local shown = {}
for position, page in nv.Book.ViewPages do
    shown[position] = string.format("%d/%d", page.Index + 1, #nv.Book.Pages)
end
-- The read sees this run's own write; the reader sees it after the run.
nv.ShowMessage(nv.Config.Background.BackgroundType .. " " .. table.concat(shown, "+"))
