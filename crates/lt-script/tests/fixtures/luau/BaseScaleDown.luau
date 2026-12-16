-- @name Base Scale Reduction
-- @description Lowers the base scale by 0.1 while base scaling is on.
-- @grant config

-- NeeView 40 retired View.BaseScale for BookSetting.BaseScale.
if nv.Config.View.IsBaseScaleEnabled then
    nv.Config.BookSetting.BaseScale -= 0.1
end
