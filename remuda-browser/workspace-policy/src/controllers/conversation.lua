local actions, transitions, move = ...
actions["threads.open"] = event.unread_only and "threads.unread" or "threads.all"
actions["attachment.failed"] = "attachment.error"
actions["reply.selected"] = "reply.focus"

local open = move("opening", "open_thread")
transitions.idle["notification.open"] = open
transitions.pending = {["notification.confirmed"] = open}
transitions.opening = {["thread.ready"] = move("loading", "load_message")}
transitions.loading = {["message.loaded"] = move("reading", "wait")}
transitions.reading = {
    ["review.returned"] = move("reading", resume and "focus_draft" or "wait"),
    ["message.back"] = move("done", "restore_origin"),
}
