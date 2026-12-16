-- @name Start-up layout
-- @description Closes the side panels, focuses the page and sets a 512 by 512 custom size.
-- @description This is the Script_Startup command. OnStartup runs at start-up.
-- @grant command, config

-- NeeView patches only NeedClosePanels onto the user's parameter. A Luau table
-- supplies the whole parameter, so this one spells out IsToggle's default.
nv.Command.FocusMainView:Execute({ close_panels = true, toggle = true })
nv.Config.ImageCustomSize.Size = "512,512"
-- NeeView 46.3 raises for the retired IsUniformed = false. Its setter wrote this.
nv.Config.ImageCustomSize.AspectRatio = "None"
nv.Config.ImageCustomSize.IsEnabled = true
