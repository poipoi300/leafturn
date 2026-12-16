-- @name Dump arguments
-- @description Shows the first argument.
-- @grant message

-- A callback cannot wait for a dialog, so the first argument is a message.
-- NeeView also logs every argument to its console, which Leafturn does not have.
if #nv.Args > 0 then
    nv.ShowMessage("Argument[0]=" .. tostring(nv.Args[1]))
end
