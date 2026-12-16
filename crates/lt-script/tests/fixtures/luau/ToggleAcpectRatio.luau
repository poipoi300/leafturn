-- @name Aspect ratio switching
-- @description Moves the custom size to the next aspect ratio, or says that custom size is off.
-- @grant config, message

if nv.Config.ImageCustomSize.IsEnabled then
    local aspects = { "None", "Origin", "Ratio_1_1", "Ratio_2_3", "Ratio_4_3", "Ratio_8_9", "Ratio_16_9", "HalfView", "View" }
    -- An unlisted ratio starts the cycle again, as indexOf's -1 does upstream.
    local index = table.find(aspects, nv.Config.ImageCustomSize.AspectRatio) or 0
    nv.Config.ImageCustomSize.AspectRatio = aspects[index % #aspects + 1]
    nv.ShowMessage(nv.Config.ImageCustomSize.AspectRatio)
else
    nv.ShowMessage("CustomSize is not active")
end
