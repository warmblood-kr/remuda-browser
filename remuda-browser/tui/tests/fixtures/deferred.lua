-- remuda-workspace:1
-- controller:1
if state == "idle" and event.kind == "notification.open" then
    return {state="pending", command="confirm_thread"}
elseif state == "pending" and event.kind == "notification.confirmed" then
    return {state="opening", command="open_thread"}
elseif state == "opening" and event.kind == "thread.ready" then
    return {state="loading", command="load_message"}
elseif state == "loading" and event.kind == "message.loaded" then
    if event.binding == "none" and not event.has_text and event.delivery == "settled"
        and event.reply_capable and not event.group and not event.attachments
        and not event.attachment_pending and event.can_reply then
        return {state="reading", command="focus_draft"}
    end
    return {state="reading", command="wait"}
end
