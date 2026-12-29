[
    ("return 'default'", false),
    ("return 'unexpected'", false),
    ("error(", false),
    ("while true do end", false),
    ("if event.kind == 'session.open' then return 'session.open_chat' end", true),
    ("if event.kind == 'drive.open' then return 'session.open_chat' end", false),
    ("return 'session.open_chat'", true),
]
