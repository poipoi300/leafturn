-- @name Increase custom width of images
-- @description Widens the custom image size by the argument, 10 by default.
-- @grant config

local delta = 10
if #nv.Args > 0 then
    delta = assert(tonumber(nv.Args[1]), "the argument is a number of pixels")
end
local width, height = string.match(nv.Config.ImageCustomSize.Size, "^(%-?%d+),(%-?%d+)$")
nv.Config.ImageCustomSize.Size = string.format("%d,%d", tonumber(width) + delta, tonumber(height))
