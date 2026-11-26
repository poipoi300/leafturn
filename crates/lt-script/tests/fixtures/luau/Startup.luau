-- @name Start-up layout
-- @description Focuses the page and sets a 512 by 512 custom size. This file
-- @description is the Script_Startup command; only OnStartup runs at start-up.
-- @grant command, config

nv.Command.FocusMainView:Execute()
nv.Config.ImageCustomSize.Size = "512,512"
nv.Config.ImageCustomSize.IsEnabled = true
