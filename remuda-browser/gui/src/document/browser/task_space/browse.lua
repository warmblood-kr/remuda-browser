-- Only reads may register a missing handler. Never retry a dispatch.
if not remuda._extension_commands.butler then
  if not remuda._exec_commands_only then
    error("commands-only activation unsupported", 0)
  end
  remuda._exec_commands_only("butler")
end
