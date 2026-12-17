-- @name UnsharpMask ON/OFF
-- @description Switches the unsharp mask, or says that the resize filter is off.
-- @grant config, message

if nv.Config.ImageResizeFilter.IsEnabled then
    nv.Config.ImageResizeFilter.IsUnsharpMaskEnabled = not nv.Config.ImageResizeFilter.IsUnsharpMaskEnabled
    if nv.Config.ImageResizeFilter.IsUnsharpMaskEnabled then
        nv.ShowMessage("UnsharpMask ON")
    else
        nv.ShowMessage("UnsharpMask OFF")
    end
else
    nv.ShowMessage("ResizeFilter is not active")
end
