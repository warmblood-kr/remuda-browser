local actions = ...
actions["session.ended"] = "session.keep_snapshot"
actions["alert.open"] = "alert.terminal"
actions["line.failed"] = "line.native"
actions["schedule.saved"] = event.all and "schedule.all" or "schedule.session"
