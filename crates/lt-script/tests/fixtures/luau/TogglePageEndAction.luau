-- @name Switching page end behavior
-- @description Cycles what a turn past either end of the book does.
-- @grant config, message

local following = { None = "Loop", Loop = "NextBook", NextBook = "Dialog" }
nv.Config.Book.PageEndAction = following[nv.Config.Book.PageEndAction] or "None"
nv.ShowMessage("PageEnd: " .. nv.Config.Book.PageEndAction)
