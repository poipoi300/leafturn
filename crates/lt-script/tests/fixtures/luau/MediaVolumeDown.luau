-- @name Volume down
-- @description Lowers the video volume by 0.05, down to 0.
-- @grant config

nv.Config.Archive.Media.Volume -= 0.05
if nv.Config.Archive.Media.Volume < 0.0 then
    nv.Config.Archive.Media.Volume = 0.0
end
