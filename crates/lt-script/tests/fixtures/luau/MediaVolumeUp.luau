-- @name Volume up
-- @description Raises the video volume by 0.05, up to 1.
-- @grant config

nv.Config.Archive.Media.Volume += 0.05
if nv.Config.Archive.Media.Volume > 1.0 then
    nv.Config.Archive.Media.Volume = 1.0
end
