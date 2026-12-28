remuda.session_order = function(rows)
    local order = {}
    for _, row in ipairs(rows) do
        if row.name == "tree-parent" then
            order[#order + 1] = { name = row.name, depth = 0 }
        end
    end
    for _, row in ipairs(rows) do
        if row.name ~= "tree-parent" then
            order[#order + 1] = { name = row.name, depth = 1 }
        end
    end
    return order
end
remuda.session_list_decorate = function()
    return { agent_kind = "codex", description = "gpt-6.1-terra", layout = "compact" }
end
