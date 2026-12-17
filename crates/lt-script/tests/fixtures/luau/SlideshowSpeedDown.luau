-- @name Speed down slideshow
-- @description Lengthens the time between slides by one second.
-- @grant config, message

nv.Config.SlideShow.SlideShowInterval += 1.0
nv.ShowMessage("Slideshow Interval = " .. nv.Config.SlideShow.SlideShowInterval .. " sec.")
